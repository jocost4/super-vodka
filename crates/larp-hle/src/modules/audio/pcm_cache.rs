//! Bit-exact XMA -> PCM cache: O(1) Clock (second-chance) RAM cache plus
//! asynchronous sharded disk persistence.
//!
//! Only short, non-looping, single-slot voices (`<= MAX_CACHED_PACKETS` packets,
//! `<= MAX_ENTRY_BYTES` decoded PCM) are cached so large streamed music/dialogue
//! never crowds out hot one-shot sound effects.
//!
//! Lookups on `THREAD_PRIORITY_TIME_CRITICAL` XMA decoder threads use
//! `RwLock::try_read()` so real-time audio never blocks behind background disk
//! preloading or cache writes. Disk writes go through a bounded `sync_channel`
//! with `try_send`.

use std::collections::HashMap;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};
use std::sync::mpsc::{SyncSender, sync_channel};
use std::sync::{Arc, OnceLock, RwLock};

/// Maximum guest XMA input size (in 2 KiB packets) eligible for caching (256 KiB).
pub(super) const MAX_CACHED_PACKETS: u32 = 128;
/// Maximum decoded PCM size per cached entry (4 MiB).
pub(super) const MAX_ENTRY_BYTES: usize = 4 << 20;

const DISK_MAGIC: &[u8; 8] = b"LXPCM001";
const HEADER_BYTES: usize = 8 + 4 + 4 + 4 + 1 + 3 + 4 + 4; // 32 bytes
const TAG_BYTES: usize = 16;
const WRITE_QUEUE_CAP: usize = 256;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(super) struct PcmKey {
    pub(super) content_hash: [u8; 32],
    pub(super) start_bit: u32,
    pub(super) sample_rate: u32,
    pub(super) channels: u8,
}

impl PcmKey {
    pub(super) fn of(data: &[u8], start_bit: u32, sample_rate: u32, channels: usize) -> Self {
        Self {
            content_hash: *blake3::hash(data).as_bytes(),
            start_bit,
            sample_rate,
            channels: channels as u8,
        }
    }

