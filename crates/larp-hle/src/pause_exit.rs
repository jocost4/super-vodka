//! Native Pause Menu "Desligar console" entry and confirmation modal.
//!
//! Clones the Pause sidebar's Settings row (`fwuiListItem`) on `fwuiPage::OnAttachToTree`,
//! inserts it at the bottom of the Pause grid (`fwuiGrid`) right below Settings, overrides
//! its `fwuiText` label to `"Desligar console"`, and opens the title's native
//! `CAlertScreenManager` confirmation dialog before calling `lifecycle::end_title`.
#![allow(unsafe_code, non_snake_case)]

use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};

use windows_sys::Win32::System::Diagnostics::Debug::FlushInstructionCache;
use windows_sys::Win32::System::Memory::{
    MEM_COMMIT, MEM_RELEASE, MEM_RESERVE, MEMORY_BASIC_INFORMATION, PAGE_EXECUTE_READ,
    PAGE_EXECUTE_READWRITE, PAGE_EXECUTE_WRITECOPY, PAGE_GUARD, PAGE_NOACCESS, PAGE_READONLY,
    PAGE_READWRITE, PAGE_WRITECOPY, VirtualAlloc, VirtualFree, VirtualProtect, VirtualQuery,
};
use windows_sys::Win32::System::Threading::GetCurrentProcess;

const IMAGE_SIZE_APPROX: usize = 0x0B06_D000;

const FN_FWUI_APPLY_TEXT_RVA: usize = 0x1f69aa0;
const FN_CTEXT_GET_RVA: usize = 0x375d280;

const VT_FWUI_PAGE_RVA: usize = 0x61a1ac0;
const SLOT_PAGE_ON_ATTACH: usize = 26;
const FN_PAGE_ON_ATTACH_RVA: usize = 0x5949b30;

const VT_FWUI_GRID_RVA: usize = 0x631ad00;
const SLOT_GRID_DTOR: usize = 0;
const FN_GRID_DTOR_RVA: usize = 0x22cc910;

const VT_FWUI_LIST_ITEM_RVA: usize = 0x6310470;
const FN_GET_LAYOUT_POS_RVA: usize = 0x0593e40;
const VT_FWUI_TEXT_RVA: usize = 0x61a2c90;
const VT_COMP_BEHAVIOR_RVA: usize = 0x61bed90;

const VT_FWUI_IMAGE_RVA: usize = 0x619dba0;
const SLOT_IMAGE_UPDATE_DISP: usize = 31;
const FN_IMAGE_UPDATE_DISP_RVA: usize = 0x22caa20;
const FN_BASE_UPDATE_DISP_RVA: usize = 0x0591980;
const FN_GET_LAYOUT_SIZE_RVA: usize = 0x0593e30;
const FN_DISP_IS_VALID_RVA: usize = 0x530d6f0;
const GLOBAL_SF_HEAP_RVA: usize = 0xabcc310;
const VT_SHAPE_DATA_FLOAT_RVA: usize = 0x663ef50;
const FN_ARRAY_RESIZE_FILL_RVA: usize = 0x025ea80;
const FN_SHAPE_START_PATH_RVA: usize = 0x059a140;
const FN_SHAPE_MOVE_TO_RVA: usize = 0x059adf0;
const FN_SHAPE_LINE_TO_RVA: usize = 0x0598eb0;
const FN_SET_SHAPE_DATA_RVA: usize = 0x0598d50;
const TWIPS_PER_PX: f32 = 20.0;

const FN_DEEP_CLONE_RVA: usize = 0x19d49e0;
const GLOBAL_UI_ALLOC_RVA: usize = 0x69735f0;
const FN_POST_CLONE_INIT_RVA: usize = 0x195c2c0;
const FN_SET_VISIBLE_RVA: usize = 0x0b844a0;
const FN_INSERT_CHILD_RVA: usize = 0x1998580;
const FN_TRIGGER_FLOW_ACTION_RVA: usize = 0x230bb90;

const FN_PUSH_TLS_ALLOC_RVA: usize = 0x4fc9930;
const FN_POP_TLS_ALLOC_RVA: usize = 0x4fd9d80;
const FN_MEM_ALLOC_RVA: usize = 0x4d9c140;

const PAUSE_APP_HASH: u32 = 0x770f_1a11;
const PAUSE_PAGE_ID: u64 = 0xf513_ba6d_770f_1a11;
const PAUSE_GRID_ID: u64 = 0x10e9_604e_770f_1a11;
const SETTINGS_ITEM_ID: u64 = 0xb662_fc4e_770f_1a11;

const ACCEPT_COMP_HASH: u32 = 0xc427_433c;
const EXIT_EVENT_HASH: u32 = 0x4558_4954;
const EXIT_ID_XOR: u32 = 0x4558_4954;

const GLOBAL_ALERT_MGR_RVA: usize = 0x9e24df8;
const FN_ALERT_PUSH_AUTO_RVA: usize = 0x2359940;
const FN_ALERT_ON_ACTION_RVA: usize = 0x2358620;
const ALERT_ACT_PRIMARY: u32 = 0xbecd_815a;
const ALERT_STYLE_DARK: u32 = 0x9e28_94f1;

const H_EXIT_TITLE: u32 = 0x5644_0801;
const H_EXIT_BODY: u32 = 0x5644_0802;
const H_EXIT_CONFIRM: u32 = 0x5644_0803;
const H_EXIT_CANCEL: u32 = 0x5644_0804;

struct LocalizedStrings {
    label: &'static [u8],
    title: &'static [u8],
    body: &'static [u8],
    confirm: &'static [u8],
    cancel: &'static [u8],
}

const STRINGS_PT: LocalizedStrings = LocalizedStrings {
    label: b"Desligar console\0",
    title: b"DESLIGAR CONSOLE\0",
    body: b"Tem certeza que deseja encerrar o jogo? Qualquer progresso n\xC3\xA3o salvo ser\xC3\xA1 perdido.\0",
    confirm: b"CONFIRMAR\0",
    cancel: b"CANCELAR\0",
};

const STRINGS_ES: LocalizedStrings = LocalizedStrings {
    label: b"Apagar consola\0",
    title: b"APAGAR CONSOLA\0",
    body: b"\xC2\xBFSeguro que quieres cerrar el juego? Se perder\xC3\xA1 cualquier progreso no guardado.\0",
    confirm: b"CONFIRMAR\0",
    cancel: b"CANCELAR\0",
};

const STRINGS_FR: LocalizedStrings = LocalizedStrings {
    label: b"\xC3\x89teindre la console\0",
    title: b"\xC3\x89TEINDRE LA CONSOLE\0",
    body: b"Voulez-vous vraiment quitter le jeu ? Toute progression non enregistr\xC3\xA9e sera perdue.\0",
    confirm: b"CONFIRMER\0",
    cancel: b"ANNULER\0",
};

const STRINGS_DE: LocalizedStrings = LocalizedStrings {
    label: b"Konsole ausschalten\0",
    title: b"KONSOLE AUSSCHALTEN\0",
    body: b"M\xC3\xB6chtest du das Spiel wirklich beenden? Nicht gespeicherter Fortschritt geht verloren.\0",
    confirm: b"BEST\xC3\x84TIGEN\0",
    cancel: b"ABBRECHEN\0",
};

