//! Retail `1.0.2.1` engine-level hang and crash guards adapted from PengVIn:
//!
//! 1. `entity_lookup`: Swiss-table empty-table and empty-slot (`0x80`) termination guard at `+0x50E_B750`.
//! 2. `async_job_pool`: overflow fallback for the lock-free async job pool (`+0x54_8C0` / `+0x256_FA70`).
//! 3. `ccd_pair_lookup`: bounds, generation, null, and sentinel guards for physics CCD (`+0x573_7D0`).
//! 4. `skeleton_bone_lookup`: bounds and null guards for attachment break-transfer (`+0x131_A310`).
//! 5. `pose_locks`: fast-path bypass for skipped pose-evaluation nodes (`+0x50E_4750`).
//! 6. `water_order`: orders render-side water disturber writes across rotation (`0xA4DC080`).
//!
//! Controlled by `LARP_ENGINE_GUARDS` (default on; `0|off|false` disables).

mod async_job_pool;
mod ccd_pair_lookup;
mod entity_lookup;
mod pose_locks;
mod skeleton_bone_lookup;
mod water_order;

const RETAIL_BLAKE3: &str = "b99f876b74d4a77f03af5f878223b27bd647b5c35a79d5decd9f716504239e93";

fn enabled() -> bool {
    !std::env::var("LARP_ENGINE_GUARDS")
        .ok()
        .map(|v| v.trim().to_ascii_lowercase())
        .is_some_and(|v| matches!(v.as_str(), "0" | "off" | "false"))
}

/// Installs all four engine stability guards on retail build `1.0.2.1`.
///
/// # Safety
/// The retail image must be mapped at `base` for `size` bytes, stay mapped for the process
/// lifetime, and no title thread may be executing yet.
pub unsafe fn install(blake3_hex: &str, base: usize, size: usize) {
    if !blake3_hex.eq_ignore_ascii_case(RETAIL_BLAKE3) {
        return;
    }
    if !enabled() {
        tracing::info!("engine guards: disabled via LARP_ENGINE_GUARDS");
        return;
    }
    // SAFETY: caller guarantees mapped, idle retail image.
    unsafe {
        entity_lookup::install(base, size);
        async_job_pool::install(base, size);
        ccd_pair_lookup::install(base, size);
        skeleton_bone_lookup::install(base, size);
        pose_locks::install(base, size);
        water_order::install(base, size);
    }
}