    fn disk_id(&self) -> String {
        let mut h = blake3::Hasher::new();
        h.update(DISK_MAGIC);
        h.update(&self.content_hash);
        h.update(&self.start_bit.to_le_bytes());
        h.update(&self.sample_rate.to_le_bytes());
        h.update(&[self.channels]);
        h.finalize().to_hex()[..32].to_owned()
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct CachedWave {
    pub(super) samples: Arc<[i16]>,
    pub(super) flush_tail: Arc<[i16]>,
    pub(super) frames: u32,
}

impl CachedWave {
    pub(super) fn byte_len(&self) -> usize {
        (self.samples.len() + self.flush_tail.len()) * size_of::<i16>()
    }
}

struct CacheEntry {
    key: PcmKey,
    wave: CachedWave,
    bytes: usize,
    referenced: AtomicBool,
}

/// O(1) amortized Clock (second-chance) RAM cache bounded by decoded byte size.
pub(super) struct PcmRamCache {
    entries: Vec<CacheEntry>,
    index: HashMap<PcmKey, usize>,
    hand: usize,
    bytes: usize,
    max_bytes: usize,
}

impl PcmRamCache {
    pub(super) fn new(max_bytes: usize) -> Self {
        Self {
            entries: Vec::new(),
            index: HashMap::new(),
            hand: 0,
            bytes: 0,
            max_bytes,
        }
    }

    /// Lock-free relative to other readers; only flips `referenced` on `false -> true`
    /// to avoid cross-core cache-line bouncing on hot SFX hits.
    pub(super) fn get(&self, key: &PcmKey) -> Option<CachedWave> {
        let &idx = self.index.get(key)?;
        let entry = &self.entries[idx];
        if !entry.referenced.load(Relaxed) {
            entry.referenced.store(true, Relaxed);
        }
        Some(entry.wave.clone())
    }

    pub(super) fn len(&self) -> usize {
        self.entries.len()
    }

    pub(super) fn bytes(&self) -> usize {
        self.bytes
    }

    pub(super) fn insert(&mut self, key: PcmKey, wave: CachedWave) {
        let entry_bytes = wave.byte_len();
        if entry_bytes == 0 || self.max_bytes == 0 || entry_bytes > self.max_bytes {
            return;
        }
        if let Some(&idx) = self.index.get(&key) {
            let entry = &mut self.entries[idx];
            if !entry.referenced.load(Relaxed) {
                entry.referenced.store(true, Relaxed);
            }
            return;
        }
        self.evict_for(entry_bytes);
        let idx = self.entries.len();
        self.entries.push(CacheEntry {
            key,
            wave,
            bytes: entry_bytes,
            referenced: AtomicBool::new(true),
        });
        self.index.insert(key, idx);
        self.bytes += entry_bytes;
    }

    fn evict_for(&mut self, needed: usize) {
        if self.entries.is_empty() {
            return;
        }
        while self.bytes.saturating_add(needed) > self.max_bytes && !self.entries.is_empty() {
            if self.hand >= self.entries.len() {
                self.hand = 0;
            }
            let idx = self.hand;
            if self.entries[idx].referenced.load(Relaxed) {
                self.entries[idx].referenced.store(false, Relaxed);
                self.hand = (idx + 1) % self.entries.len();
                continue;
            }
            let removed = self.entries.swap_remove(idx);
            self.index.remove(&removed.key);
            self.bytes = self.bytes.saturating_sub(removed.bytes);
            if idx < self.entries.len() {
                let moved_key = self.entries[idx].key;
                self.index.insert(moved_key, idx);
            } else {
                self.hand = 0;
            }
        }
    }
}

struct Config {
    enabled: bool,
    ram_bytes: usize,
    disk_bytes: u64,
}

fn parse_enabled(raw: Option<&str>) -> bool {
    !raw.is_some_and(|v| {
        matches!(
            v.trim().to_ascii_lowercase().as_str(),
            "0" | "off" | "false" | "no"
        )
    })
}

fn parse_mb(raw: Option<&str>, default_mb: u64, max_mb: u64) -> u64 {
    raw.and_then(|s| s.trim().parse::<u64>().ok())
        .map_or(default_mb, |mb| mb.min(max_mb))
}

fn config() -> &'static Config {
    static CONFIG: OnceLock<Config> = OnceLock::new();
    CONFIG.get_or_init(|| {
        let enabled = parse_enabled(std::env::var("LARP_XMA_CACHE").ok().as_deref());
        let ram_mb = parse_mb(std::env::var("LARP_XMA_CACHE_MB").ok().as_deref(), 128, 512);
        let disk_mb = parse_mb(std::env::var("LARP_XMA_DISK_CACHE_MB").ok().as_deref(), 512, 4096);
        tracing::info!(
            enabled,
            ram_mb,
            disk_mb,
            "XMA PCM cache: configured (LARP_XMA_CACHE, LARP_XMA_CACHE_MB, LARP_XMA_DISK_CACHE_MB)"
        );
        Config {
            enabled,
            ram_bytes: (ram_mb as usize) << 20,
            disk_bytes: disk_mb << 20,
        }
    })
}

static RAM: OnceLock<RwLock<PcmRamCache>> = OnceLock::new();
static WRITER: OnceLock<SyncSender<(PcmKey, CachedWave)>> = OnceLock::new();
static HITS: AtomicU64 = AtomicU64::new(0);
static MISSES: AtomicU64 = AtomicU64::new(0);
static DISK_WRITTEN: AtomicU64 = AtomicU64::new(0);
static DISK_LOADED: AtomicU64 = AtomicU64::new(0);

fn ram() -> &'static RwLock<PcmRamCache> {
    RAM.get_or_init(|| RwLock::new(PcmRamCache::new(config().ram_bytes)))
}

#[inline]
pub(super) fn enabled() -> bool {
    config().enabled && config().ram_bytes > 0
}

pub(super) fn try_get(key: &PcmKey) -> Option<CachedWave> {
    if !enabled() {
        return None;
    }
    let guard = ram().try_read().ok()?;
    let hit = guard.get(key);
    if hit.is_some() {
        let n = HITS.fetch_add(1, Relaxed) + 1;
        if n == 1 || n.is_multiple_of(1000) {
            tracing::debug!(
                hits = n,
                misses = MISSES.load(Relaxed),
                entries = guard.len(),
                ram_mb = format_args!("{:.1}", guard.bytes() as f64 / (1024.0 * 1024.0)),
                disk_loaded = DISK_LOADED.load(Relaxed),
                disk_written = DISK_WRITTEN.load(Relaxed),
                "XMA PCM cache: hit stats"
            );
        }
    } else {
        MISSES.fetch_add(1, Relaxed);
    }
    hit
}