const STRINGS_IT: LocalizedStrings = LocalizedStrings {
    label: b"Spegni console\0",
    title: b"SPEGNI CONSOLE\0",
    body: b"Vuoi davvero uscire dal gioco? I progressi non salvati andranno persi.\0",
    confirm: b"CONFERMA\0",
    cancel: b"ANNULLA\0",
};

const STRINGS_EN: LocalizedStrings = LocalizedStrings {
    label: b"Turn off console\0",
    title: b"TURN OFF CONSOLE\0",
    body: b"Are you sure you want to exit the game? Any unsaved progress will be lost.\0",
    confirm: b"CONFIRM\0",
    cancel: b"CANCEL\0",
};

fn strings_for_locale(locale: &str) -> &'static LocalizedStrings {
    let lang = locale.split(['-', '_']).next().unwrap_or("");
    if lang.eq_ignore_ascii_case("pt") {
        &STRINGS_PT
    } else if lang.eq_ignore_ascii_case("es") {
        &STRINGS_ES
    } else if lang.eq_ignore_ascii_case("fr") {
        &STRINGS_FR
    } else if lang.eq_ignore_ascii_case("de") {
        &STRINGS_DE
    } else if lang.eq_ignore_ascii_case("it") {
        &STRINGS_IT
    } else {
        &STRINGS_EN
    }
}

fn strings() -> &'static LocalizedStrings {
    static CACHED: std::sync::OnceLock<&'static LocalizedStrings> = std::sync::OnceLock::new();
    CACHED.get_or_init(|| {
        let mut buf = [0u16; 85];
        let len = crate::modules::kernel::GetUserDefaultLocaleName(buf.as_mut_ptr(), buf.len() as i32);
        let locale = if len > 1 {
            String::from_utf16_lossy(&buf[..(len as usize - 1)])
        } else {
            "en-US".to_owned()
        };
        strings_for_locale(&locale)
    })
}

#[repr(C)]
struct AlertButtons {
    btn0_hash: u32,
    btn1_hash: u32,
    btn2_hash: u32,
    btn3_hash: u32,
    btn4_hash: u32,
    hold_mask: u8,
    _pad: [u8; 3],
}

static GAME_BASE: AtomicUsize = AtomicUsize::new(0);
static CAVE_END: AtomicUsize = AtomicUsize::new(0);

static ORIG_APPLY_TEXT: AtomicUsize = AtomicUsize::new(0);
static ORIG_CTEXT_GET: AtomicUsize = AtomicUsize::new(0);
static ORIG_PAGE_ON_ATTACH: AtomicUsize = AtomicUsize::new(0);
static ORIG_GRID_DTOR: AtomicUsize = AtomicUsize::new(0);
static ORIG_GET_LAYOUT_POS: AtomicUsize = AtomicUsize::new(0);
static ORIG_TRIGGER_FLOW: AtomicUsize = AtomicUsize::new(0);
static ORIG_ALERT_ON_ACTION: AtomicUsize = AtomicUsize::new(0);
static ORIG_IMAGE_UPDATE_DISP: AtomicUsize = AtomicUsize::new(0);

static PAUSE_PAGE_NODE: AtomicUsize = AtomicUsize::new(0);
static EXIT_ITEM_NODE: AtomicUsize = AtomicUsize::new(0);
static EXIT_TEXT_NODE: AtomicUsize = AtomicUsize::new(0);
static EXIT_ICON_UNFOCUSED: AtomicUsize = AtomicUsize::new(0);
static EXIT_ICON_FOCUSED: AtomicUsize = AtomicUsize::new(0);
static DRAWN_EXIT_DISP_UNFOCUSED: AtomicUsize = AtomicUsize::new(0);
static DRAWN_EXIT_DISP_FOCUSED: AtomicUsize = AtomicUsize::new(0);
static EXIT_ALERT_HANDLE: AtomicU64 = AtomicU64::new(0);
static EXIT_ALERT_ACTIVE: AtomicBool = AtomicBool::new(false);

static SAVED_GRID_NODE: AtomicUsize = AtomicUsize::new(0);
static SAVED_GRID_OLD_PTR: AtomicUsize = AtomicUsize::new(0);
static SAVED_GRID_OLD_CAP: AtomicUsize = AtomicUsize::new(0);
static SAVED_GRID_OLD_CNT: AtomicUsize = AtomicUsize::new(0);

#[inline]
fn ptr_ok(addr: usize) -> bool {
    (0x10000..0x7fff_ffff_0000).contains(&addr)
}

#[inline]
fn ptr_ok_aligned(addr: usize) -> bool {
    ptr_ok(addr) && (addr & 7) == 0
}

fn is_readable_range(addr: usize, len: usize) -> bool {
    if len == 0 {
        return ptr_ok(addr);
    }
    let Some(end) = addr.checked_add(len) else {
        return false;
    };
    if !ptr_ok(addr) || !ptr_ok(end - 1) {
        return false;
    }
    const READABLE_PROTECT: u32 = PAGE_READONLY
        | PAGE_READWRITE
        | PAGE_WRITECOPY
        | PAGE_EXECUTE_READ
        | PAGE_EXECUTE_READWRITE
        | PAGE_EXECUTE_WRITECOPY;
    let mut cur = addr;
    while cur < end {
        let mut mbi: MEMORY_BASIC_INFORMATION = unsafe { std::mem::zeroed() };
        let got = unsafe {
            VirtualQuery(
                cur as *const c_void,
                &mut mbi,
                std::mem::size_of::<MEMORY_BASIC_INFORMATION>(),
            )
        };
        if got == 0
            || mbi.State != MEM_COMMIT
            || (mbi.Protect & (PAGE_GUARD | PAGE_NOACCESS)) != 0
            || (mbi.Protect & READABLE_PROTECT) == 0
        {
            return false;
        }
        let region_end = (mbi.BaseAddress as usize).saturating_add(mbi.RegionSize);
        if region_end <= cur {
            return false;
        }
        cur = region_end;
    }
    true
}

#[inline]
fn is_leaf_vt(vt_rva: usize) -> bool {
    matches!(vt_rva, VT_FWUI_TEXT_RVA | VT_FWUI_IMAGE_RVA)
}

unsafe fn is_ui_node(addr: usize) -> bool {
    ptr_ok_aligned(addr)
        && is_readable_range(addr, 0x88)
        && unsafe { read64(addr) }.and_then(rva_if_image).is_some()
}

#[inline]
unsafe fn read64(addr: usize) -> Option<usize> {
    ptr_ok(addr).then(|| unsafe { (addr as *const usize).read_unaligned() })
}

#[inline]
unsafe fn read32(addr: usize) -> Option<u32> {
    ptr_ok(addr).then(|| unsafe { (addr as *const u32).read_unaligned() })
}

#[inline]
fn rva_if_image(addr: usize) -> Option<usize> {
    let base = GAME_BASE.load(Ordering::Relaxed);
    if base != 0 && addr >= base && addr < base + IMAGE_SIZE_APPROX {
        Some(addr - base)
    } else {
        None
    }
}

unsafe fn child_slot(node: usize, index: usize) -> Option<usize> {
    if !ptr_ok_aligned(node) || !is_readable_range(node, 0x178) {
        return None;
    }
    let vt = unsafe { read64(node) }.and_then(rva_if_image).unwrap_or(0);
    if vt == 0 || is_leaf_vt(vt) {
        return None;
    }
    let cnt = unsafe { read32(node + 0x16c)? } as usize;
    let arr = unsafe { read64(node + 0x170)? };
    if cnt == 0
        || cnt > 64
        || index >= cnt
        || !ptr_ok_aligned(arr)
        || !is_readable_range(arr, cnt * 8)
    {
        return None;
    }
    let ch = unsafe { read64(arr + index * 8)? };
    unsafe { is_ui_node(ch) }.then_some(ch)
}

unsafe fn children(node: usize) -> Vec<(usize, usize)> {
    if !ptr_ok_aligned(node) || !is_readable_range(node, 0x178) {
        return Vec::new();
    }
    let vt = unsafe { read64(node) }.and_then(rva_if_image).unwrap_or(0);
    if vt == 0 || is_leaf_vt(vt) {
        return Vec::new();
    }
    let cnt = unsafe { read32(node + 0x16c) }.unwrap_or(0) as usize;
    let arr = unsafe { read64(node + 0x170) }.unwrap_or(0);
    if cnt == 0 || cnt > 64 || !ptr_ok_aligned(arr) || !is_readable_range(arr, cnt * 8) {
        return Vec::new();
    }
    let mut out = Vec::with_capacity(cnt);
    for i in 0..cnt {
        let ch = unsafe { read64(arr + i * 8) }.unwrap_or(0);
        if ch == 0 {
            continue;
        }
        if !unsafe { is_ui_node(ch) } {
            return Vec::new();
        }
        out.push((i, ch));
    }
    out
}

unsafe fn find_node_dfs(
    root: usize,
    want_vt_rva: usize,
    want_id: u64,
    max_depth: usize,
    visited: &mut usize,
) -> Option<usize> {
    if !ptr_ok_aligned(root) || !is_readable_range(root, 0x88) || *visited >= 512 {
        return None;
    }
    *visited += 1;
    let vt = unsafe { read64(root) }.and_then(rva_if_image).unwrap_or(0);
    if vt == 0 {
        return None;
    }
    let id = unsafe { read64(root + 0x80) }.unwrap_or(0) as u64;
    if vt == want_vt_rva && (want_id == 0 || id == want_id) {
        return Some(root);
    }
    if max_depth == 0 || is_leaf_vt(vt) {
        return None;
    }
    unsafe { children(root) }
        .into_iter()
        .find_map(|(_, ch)| unsafe { find_node_dfs(ch, want_vt_rva, want_id, max_depth - 1, visited) })
}

unsafe fn walk_clone(
    source: usize,
    clone: usize,
    depth: usize,
    visit: &mut impl FnMut(usize, usize),
) {
    if depth > 8 {
        return;
    }
    visit(source, clone);
    for (i, src_ch) in unsafe { children(source) } {
        if let Some(ch) = unsafe { child_slot(clone, i) }
            && unsafe { read64(ch) }.is_some_and(|vt| Some(vt) == unsafe { read64(src_ch) })
        {
            unsafe { walk_clone(src_ch, ch, depth + 1, visit) };
        }
    }
}

unsafe fn customize_clone(node: usize, id_xor: u32, out_images: &mut Vec<(usize, u8)>) {
    let vt = unsafe { read64(node) }.and_then(rva_if_image).unwrap_or(0);
    let id = unsafe { read64(node + 0x80) }.unwrap_or(0) as u64;
    if (id as u32) == PAUSE_APP_HASH {
        let new_hi = ((id >> 32) as u32) ^ id_xor;
        let new_id = (id & 0xffff_ffff) | ((new_hi as u64) << 32);
        unsafe { std::ptr::write_volatile((node + 0x80) as *mut u64, new_id) };
    }
    if vt == VT_FWUI_IMAGE_RVA {
        let vis = (unsafe { read32(node + 0x154) }.unwrap_or(0) & 0xff) as u8;
        out_images.push((node, vis));
    }
}

unsafe fn patch_accept_behavior(item: usize, event_hash: u32) -> bool {
    let Some(bag) = (unsafe { read64(item + 0x78) }) else {
        return false;
    };
    if !ptr_ok(bag) {
        return false;
    }
    let arr = unsafe { read64(bag) }.unwrap_or(0);
    let cnt = (unsafe { read32(bag + 8) }.unwrap_or(0) & 0xffff) as usize;
    if !ptr_ok(arr) || cnt == 0 || cnt > 32 {
        return false;
    }
    for i in 0..cnt {
        let Some(comp) = (unsafe { read64(arr + i * 8) }) else {
            continue;
        };
        if !ptr_ok(comp) {
            continue;
        }
        let cvt = unsafe { read64(comp) }.and_then(rva_if_image).unwrap_or(0);
        if cvt == VT_COMP_BEHAVIOR_RVA && unsafe { read32(comp + 0x38) } == Some(ACCEPT_COMP_HASH) {
            let old = unsafe { read32(comp + 0x78) }.unwrap_or(0);
            unsafe { std::ptr::write_volatile((comp + 0x78) as *mut u32, event_hash) };
            return old != 0;
        }
    }
    false
}

unsafe fn set_node_visible(node: usize, visible: bool) {
    let base = GAME_BASE.load(Ordering::Relaxed);
    if base == 0 || !ptr_ok(node) {
        return;
    }
    let set_visible: extern "win64" fn(usize, u8) =
        unsafe { std::mem::transmute(base + FN_SET_VISIBLE_RVA) };
    set_visible(node, u8::from(visible));
}

unsafe fn clone_sidebar_item(
    base: usize,
    ui_alloc: usize,
    ps: usize,
    settings_item: usize,
) -> Option<(usize, usize, usize, usize)> {
    let deep_clone: extern "win64" fn(usize, usize, *mut usize, usize) -> u8 =
        unsafe { std::mem::transmute(base + FN_DEEP_CLONE_RVA) };
    let mut clone: usize = 0;
    let _ = deep_clone(settings_item, ps, &mut clone as *mut usize, ui_alloc);
    if clone == 0 || clone == settings_item {
        return None;
    }
    let post_clone_init: extern "win64" fn(usize) =
        unsafe { std::mem::transmute(base + FN_POST_CLONE_INIT_RVA) };
    post_clone_init(clone);

    let mut visited = 0usize;
    let settings_text =
        unsafe { find_node_dfs(settings_item, VT_FWUI_TEXT_RVA, 0, 8, &mut visited) }.unwrap_or(0);
    let mut text_node: usize = 0;
    let mut images: Vec<(usize, u8)> = Vec::new();
    unsafe {
        walk_clone(settings_item, clone, 0, &mut |source, node| {
            if settings_text != 0 && source == settings_text {
                text_node = node;
            }
            customize_clone(node, EXIT_ID_XOR, &mut images);
        });
        patch_accept_behavior(clone, EXIT_EVENT_HASH);
        set_node_visible(clone, true);
    }
    let (icon_unfoc, icon_foc) = match images.as_slice() {
        [(a, va), (b, vb), ..] if *va == 0 && *vb != 0 => (*b, *a),
        [(a, _), (b, _), ..] => (*a, *b),
        [(a, _)] => (*a, 0),
        _ => (0, 0),
    };
    Some((clone, text_node, icon_unfoc, icon_foc))
}