pub(super) fn put(key: PcmKey, wave: CachedWave) {
    if !enabled() {
        return;
    }
    let bytes = wave.byte_len();
    if bytes == 0 || bytes > MAX_ENTRY_BYTES || bytes > config().ram_bytes {
        return;
    }
    if let Ok(mut guard) = ram().try_write() {
        guard.insert(key, wave.clone());
    }
    if let Some(tx) = WRITER.get() {
        let _ = tx.try_send((key, wave));
    }
}

fn shard_path(dir: &Path, key: &PcmKey) -> PathBuf {
    let id = key.disk_id();
    dir.join(&id[..2]).join(format!("{}.pcm", &id[2..]))
}

pub(super) fn encode(key: &PcmKey, wave: &CachedWave) -> Option<Vec<u8>> {
    let sample_count = u32::try_from(wave.samples.len()).ok()?;
    let flush_count = u32::try_from(wave.flush_tail.len()).ok()?;
    let payload_bytes = wave.byte_len();
    if payload_bytes > MAX_ENTRY_BYTES {
        return None;
    }
    let mut buf = Vec::with_capacity(HEADER_BYTES + 32 + payload_bytes + TAG_BYTES);
    buf.extend_from_slice(DISK_MAGIC);
    buf.extend_from_slice(&key.content_hash);
    buf.extend_from_slice(&key.sample_rate.to_le_bytes());
    buf.extend_from_slice(&key.start_bit.to_le_bytes());
    buf.extend_from_slice(&wave.frames.to_le_bytes());
    buf.push(key.channels);
    buf.extend_from_slice(&[0u8; 3]);
    buf.extend_from_slice(&sample_count.to_le_bytes());
    buf.extend_from_slice(&flush_count.to_le_bytes());
    for &s in wave.samples.iter() {
        buf.extend_from_slice(&s.to_le_bytes());
    }
    for &s in wave.flush_tail.iter() {
        buf.extend_from_slice(&s.to_le_bytes());
    }
    let hash = blake3::hash(&buf);
    buf.extend_from_slice(&hash.as_bytes()[..TAG_BYTES]);
    Some(buf)
}

pub(super) fn decode(bytes: &[u8]) -> Option<(PcmKey, CachedWave)> {
    const FULL_HEADER: usize = HEADER_BYTES + 32;
    if bytes.len() < FULL_HEADER + TAG_BYTES {
        return None;
    }
    let (body, tag) = bytes.split_at(bytes.len() - TAG_BYTES);
    if &body[..8] != DISK_MAGIC {
        return None;
    }
    let expected = blake3::hash(body);
    if &expected.as_bytes()[..TAG_BYTES] != tag {
        return None;
    }
    let content_hash: [u8; 32] = body[8..40].try_into().ok()?;
    let sample_rate = u32::from_le_bytes(body[40..44].try_into().ok()?);
    let start_bit = u32::from_le_bytes(body[44..48].try_into().ok()?);
    let frames = u32::from_le_bytes(body[48..52].try_into().ok()?);
    let channels = body[52];
    if !matches!(channels, 1 | 2) || !matches!(sample_rate, 24_000 | 32_000 | 44_100 | 48_000) {
        return None;
    }
    let sample_count = u32::from_le_bytes(body[56..60].try_into().ok()?) as usize;
    let flush_count = u32::from_le_bytes(body[60..64].try_into().ok()?) as usize;
    let total_samples = sample_count.checked_add(flush_count)?;
    let pcm_bytes = total_samples.checked_mul(size_of::<i16>())?;
    if pcm_bytes > MAX_ENTRY_BYTES || body.len() != FULL_HEADER + pcm_bytes {
        return None;
    }
    let pcm = &body[FULL_HEADER..];
    let samples: Vec<i16> = pcm[..sample_count * 2]
        .chunks_exact(2)
        .map(|c| i16::from_le_bytes([c[0], c[1]]))
        .collect();
    let flush_tail: Vec<i16> = pcm[sample_count * 2..]
        .chunks_exact(2)
        .map(|c| i16::from_le_bytes([c[0], c[1]]))
        .collect();
    let key = PcmKey {
        content_hash,
        start_bit,
        sample_rate,
        channels,
    };
    let wave = CachedWave {
        samples: Arc::from(samples),
        flush_tail: Arc::from(flush_tail),
        frames,
    };
    Some((key, wave))
}