unsafe fn inject_exit_entry(page: usize) {
    let base = GAME_BASE.load(Ordering::Relaxed);
    if base == 0 {
        return;
    }
    let mut visited = 0usize;
    let Some(grid) = (unsafe { find_node_dfs(page, VT_FWUI_GRID_RVA, PAUSE_GRID_ID, 10, &mut visited) })
    else {
        return;
    };

    let nch = unsafe { read32(grid + 0x16c) }.unwrap_or(0) as usize;
    let ch_arr = unsafe { read64(grid + 0x170) }.unwrap_or(0);
    if nch == 0 || nch > 32 || !ptr_ok_aligned(ch_arr) || !is_readable_range(ch_arr, nch * 8) {
        return;
    }

    let mut settings_item = 0usize;
    let exit_hi = ((SETTINGS_ITEM_ID >> 32) as u32) ^ EXIT_ID_XOR;
    let exit_item_id = (SETTINGS_ITEM_ID & 0xffff_ffff) | ((exit_hi as u64) << 32);
    for i in 0..nch {
        let Some(item) = (unsafe { read64(ch_arr + i * 8) }) else {
            continue;
        };
        if !unsafe { is_ui_node(item) } {
            continue;
        }
        let vt = unsafe { read64(item) }.and_then(rva_if_image).unwrap_or(0);
        let id = unsafe { read64(item + 0x80) }.unwrap_or(0) as u64;
        if vt == VT_FWUI_LIST_ITEM_RVA {
            if id == exit_item_id {
                return;
            }
            if id == SETTINGS_ITEM_ID {
                settings_item = item;
            }
        }
    }
    if settings_item == 0 {
        return;
    }

    let ui_alloc = unsafe { read64(base + GLOBAL_UI_ALLOC_RVA) }.unwrap_or(0);
    if ui_alloc == 0 {
        return;
    }
    let Some(get_ps_addr) = (unsafe { read64(base + VT_FWUI_LIST_ITEM_RVA + 0x10) }) else {
        return;
    };
    let get_ps: extern "win64" fn(usize) -> usize = unsafe { std::mem::transmute(get_ps_addr) };
    let ps = get_ps(settings_item);
    if ps == 0 {
        return;
    }

    // Grow `grid->m_Children` once without freeing `.ymt`-owned `old_ptr`.
    let old_cap = unsafe { read32(grid + 0x168) }.unwrap_or(0) as usize;
    let old_cnt = unsafe { read32(grid + 0x16c) }.unwrap_or(0) as usize;
    let old_ptr = unsafe { read64(grid + 0x170) }.unwrap_or(0);
    if old_cnt + 1 > old_cap && old_cnt > 0 && ptr_ok(old_ptr) {
        let new_cap: u32 = (old_cnt + 4).max(16) as u32;
        let new_bytes = (new_cap as usize) * 8;
        unsafe {
            let push_alloc: extern "win64" fn(*mut usize, u32) =
                std::mem::transmute(base + FN_PUSH_TLS_ALLOC_RVA);
            let mem_alloc: extern "win64" fn(usize, usize) -> usize =
                std::mem::transmute(base + FN_MEM_ALLOC_RVA);
            let pop_alloc: extern "win64" fn(usize) =
                std::mem::transmute(base + FN_POP_TLS_ALLOC_RVA);
            let mut guard: [usize; 4] = [0; 4];
            push_alloc(guard.as_mut_ptr(), 0);
            let new_buf = mem_alloc(8, new_bytes);
            pop_alloc(guard[0]);
            if ptr_ok(new_buf) {
                std::ptr::copy_nonoverlapping(old_ptr as *const usize, new_buf as *mut usize, old_cnt);
                std::ptr::write_volatile((grid + 0x170) as *mut usize, new_buf);
                std::ptr::write_volatile((grid + 0x168) as *mut u32, new_cap);
                SAVED_GRID_NODE.store(grid, Ordering::Release);
                SAVED_GRID_OLD_PTR.store(old_ptr, Ordering::Release);
                SAVED_GRID_OLD_CAP.store(old_cap, Ordering::Release);
                SAVED_GRID_OLD_CNT.store(old_cnt, Ordering::Release);
            }
        }
    }

    let insert_child: extern "win64" fn(usize, usize, i32) -> u8 =
        unsafe { std::mem::transmute(base + FN_INSERT_CHILD_RVA) };
    if let Some((clone, text_node, icon_unfoc, icon_foc)) =
        unsafe { clone_sidebar_item(base, ui_alloc, ps, settings_item) }
    {
        EXIT_ICON_UNFOCUSED.store(icon_unfoc, Ordering::Release);
        EXIT_ICON_FOCUSED.store(icon_foc, Ordering::Release);
        DRAWN_EXIT_DISP_UNFOCUSED.store(0, Ordering::Release);
        DRAWN_EXIT_DISP_FOCUSED.store(0, Ordering::Release);
        EXIT_ITEM_NODE.store(clone, Ordering::Release);
        EXIT_TEXT_NODE.store(text_node, Ordering::Release);
        let ok = insert_child(grid, clone, -1);
        tracing::info!(ok, clone = format_args!("{clone:#x}"), "pause_exit: injected Pause Menu exit row");
    }
}

unsafe extern "win64" fn hk_apply_text(node: usize, disp: usize, mut text: usize, dirty: u32) {
    if node != 0 && node == EXIT_TEXT_NODE.load(Ordering::Acquire) {
        text = strings().label.as_ptr() as usize;
    }
    let orig: extern "win64" fn(usize, usize, usize, u32) =
        unsafe { std::mem::transmute(ORIG_APPLY_TEXT.load(Ordering::Acquire)) };
    orig(node, disp, text, dirty);
}

unsafe extern "win64" fn hk_ctext_get(ctx: usize, hash: u32, flag: u32) -> *const u8 {
    if EXIT_ALERT_ACTIVE.load(Ordering::Acquire) {
        let s = strings();
        match hash {
            H_EXIT_TITLE => return s.title.as_ptr(),
            H_EXIT_BODY => return s.body.as_ptr(),
            H_EXIT_CONFIRM => return s.confirm.as_ptr(),
            H_EXIT_CANCEL => return s.cancel.as_ptr(),
            _ => {}
        }
    }
    let orig: extern "win64" fn(usize, u32, u32) -> *const u8 =
        unsafe { std::mem::transmute(ORIG_CTEXT_GET.load(Ordering::Acquire)) };
    orig(ctx, hash, flag)
}

unsafe extern "win64" fn hk_page_on_attach(page: usize) {
    let orig: extern "win64" fn(usize) =
        unsafe { std::mem::transmute(ORIG_PAGE_ON_ATTACH.load(Ordering::Acquire)) };
    orig(page);
    let id = unsafe { read64(page + 0x80) }.unwrap_or(0) as u64;
    if id == PAUSE_PAGE_ID {
        EXIT_ALERT_ACTIVE.store(false, Ordering::Release);
        EXIT_ALERT_HANDLE.store(0, Ordering::Release);
        PAUSE_PAGE_NODE.store(page, Ordering::Release);
        if EXIT_ITEM_NODE.load(Ordering::Acquire) == 0 {
            unsafe { inject_exit_entry(page) };
        }
    }
}

unsafe extern "win64" fn hk_grid_dtor(grid: usize, flags: u32) -> usize {
    if grid != 0 && grid == SAVED_GRID_NODE.load(Ordering::Acquire) {
        let saved_grid = SAVED_GRID_NODE.swap(0, Ordering::AcqRel);
        let old_ptr = SAVED_GRID_OLD_PTR.swap(0, Ordering::AcqRel);
        let old_cap = SAVED_GRID_OLD_CAP.swap(0, Ordering::AcqRel);
        let old_cnt = SAVED_GRID_OLD_CNT.swap(0, Ordering::AcqRel);
        if saved_grid == grid && ptr_ok(old_ptr) && old_cnt > 0 {
            unsafe {
                std::ptr::write_volatile((grid + 0x170) as *mut usize, old_ptr);
                std::ptr::write_volatile((grid + 0x16c) as *mut u32, old_cnt as u32);
                std::ptr::write_volatile((grid + 0x168) as *mut u32, old_cap as u32);
            }
        }
        PAUSE_PAGE_NODE.store(0, Ordering::Release);
        EXIT_ITEM_NODE.store(0, Ordering::Release);
        EXIT_TEXT_NODE.store(0, Ordering::Release);
        EXIT_ICON_UNFOCUSED.store(0, Ordering::Release);
        EXIT_ICON_FOCUSED.store(0, Ordering::Release);
        DRAWN_EXIT_DISP_UNFOCUSED.store(0, Ordering::Release);
        DRAWN_EXIT_DISP_FOCUSED.store(0, Ordering::Release);
    }
    let orig: extern "win64" fn(usize, u32) -> usize =
        unsafe { std::mem::transmute(ORIG_GRID_DTOR.load(Ordering::Acquire)) };
    orig(grid, flags)
}

unsafe extern "win64" fn hk_get_layout_pos(node: usize, out_pos: *mut [f32; 2]) {
    let orig: extern "win64" fn(usize, *mut [f32; 2]) =
        unsafe { std::mem::transmute(ORIG_GET_LAYOUT_POS.load(Ordering::Acquire)) };
    orig(node, out_pos);
    if node != 0 && !out_pos.is_null() && node == EXIT_ITEM_NODE.load(Ordering::Acquire) {
        let item_h = f32::from_bits(unsafe { read32(node + 0x11c) }.unwrap_or(0));
        let cur_y = unsafe { (*out_pos)[1] };
        let eff_item_h = if item_h > 10.0 { item_h } else { 128.0 };
        unsafe { (*out_pos)[1] = (-eff_item_h * 0.45).min(cur_y) };
    }
}

unsafe fn push_exit_confirm_modal() {
    if EXIT_ALERT_HANDLE.load(Ordering::Acquire) != 0 {
        return;
    }
    let base = GAME_BASE.load(Ordering::Relaxed);
    let mgr = if base == 0 {
        0
    } else {
        unsafe { read64(base + GLOBAL_ALERT_MGR_RVA) }.unwrap_or(0)
    };
    if !ptr_ok(mgr) {
        tracing::warn!("pause_exit: alert manager unavailable, keeping title running");
        return;
    }
    let buttons = AlertButtons {
        btn0_hash: H_EXIT_CONFIRM,
        btn1_hash: H_EXIT_CANCEL,
        btn2_hash: 0,
        btn3_hash: 0,
        btn4_hash: 0,
        hold_mask: 0,
        _pad: [0; 3],
    };
    let push_auto: extern "win64" fn(usize, u32, u32, *const AlertButtons, u32) -> u64 =
        unsafe { std::mem::transmute(base + FN_ALERT_PUSH_AUTO_RVA) };
    EXIT_ALERT_ACTIVE.store(true, Ordering::Release);
    let handle = push_auto(mgr, H_EXIT_TITLE, H_EXIT_BODY, &buttons, ALERT_STYLE_DARK);
    if handle == 0 {
        EXIT_ALERT_ACTIVE.store(false, Ordering::Release);
        tracing::warn!("pause_exit: confirmation dialog push returned 0, keeping title running");
        return;
    }
    EXIT_ALERT_HANDLE.store(handle, Ordering::Release);
}

unsafe extern "win64" fn hk_trigger_flow_action(
    hash_ptr: *const u32,
    flow_ctx: *const c_void,
    flags: u32,
) -> u32 {
    let orig: extern "win64" fn(*const u32, *const c_void, u32) -> u32 =
        unsafe { std::mem::transmute(ORIG_TRIGGER_FLOW.load(Ordering::Acquire)) };
    let hash = if hash_ptr.is_null() {
        None
    } else {
        Some(unsafe { *hash_ptr })
    };
    if matches!(hash, Some(h) if h == EXIT_EVENT_HASH) && (flags & 0x48) != 0 {
        unsafe { push_exit_confirm_modal() };
        return 1;
    }
    orig(hash_ptr, flow_ctx, flags)
}

unsafe extern "win64" fn hk_alert_on_action(mgr: usize, event_obj: usize) {
    let orig: extern "win64" fn(usize, usize) =
        unsafe { std::mem::transmute(ORIG_ALERT_ON_ACTION.load(Ordering::Acquire)) };
    let expected = EXIT_ALERT_HANDLE.load(Ordering::Acquire);
    let mut confirmed = false;
    if expected != 0 && ptr_ok(event_obj) {
        let handle = unsafe { read64(event_obj + 0x08) }.unwrap_or(0) as u64;
        let action = unsafe { read32(event_obj + 0x10) }.unwrap_or(0);
        if handle == expected {
            EXIT_ALERT_HANDLE.store(0, Ordering::Release);
            EXIT_ALERT_ACTIVE.store(false, Ordering::Release);
            confirmed = action == ALERT_ACT_PRIMARY;
        }
    }
    orig(mgr, event_obj);
    if confirmed {
        crate::modules::lifecycle::end_title("console shutdown", Box::new(|| {}));
    }
}