fn lower_thread_priority() {
    // SAFETY: sets only the calling background worker thread's priority.
    unsafe {
        let handle = windows_sys::Win32::System::Threading::GetCurrentThread();
        windows_sys::Win32::System::Threading::SetThreadPriority(
            handle,
            windows_sys::Win32::System::Threading::THREAD_PRIORITY_BELOW_NORMAL,
        );
    }
}

fn disk_used(dir: &Path) -> u64 {
    let mut total = 0u64;
    let Ok(shards) = std::fs::read_dir(dir) else {
        return 0;
    };
    for shard in shards.flatten() {
        let Ok(files) = std::fs::read_dir(shard.path()) else {
            continue;
        };
        for file in files.flatten() {
            if let Ok(meta) = file.metadata()
                && meta.is_file()
            {
                total = total.saturating_add(meta.len());
            }
        }
    }
    total
}

fn preload_from_disk(dir: &Path, ram_cap: usize) {
    lower_thread_priority();
    let Ok(shards) = std::fs::read_dir(dir) else {
        return;
    };
    let mut loaded_bytes = 0usize;
    let mut loaded_count = 0u64;
    'outer: for shard in shards.flatten() {
        let Ok(files) = std::fs::read_dir(shard.path()) else {
            continue;
        };
        for file in files.flatten() {
            let path = file.path();
            if path.extension().and_then(|e| e.to_str()) != Some("pcm") {
                continue;
            }
            let Ok(bytes) = std::fs::read(&path) else {
                continue;
            };
            let Some((key, wave)) = decode(&bytes) else {
                let _ = std::fs::remove_file(&path);
                continue;
            };
            let wave_bytes = wave.byte_len();
            if loaded_bytes.saturating_add(wave_bytes) > ram_cap {
                break 'outer;
            }
            if let Ok(mut guard) = ram().write() {
                guard.insert(key, wave);
                loaded_bytes = loaded_bytes.saturating_add(wave_bytes);
                loaded_count += 1;
            }
        }
    }
    DISK_LOADED.store(loaded_count, Relaxed);
    if loaded_count > 0 {
        tracing::info!(
            entries = loaded_count,
            ram_mb = format_args!("{:.1}", loaded_bytes as f64 / (1024.0 * 1024.0)),
            "XMA PCM cache: preloaded waves from disk"
        );
    }
}

fn run_writer(dir: PathBuf, rx: std::sync::mpsc::Receiver<(PcmKey, CachedWave)>, cap_bytes: u64) {
    lower_thread_priority();
    let mut used = disk_used(&dir);
    let mut cap_warned = false;
    while let Ok((key, wave)) = rx.recv() {
        if used >= cap_bytes {
            if !cap_warned {
                cap_warned = true;
                tracing::debug!(
                    used_mb = used >> 20,
                    cap_mb = cap_bytes >> 20,
                    "XMA PCM cache: disk cap reached, keeping new waves in RAM only"
                );
            }
            continue;
        }
        let path = shard_path(&dir, &key);
        if path.exists() {
            continue;
        }
        let Some(encoded) = encode(&key, &wave) else {
            continue;
        };
        if used.saturating_add(encoded.len() as u64) > cap_bytes {
            continue;
        }
        if let Some(parent) = path.parent()
            && std::fs::create_dir_all(parent).is_err()
        {
            continue;
        }
        let tmp = path.with_extension("pcm.tmp");
        let ok = std::fs::File::create(&tmp).and_then(|mut f| f.write_all(&encoded)).is_ok()
            && std::fs::rename(&tmp, &path).is_ok();
        if ok {
            used = used.saturating_add(encoded.len() as u64);
            DISK_WRITTEN.fetch_add(1, Relaxed);
        } else {
            let _ = std::fs::remove_file(&tmp);
        }
    }
}