/// Builds a Scaleform vector power (`IO` / `⏻`) icon matching the game's thin-stroke HUD icons.
unsafe fn build_power_shape(base: usize, w_px: f32, h_px: f32, focused: bool) -> usize {
    let heap = match unsafe { read64(base + GLOBAL_SF_HEAP_RVA) } {
        Some(h) if ptr_ok(h) => h,
        _ => return 0,
    };
    let heap_vt = match unsafe { read64(heap) } {
        Some(v) if ptr_ok(v) => v,
        _ => return 0,
    };
    let alloc_addr = match unsafe { read64(heap_vt + 0x50) } {
        Some(f) if ptr_ok(f) => f,
        _ => return 0,
    };
    let realloc_addr = match unsafe { read64(heap_vt + 0x58) } {
        Some(f) if ptr_ok(f) => f,
        _ => return 0,
    };
    let heap_alloc: extern "win64" fn(usize, usize, usize) -> usize =
        unsafe { std::mem::transmute(alloc_addr) };
    let heap_realloc: extern "win64" fn(usize, usize, usize) -> usize =
        unsafe { std::mem::transmute(realloc_addr) };

    let shape = heap_alloc(heap, 0x80, 0);
    if shape == 0 {
        return 0;
    }
    unsafe {
        std::ptr::write_bytes(shape as *mut u8, 0, 0x80);
        std::ptr::write_volatile(shape as *mut usize, base + VT_SHAPE_DATA_FLOAT_RVA);
        std::ptr::write_volatile((shape + 0x08) as *mut u32, 1);
        std::ptr::write_volatile((shape + 0x48) as *mut usize, shape + 0x68);
    }

    let argb: u32 = if focused { 0xFF_000000 } else { 0xFF_FFFFFF };
    let dim = w_px.min(h_px);
    let scale = (dim * 0.78) / 24.0;
    let ox = (w_px - 24.0 * scale) * 0.5;
    let oy = (h_px - 24.0 * scale) * 0.5;

    let resize_fill: extern "win64" fn(usize, usize, usize) =
        unsafe { std::mem::transmute(base + FN_ARRAY_RESIZE_FILL_RVA) };
    resize_fill(shape + 0x18, shape + 0x18, 1);
    let fill_data = unsafe { read64(shape + 0x18) }.unwrap_or(0);
    if ptr_ok(fill_data) {
        unsafe {
            std::ptr::write_volatile(fill_data as *mut u32, argb);
            std::ptr::write_volatile((fill_data + 0x08) as *mut usize, 0);
        }
    }

    let start_path: extern "win64" fn(usize, u32, u32) =
        unsafe { std::mem::transmute(base + FN_SHAPE_START_PATH_RVA) };
    let move_to: extern "win64" fn(usize, f32, f32) =
        unsafe { std::mem::transmute(base + FN_SHAPE_MOVE_TO_RVA) };
    let line_to: extern "win64" fn(usize, f32, f32) =
        unsafe { std::mem::transmute(base + FN_SHAPE_LINE_TO_RVA) };
    let pt = |x: f32, y: f32| -> (f32, f32) {
        ((ox + x * scale) * TWIPS_PER_PX, (oy + y * scale) * TWIPS_PER_PX)
    };

    // Single closed polygon from Power.svg (24x24 viewBox) with a zero-width bridge between ring and bar.
    const POWER_POLY: &[(f32, f32)] = &[
        (1.24, 14.23), (1.26, 12.00), (1.71, 9.90), (2.55, 7.98), (3.72, 6.27), (5.20, 4.81), (5.88, 4.48), (6.58, 4.49),
        (7.20, 4.78), (7.65, 5.31), (7.82, 6.04), (7.79, 6.33), (7.71, 6.60), (7.58, 6.86), (7.41, 7.09), (7.20, 7.29),
        (6.15, 8.33), (5.32, 9.55), (4.73, 10.92), (4.43, 12.41), (4.43, 14.00), (4.93, 16.02), (5.93, 17.79), (7.36, 19.23),
        (9.12, 20.25), (11.13, 20.77), (13.78, 20.61), (16.10, 19.62), (17.95, 17.95), (19.18, 15.76), (19.62, 13.20), (19.49, 11.80),
        (19.12, 10.49), (18.53, 9.29), (17.75, 8.21), (16.80, 7.29), (16.59, 7.09), (16.42, 6.86), (16.29, 6.60), (16.21, 6.32),
        (16.19, 6.04), (16.35, 5.31), (16.80, 4.78), (17.41, 4.48), (18.10, 4.46), (18.77, 4.78), (20.13, 6.09), (21.25, 7.62),
        (22.09, 9.34), (22.62, 11.21), (22.80, 13.20), (22.20, 16.75), (20.54, 19.81), (18.02, 22.17), (14.84, 23.62), (11.21, 23.97),
        (8.21, 23.32), (5.58, 21.89), (3.46, 19.81), (1.96, 17.21), (1.24, 14.23),
        (12.00, 0.00), (11.49, 0.08), (11.06, 0.31), (10.71, 0.65), (10.49, 1.09), (10.40, 1.59), (10.40, 8.93), (10.49, 9.43),
        (10.71, 9.87), (11.06, 10.21), (11.49, 10.44), (12.00, 10.52), (12.50, 10.44), (12.94, 10.21), (13.28, 9.87), (13.51, 9.43),
        (13.59, 8.93), (13.59, 1.59), (13.51, 1.09), (13.28, 0.65), (12.94, 0.31), (12.50, 0.08), (12.00, 0.00),
    ];

    start_path(shape, 1, 0);
    let p0 = pt(POWER_POLY[0].0, POWER_POLY[0].1);
    move_to(shape, p0.0, p0.1);
    for &(x, y) in &POWER_POLY[1..] {
        let p = pt(x, y);
        line_to(shape, p.0, p.1);
    }
    line_to(shape, p0.0, p0.1);

    let arr_ptr = shape + 0x68;
    let mut data_ptr = unsafe { read64(arr_ptr) }.unwrap_or(0);
    let size = unsafe { read64(arr_ptr + 0x08) }.unwrap_or(0);
    let cap = unsafe { read64(arr_ptr + 0x10) }.unwrap_or(0);
    let new_size = size + 1;
    if cap < new_size {
        let mut new_cap = new_size + (new_size >> 2);
        new_cap = (new_cap + 3) & !3;
        data_ptr = if ptr_ok(data_ptr) {
            heap_realloc(heap, data_ptr, new_cap)
        } else {
            heap_alloc(heap, new_cap, 0)
        };
        if !ptr_ok(data_ptr) {
            return 0;
        }
        unsafe {
            std::ptr::write_volatile(arr_ptr as *mut usize, data_ptr);
            std::ptr::write_volatile((arr_ptr + 0x10) as *mut usize, new_cap);
        }
    }
    unsafe {
        std::ptr::write_volatile((arr_ptr + 0x08) as *mut usize, new_size);
        std::ptr::write_volatile((data_ptr + size) as *mut u8, 6u8);
        std::ptr::write_volatile((shape + 0x10) as *mut u32, 5u32);
    }
    shape
}

unsafe extern "win64" fn hk_image_update_disp(node: usize, disp: usize, dirty: usize) {
    let exit_unfoc = EXIT_ICON_UNFOCUSED.load(Ordering::Acquire);
    let exit_foc = EXIT_ICON_FOCUSED.load(Ordering::Acquire);
    if node != 0 && (node == exit_unfoc || node == exit_foc) {
        let base = GAME_BASE.load(Ordering::Relaxed);
        let focused = node == exit_foc;

        let base_upd: extern "win64" fn(usize, usize, usize) =
            unsafe { std::mem::transmute(base + FN_BASE_UPDATE_DISP_RVA) };
        base_upd(node, disp, dirty);

        let disp_valid: extern "win64" fn(usize) -> u8 =
            unsafe { std::mem::transmute(base + FN_DISP_IS_VALID_RVA) };
        if disp != 0 && disp_valid(disp) != 0 {
            let disp_slot = if focused {
                &DRAWN_EXIT_DISP_FOCUSED
            } else {
                &DRAWN_EXIT_DISP_UNFOCUSED
            };
            let flags14d = (unsafe { read32(node + 0x14c) }.unwrap_or(0) >> 8) & 0xff;
            if disp_slot.load(Ordering::Acquire) != disp || (flags14d & 6) != 0 {
                let get_sz: extern "win64" fn(usize) -> *const [f32; 2] =
                    unsafe { std::mem::transmute(base + FN_GET_LAYOUT_SIZE_RVA) };
                let sz_ptr = get_sz(node);
                let (w, h) = if !sz_ptr.is_null() {
                    let s = unsafe { *sz_ptr };
                    (s[0], s[1])
                } else {
                    (64.0, 64.0)
                };
                if w > 1.0 && h > 1.0 {
                    let shape = unsafe { build_power_shape(base, w, h, focused) };
                    if shape != 0 {
                        let set_shape: extern "win64" fn(usize, usize) =
                            unsafe { std::mem::transmute(base + FN_SET_SHAPE_DATA_RVA) };
                        set_shape(disp, shape);
                        disp_slot.store(disp, Ordering::Release);
                    }
                }
            }
        }
        return;
    }

    let orig: extern "win64" fn(usize, usize, usize) =
        unsafe { std::mem::transmute(ORIG_IMAGE_UPDATE_DISP.load(Ordering::Acquire)) };
    orig(node, disp, dirty);
}