pub(super) fn use_dir(dir: PathBuf) {
    let cfg = config();
    if !cfg.enabled || cfg.ram_bytes == 0 || cfg.disk_bytes == 0 {
        return;
    }
    if std::fs::create_dir_all(&dir).is_err() {
        tracing::warn!(dir = %dir.display(), "XMA PCM cache: could not create cache directory");
        return;
    }
    let (tx, rx) = sync_channel::<(PcmKey, CachedWave)>(WRITE_QUEUE_CAP);
    if WRITER.set(tx).is_err() {
        return;
    }
    let preload_dir = dir.clone();
    let ram_cap = cfg.ram_bytes;
    let _ = std::thread::Builder::new()
        .name("larp XMA pcm preload".into())
        .spawn(move || preload_from_disk(&preload_dir, ram_cap));
    let disk_cap = cfg.disk_bytes;
    let _ = std::thread::Builder::new()
        .name("larp XMA pcm writer".into())
        .spawn(move || run_writer(dir, rx, disk_cap));
}

#[cfg(test)]
mod tests {
    use super::*;

    fn wave_of(val: i16, len: usize, tail: usize) -> CachedWave {
        CachedWave {
            samples: Arc::from(vec![val; len]),
            flush_tail: Arc::from(vec![val.wrapping_add(1); tail]),
            frames: 1,
        }
    }

    fn key_of(id: u8) -> PcmKey {
        PcmKey {
            content_hash: [id; 32],
            start_bit: 32,
            sample_rate: 48_000,
            channels: 2,
        }
    }

    #[test]
    fn clock_eviction_gives_referenced_entries_a_second_chance() {
        // Each wave is 16 bytes (6 + 2 i16 samples). Cap fits exactly 2 entries.
        let mut cache = PcmRamCache::new(32);
        let k1 = key_of(1);
        let k2 = key_of(2);
        let k3 = key_of(3);
        let k4 = key_of(4);
        cache.insert(k1, wave_of(10, 6, 2));
        cache.insert(k2, wave_of(20, 6, 2));
        assert_eq!(cache.len(), 2);
        assert_eq!(cache.bytes(), 32);

        // Inserting k3 clears ref bits on k1 & k2, then evicts k1 on the second lap.
        cache.insert(k3, wave_of(30, 6, 2));
        assert!(cache.get(&k1).is_none());
        assert!(cache.get(&k2).is_some());
        assert!(cache.get(&k3).is_some());

        // k2 was touched above so k2 survives while k3 (unref'd in the meantime) is cleared or evicted.
        // Force k3 unreferenced while k2 stays referenced by reading k2 once more.
        assert_eq!(cache.entries[cache.index[&k2]].referenced.load(Relaxed), true);
        cache.entries[cache.index[&k3]].referenced.store(false, Relaxed);
        cache.hand = cache.index[&k2];
        cache.insert(k4, wave_of(40, 6, 2));
        assert!(cache.get(&k2).is_some(), "referenced entry must survive via second chance");
        assert!(cache.get(&k3).is_none(), "unreferenced entry must be evicted");
        assert!(cache.get(&k4).is_some());
        assert_eq!(cache.bytes(), 32);
    }

    #[test]
    fn encode_decode_roundtrip_and_rejects_corruption() {
        let key = PcmKey::of(b"test-xma-packet-bytes", 64, 48_000, 2);
        let wave = CachedWave {
            samples: Arc::from([1i16, -2, 32767, -32768, 0, 1234]),
            flush_tail: Arc::from([7i16, -8]),
            frames: 3,
        };
        let encoded = encode(&key, &wave).unwrap();
        let (decoded_key, decoded_wave) = decode(&encoded).unwrap();
        assert_eq!(decoded_key, key);
        assert_eq!(decoded_wave, wave);

        let mut corrupted = encoded.clone();
        let last = corrupted.len() - 1;
        corrupted[last] ^= 0x01;
        assert!(decode(&corrupted).is_none());

        let mut bad_magic = encoded.clone();
        bad_magic[0] ^= 0xFF;
        assert!(decode(&bad_magic).is_none());
        assert!(decode(&encoded[..10]).is_none());
    }

    #[test]
    fn env_parsers_respect_defaults_and_bounds() {
        assert!(parse_enabled(None));
        assert!(parse_enabled(Some("1")));
        assert!(!parse_enabled(Some("0")));
        assert!(!parse_enabled(Some("OFF")));
        assert!(!parse_enabled(Some(" false ")));
        assert_eq!(parse_mb(None, 64, 512), 64);
        assert_eq!(parse_mb(Some("0"), 64, 512), 0);
        assert_eq!(parse_mb(Some("9999"), 64, 512), 512);
        assert_eq!(parse_mb(Some("bad"), 64, 512), 64);
    }
}