unsafe fn alloc_near(near: usize, size: usize) -> Option<usize> {
    let step: usize = 0x10000;
    for delta in (0x0B10_0000usize..0x5000_0000usize).step_by(step) {
        let addr = near.wrapping_add(delta) & !0xffff;
        let p = unsafe { VirtualAlloc(addr as *mut c_void, size, MEM_COMMIT | MEM_RESERVE, PAGE_EXECUTE_READWRITE) }
            as usize;
        if p != 0 && (p as isize - near as isize).abs() < 0x7000_0000 {
            return Some(p);
        }
    }
    for delta in (0x0010_0000usize..0x5000_0000usize).step_by(step) {
        if near <= delta + 0x10000 {
            break;
        }
        let addr = (near - delta) & !0xffff;
        let p = unsafe { VirtualAlloc(addr as *mut c_void, size, MEM_COMMIT | MEM_RESERVE, PAGE_EXECUTE_READWRITE) }
            as usize;
        if p != 0 && (p as isize - near as isize).abs() < 0x7000_0000 {
            return Some(p);
        }
    }
    None
}

enum InstalledHook {
    Inline { target: usize, orig_qword: u64, orig_store: &'static AtomicUsize },
    Vtable { slot_addr: usize, orig_fn: usize, orig_store: &'static AtomicUsize },
}

impl InstalledHook {
    unsafe fn rollback(self) {
        match self {
            Self::Inline { target, orig_qword, orig_store } => {
                let mut old_prot = 0u32;
                if unsafe { VirtualProtect(target as *mut c_void, 8, PAGE_EXECUTE_READWRITE, &mut old_prot) } != 0 {
                    unsafe {
                        std::ptr::write_volatile(target as *mut u64, orig_qword);
                        VirtualProtect(target as *mut c_void, 8, old_prot, &mut old_prot);
                        FlushInstructionCache(GetCurrentProcess(), target as *const c_void, 8);
                    }
                }
                orig_store.store(0, Ordering::SeqCst);
            }
            Self::Vtable { slot_addr, orig_fn, orig_store } => {
                let mut old_prot = 0u32;
                if unsafe { VirtualProtect(slot_addr as *mut c_void, 8, PAGE_READWRITE, &mut old_prot) } != 0 {
                    unsafe {
                        std::ptr::write_volatile(slot_addr as *mut usize, orig_fn);
                        VirtualProtect(slot_addr as *mut c_void, 8, old_prot, &mut old_prot);
                    }
                }
                orig_store.store(0, Ordering::SeqCst);
            }
        }
    }
}

unsafe fn hook_vtable_slot(
    name: &str,
    vt_addr: usize,
    slot: usize,
    expected_fn: usize,
    new_fn: usize,
    orig_store: &'static AtomicUsize,
    installed: &mut Vec<InstalledHook>,
) -> bool {
    let slot_addr = vt_addr + slot * 8;
    let cur = unsafe { (slot_addr as *const usize).read_unaligned() };
    if cur != expected_fn {
        tracing::warn!(name, got = format_args!("{cur:#x}"), expected = format_args!("{expected_fn:#x}"), "pause_exit: vtable mismatch");
        return false;
    }
    orig_store.store(cur, Ordering::SeqCst);
    let mut old_prot = 0u32;
    if unsafe { VirtualProtect(slot_addr as *mut c_void, 8, PAGE_READWRITE, &mut old_prot) } == 0 {
        return false;
    }
    unsafe {
        std::ptr::write_volatile(slot_addr as *mut usize, new_fn);
        VirtualProtect(slot_addr as *mut c_void, 8, old_prot, &mut old_prot);
    }
    installed.push(InstalledHook::Vtable { slot_addr, orig_fn: cur, orig_store });
    true
}

unsafe fn hook_inline_n(
    name: &str,
    target: usize,
    expected: &[u8],
    new_fn: usize,
    orig_store: &'static AtomicUsize,
    cave_cursor: &mut usize,
    installed: &mut Vec<InstalledHook>,
) -> bool {
    let n = expected.len();
    let cur = unsafe { std::slice::from_raw_parts(target as *const u8, 8) };
    if &cur[..n] != expected {
        tracing::warn!(name, target = format_args!("{target:#x}"), bytes = ?&cur[..n], "pause_exit: prologue mismatch");
        return false;
    }
    let orig_qword = u64::from_le_bytes(cur.try_into().unwrap());
    let cave_end = CAVE_END.load(Ordering::Relaxed);
    if cave_end != 0 && *cave_cursor + 64 > cave_end {
        return false;
    }
    let tramp = *cave_cursor;
    *cave_cursor += 32;
    let mut tbuf = [0u8; 24];
    tbuf[..n].copy_from_slice(expected);
    tbuf[n..n + 6].copy_from_slice(&[0xff, 0x25, 0x00, 0x00, 0x00, 0x00]);
    tbuf[n + 6..n + 14].copy_from_slice(&((target + n) as u64).to_le_bytes());
    unsafe { std::ptr::copy_nonoverlapping(tbuf.as_ptr(), tramp as *mut u8, n + 14) };
    orig_store.store(tramp, Ordering::SeqCst);

    let stub = *cave_cursor;
    *cave_cursor += 32;
    let mut sbuf = [0u8; 14];
    sbuf[0..6].copy_from_slice(&[0xff, 0x25, 0x00, 0x00, 0x00, 0x00]);
    sbuf[6..14].copy_from_slice(&(new_fn as u64).to_le_bytes());
    unsafe { std::ptr::copy_nonoverlapping(sbuf.as_ptr(), stub as *mut u8, 14) };

    let rel = (stub as isize) - ((target + 5) as isize);
    let Ok(rel32) = i32::try_from(rel) else {
        return false;
    };
    let mut patch = [0u8; 8];
    patch.copy_from_slice(cur);
    patch[0] = 0xe9;
    patch[1..5].copy_from_slice(&rel32.to_le_bytes());
    for b in &mut patch[5..n] {
        *b = 0x90;
    }

    let mut old_prot = 0u32;
    if unsafe { VirtualProtect(target as *mut c_void, 8, PAGE_EXECUTE_READWRITE, &mut old_prot) } == 0 {
        return false;
    }
    unsafe {
        std::ptr::write_volatile(target as *mut u64, u64::from_le_bytes(patch));
        VirtualProtect(target as *mut c_void, 8, old_prot, &mut old_prot);
        FlushInstructionCache(GetCurrentProcess(), target as *const c_void, 8);
    }
    installed.push(InstalledHook::Inline { target, orig_qword, orig_store });
    true
}

/// Installs native Pause Menu exit entry hooks on supported builds.
/// Set `LARP_PAUSE_EXIT=0` to disable.
pub fn install_for(blake3_hex: &str, base: usize) {
    if std::env::var("LARP_PAUSE_EXIT").is_ok_and(|v| v.trim() == "0") {
        tracing::info!("pause_exit: disabled via LARP_PAUSE_EXIT=0");
        return;
    }
    if blake3_hex != crate::mouselook::BUILD || !ptr_ok(base) {
        return;
    }
    GAME_BASE.store(base, Ordering::SeqCst);
    let Some(cave) = (unsafe { alloc_near(base, 0x1000) }) else {
        tracing::warn!("pause_exit: alloc_near failed");
        return;
    };
    CAVE_END.store(cave + 0x1000, Ordering::Release);
    let mut cursor = cave;
    let mut installed = Vec::with_capacity(8);

    let ok = unsafe {
        hook_inline_n(
            "fwuiText::ApplyText",
            base + FN_FWUI_APPLY_TEXT_RVA,
            &[0x56, 0x57, 0x55, 0x53, 0x48, 0x83, 0xec, 0x28],
            hk_apply_text as *const () as usize,
            &ORIG_APPLY_TEXT,
            &mut cursor,
            &mut installed,
        ) && hook_inline_n(
            "CText::Get",
            base + FN_CTEXT_GET_RVA,
            &[0x56, 0x57, 0x53, 0x48, 0x83, 0xec, 0x40],
            hk_ctext_get as *const () as usize,
            &ORIG_CTEXT_GET,
            &mut cursor,
            &mut installed,
        ) && hook_vtable_slot(
            "fwuiPage::OnAttachToTree",
            base + VT_FWUI_PAGE_RVA,
            SLOT_PAGE_ON_ATTACH,
            base + FN_PAGE_ON_ATTACH_RVA,
            hk_page_on_attach as *const () as usize,
            &ORIG_PAGE_ON_ATTACH,
            &mut installed,
        ) && hook_vtable_slot(
            "fwuiGrid::dtor",
            base + VT_FWUI_GRID_RVA,
            SLOT_GRID_DTOR,
            base + FN_GRID_DTOR_RVA,
            hk_grid_dtor as *const () as usize,
            &ORIG_GRID_DTOR,
            &mut installed,
        ) && hook_inline_n(
            "fwuiObjectBase::GetLayoutPos",
            base + FN_GET_LAYOUT_POS_RVA,
            &[0x56, 0x57, 0x48, 0x83, 0xec, 0x28],
            hk_get_layout_pos as *const () as usize,
            &ORIG_GET_LAYOUT_POS,
            &mut cursor,
            &mut installed,
        ) && hook_inline_n(
            "TriggerFlowAction",
            base + FN_TRIGGER_FLOW_ACTION_RVA,
            &[0x56, 0x57, 0x48, 0x83, 0xec, 0x28],
            hk_trigger_flow_action as *const () as usize,
            &ORIG_TRIGGER_FLOW,
            &mut cursor,
            &mut installed,
        ) && hook_inline_n(
            "CAlertScreenManager::OnAlertAction",
            base + FN_ALERT_ON_ACTION_RVA,
            &[0x41, 0x57, 0x41, 0x56, 0x41, 0x55, 0x41, 0x54],
            hk_alert_on_action as *const () as usize,
            &ORIG_ALERT_ON_ACTION,
            &mut cursor,
            &mut installed,
        ) && hook_vtable_slot(
            "fwuiImage::UpdateDisplayObject",
            base + VT_FWUI_IMAGE_RVA,
            SLOT_IMAGE_UPDATE_DISP,
            base + FN_IMAGE_UPDATE_DISP_RVA,
            hk_image_update_disp as *const () as usize,
            &ORIG_IMAGE_UPDATE_DISP,
            &mut installed,
        )
    };

    if !ok {
        for hook in installed.into_iter().rev() {
            unsafe { hook.rollback() };
        }
        GAME_BASE.store(0, Ordering::SeqCst);
        CAVE_END.store(0, Ordering::Release);
        unsafe { VirtualFree(cave as *mut c_void, 0, MEM_RELEASE) };
        tracing::warn!("pause_exit: hook installation failed, rolled back all patches");
        return;
    }

    let mut old_prot = 0u32;
    let _ = unsafe { VirtualProtect(cave as *mut c_void, 0x1000, PAGE_EXECUTE_READ, &mut old_prot) };
    tracing::info!("pause_exit: native Pause Menu exit entry hooks installed");
}

#[cfg(test)]
mod tests {
    use super::{
        VT_FWUI_TEXT_RVA, children, find_node_dfs, is_readable_range, ptr_ok_aligned,
        strings_for_locale,
    };

    #[test]
    fn locale_selects_expected_language() {
        assert_eq!(strings_for_locale("pt-BR").label, b"Desligar console\0");
        assert_eq!(strings_for_locale("pt_PT").confirm, b"CONFIRMAR\0");
        assert_eq!(strings_for_locale("es-MX").label, b"Apagar consola\0");
        assert_eq!(strings_for_locale("fr-FR").cancel, b"ANNULER\0");
        assert_eq!(strings_for_locale("de-DE").label, b"Konsole ausschalten\0");
        assert_eq!(strings_for_locale("it-IT").label, b"Spegni console\0");
        assert_eq!(strings_for_locale("en-US").label, b"Turn off console\0");
        assert_eq!(strings_for_locale("ja-JP").label, b"Turn off console\0");
    }

    #[test]
    fn ptr_ok_aligned_rejects_ascii_tail_and_unaligned() {
        let x: u64 = 0;
        assert!(!ptr_ok_aligned(0x65726f635f));
        assert!(!ptr_ok_aligned(0));
        assert!(!ptr_ok_aligned(0x10001));
        assert!(ptr_ok_aligned(&x as *const u64 as usize));
    }

    #[test]
    fn is_readable_range_checks_live_and_unmapped_memory() {
        let buf = [0u64; 4];
        assert!(is_readable_range(buf.as_ptr() as usize, std::mem::size_of_val(&buf)));
        assert!(!is_readable_range(0x65726f635f, 0x88));
        assert!(!is_readable_range(0, 8));
        assert!(!is_readable_range(usize::MAX, 8));
    }

    #[test]
    fn find_node_dfs_and_children_ignore_unmapped_and_string_pointers() {
        let mut visited = 0usize;
        assert_eq!(
            unsafe { find_node_dfs(0x65726f635f, VT_FWUI_TEXT_RVA, 0, 8, &mut visited) },
            None
        );

        let fake_str = b"pause_menu_core\0";
        let mut fake_node = [0u8; 0x180];
        fake_node[0x16c..0x170].copy_from_slice(&2u32.to_le_bytes());
        fake_node[0x170..0x178].copy_from_slice(&(fake_str.as_ptr() as usize).to_le_bytes());
        assert!(unsafe { children(fake_node.as_ptr() as usize) }.is_empty());
    }
}
