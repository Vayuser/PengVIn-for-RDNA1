#![allow(unsafe_code, non_snake_case)]

use super::hook::{hook_inline_n, hook_vtable_slot, read32, read64, rva_if_image};
use std::ffi::c_void;
use std::sync::atomic::{AtomicU32, AtomicU64, AtomicUsize, Ordering};

const VT_FWUI_PAGE_RVA: usize = 0x61a1ac0;
const SLOT_PAGE_ON_ATTACH: usize = 26; // +0xd0
const FN_PAGE_ON_ATTACH_RVA: usize = 0x5949b30;
const SLOT_PAGE_ON_DETACH: usize = 51; // +0x198
const FN_PAGE_ON_DETACH_RVA: usize = 0x22bc450;

const VT_FWUI_GRID_RVA: usize = 0x631ad00;
const SLOT_GRID_DTOR: usize = 0; // +0x00
const FN_GRID_DTOR_RVA: usize = 0x22cc910;
const VT_FWUI_LIST_ITEM_RVA: usize = 0x6310470;
const FN_GET_LAYOUT_POS_RVA: usize = 0x0593e40;
const VT_FWUI_TEXT_RVA: usize = 0x61a2c90;
const VT_COMP_BEHAVIOR_RVA: usize = 0x61bed90;

const FN_DEEP_CLONE_RVA: usize = 0x19d49e0;
const GLOBAL_UI_ALLOC_RVA: usize = 0x69735f0;
const FN_POST_CLONE_INIT_RVA: usize = 0x195c2c0;
const FN_SET_VISIBLE_RVA: usize = 0x0b844a0;
const FN_INSERT_CHILD_RVA: usize = 0x1998580;
const FN_TRIGGER_FLOW_ACTION_RVA: usize = 0x230bb90;
// RAGE TLS allocator scope guard + allocator-0 alloc (matching 0x14066b6e0):
const FN_PUSH_TLS_ALLOC_RVA: usize = 0x4fc9930;
const FN_POP_TLS_ALLOC_RVA: usize = 0x4fd9d80;
const FN_MEM_ALLOC_RVA: usize = 0x4d9c140;

const PAUSE_APP_HASH: u32 = 0x770f1a11;
const PAUSE_PAGE_ID: u64 = 0xf513ba6d_770f1a11;
const LANDING_PAGE_ID: u64 = 0x44b19b07_9837fb2e;
const PAUSE_GRID_ID: u64 = 0x10e9604e_770f1a11;
const SETTINGS_ITEM_ID: u64 = 0xb662fc4e_770f1a11;

const ACCEPT_COMP_HASH: u32 = 0xc427433c;
const SETTINGS_EVENT_HASH: u32 = 0x0fd0408d;
const PENGVIN_EVENT_HASH: u32 = 0x50454e47;
const PENGVIN_ID_XOR: u32 = 0x50454e47;
const EXIT_EVENT_HASH: u32 = 0x45584954;
const EXIT_ID_XOR: u32 = 0x45584954;

const GLOBAL_ALERT_MGR_RVA: usize = 0x9e24df8;
const FN_ALERT_PUSH_AUTO_RVA: usize = 0x2359940;
const FN_ALERT_ON_ACTION_RVA: usize = 0x2358620;
const ALERT_ACT_PRIMARY: u32 = 0xbecd815a;   // Confirm (A / Enter)
const ALERT_ACT_SECONDARY: u32 = 0x946f81f8; // Cancel  (B / Esc)

const H_EXIT_TITLE: u32 = 0x5056_0801;
const H_EXIT_BODY: u32 = 0x5056_0802;
const H_EXIT_CONFIRM: u32 = 0x5056_0803;
const H_EXIT_CANCEL: u32 = 0x5056_0804;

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

pub static PENGVIN_LABEL_CSTR: &[u8] = b"PengVIn\0";
pub static EXIT_LABEL_CSTR: &[u8] = b"Exit Game\0";

static GAME_BASE: AtomicUsize = AtomicUsize::new(0);
static ORIG_PAGE_ON_ATTACH: AtomicUsize = AtomicUsize::new(0);
static ORIG_PAGE_ON_DETACH: AtomicUsize = AtomicUsize::new(0);
static LANDING_HOOKED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
static ORIG_GRID_DTOR: AtomicUsize = AtomicUsize::new(0);
static ORIG_TRIGGER_FLOW: AtomicUsize = AtomicUsize::new(0);
static ORIG_ALERT_ON_ACTION: AtomicUsize = AtomicUsize::new(0);
static ORIG_GET_LAYOUT_POS: AtomicUsize = AtomicUsize::new(0);

static PAUSE_PAGE_NODE: AtomicUsize = AtomicUsize::new(0);
static PENGVIN_ITEM_NODE: AtomicUsize = AtomicUsize::new(0);
static PENGVIN_TEXT_NODE: AtomicUsize = AtomicUsize::new(0);
static EXIT_ITEM_NODE: AtomicUsize = AtomicUsize::new(0);
static EXIT_TEXT_NODE: AtomicUsize = AtomicUsize::new(0);
static EXIT_ALERT_HANDLE: AtomicU64 = AtomicU64::new(0);
static SAVED_GRID_NODE: AtomicUsize = AtomicUsize::new(0);
static SAVED_GRID_OLD_PTR: AtomicUsize = AtomicUsize::new(0);
static SAVED_GRID_OLD_CAP: AtomicUsize = AtomicUsize::new(0);
static SAVED_GRID_OLD_CNT: AtomicUsize = AtomicUsize::new(0);
static SELECT_COUNT: AtomicU64 = AtomicU64::new(0);
static PAUSE_OPENS: AtomicU64 = AtomicU64::new(0);
static PENGVIN_OVERRIDES: AtomicU32 = AtomicU32::new(0);
static EXIT_OVERRIDES: AtomicU32 = AtomicU32::new(0);

/// `sys::peek` is two system calls under a lock, so the text of every `ApplyText` is read only while the Pause page is attached.
pub fn pause_is_open() -> bool {
    PAUSE_PAGE_NODE.load(Ordering::Acquire) != 0
}

pub fn pause_opens() -> u64 {
    PAUSE_OPENS.load(Ordering::Relaxed)
}

/// The label for a cloned row's text node, and whether this is that row's first override since the Pause page attached.
pub fn sidebar_label_override(node: usize) -> Option<(&'static [u8], bool)> {
    if node == 0 {
        return None;
    }
    if node == PENGVIN_TEXT_NODE.load(Ordering::Acquire) {
        return Some((
            PENGVIN_LABEL_CSTR,
            PENGVIN_OVERRIDES.fetch_add(1, Ordering::Relaxed) == 0,
        ));
    }
    if node == EXIT_TEXT_NODE.load(Ordering::Acquire) {
        return Some((
            EXIT_LABEL_CSTR,
            EXIT_OVERRIDES.fetch_add(1, Ordering::Relaxed) == 0,
        ));
    }
    None
}

static SETTINGS_TEXT_NODES_SEEN: std::sync::Mutex<Vec<usize>> = std::sync::Mutex::new(Vec::new());

/// Logs, once per node per Pause open, a text node the title gives "Settings": the Settings row's own, or one the clones still carry.
pub fn note_settings_text(node: usize, disp: usize) {
    let Ok(mut seen) = SETTINGS_TEXT_NODES_SEEN.lock() else {
        return;
    };
    if seen.contains(&node) || seen.len() >= 16 {
        return;
    }
    seen.push(node);
    drop(seen);
    super::log(&format!(
        "menu: open #{} fwuiText::ApplyText \"Settings\" on node={node:#x} disp={disp:#x} (not overridden)",
        pause_opens()
    ));
}

fn child_slot(node: usize, i: usize) -> Option<usize> {
    let nch = read32(node + 0x16c).unwrap_or(0) as usize;
    let ch_arr = read64(node + 0x170).unwrap_or(0);
    if i >= nch || nch > 64 || ch_arr < 0x10000 {
        return None;
    }
    read64(ch_arr + i * 8).filter(|&ch| ch >= 0x10000)
}

/// The children of an attached `node` that name it as their parent, with their slots. `+0x168` (cap),
/// `+0x16c` (count) and `+0x170` (array) are a child array only on containers: fwuiText's draw reads
/// `+0x168` as a pointer, so on a text node they read a pointer's high half as a count and walk into
/// other rows. Attaching a child writes its parent to the child's `+0x70` (`+0x669d40`), which no
/// node reached that way carries.
fn children(node: usize) -> Vec<(usize, usize)> {
    let nch = read32(node + 0x16c).unwrap_or(0) as usize;
    (0..nch.min(64))
        .filter_map(|i| child_slot(node, i).map(|ch| (i, ch)))
        .filter(|&(_, ch)| read64(ch + 0x70) == Some(node))
        .collect()
}

/// fwuiText's draw (vtable slot 38, +0x7bed20) reaches `ApplyText` only when
/// `(+0x58 == 1 && +0x60 != 3) || (+0x5c == 1 && +0x64 != 3) || (+0x14d & 2)`, then clears bit 2 of +0x14d.
fn text_draw_gate(node: usize) -> String {
    if node < 0x10000 {
        return String::from("<no text node>");
    }
    let r = |off: usize| read32(node + off).map_or(-1, |v| v as i64);
    let flags = read32(node + 0x14c).map_or(-1, |v| ((v >> 8) & 0xff) as i64);
    let opens = (r(0x58) == 1 && r(0x60) != 3)
        || (r(0x5c) == 1 && r(0x64) != 3)
        || (flags >= 0 && flags & 2 != 0);
    format!(
        "+0x58={} +0x5c={} +0x60={} +0x64={} +0x14d={flags:#x} draw_applies={opens}",
        r(0x58),
        r(0x5c),
        r(0x60),
        r(0x64)
    )
}

fn find_node_dfs(root: usize, want_vt_rva: usize, want_id: u64, max_depth: usize, visited: &mut usize) -> Option<usize> {
    if root < 0x10000 || *visited >= 512 {
        return None;
    }
    *visited += 1;
    let vt = read64(root).and_then(rva_if_image).unwrap_or(0);
    let id = read64(root + 0x80).unwrap_or(0) as u64;
    if vt == want_vt_rva && (want_id == 0 || id == want_id) {
        return Some(root);
    }
    if max_depth == 0 {
        return None;
    }
    children(root)
        .into_iter()
        .find_map(|(_, ch)| find_node_dfs(ch, want_vt_rva, want_id, max_depth - 1, visited))
}

/// Visits `clone` in step with `source`, the attached row it was deep-cloned from. A fresh clone's
/// children do not name it at `+0x70` yet (that is written on attach), so which of its slots are
/// children is taken from the source's, and each clone node must have its source node's vtable.
fn walk_clone(source: usize, clone: usize, depth: usize, visit: &mut impl FnMut(usize, usize)) {
    if depth > 8 {
        return;
    }
    visit(source, clone);
    for (i, src_ch) in children(source) {
        if let Some(ch) = child_slot(clone, i)
            && read64(ch).is_some_and(|vt| Some(vt) == read64(src_ch))
        {
            walk_clone(src_ch, ch, depth + 1, visit);
        }
    }
}

fn customize_clone(node: usize, id_xor: u32, out_images: &mut Vec<(usize, u8)>) {
    let vt = read64(node).and_then(rva_if_image).unwrap_or(0);
    let id = read64(node + 0x80).unwrap_or(0) as u64;
    if (id as u32) == PAUSE_APP_HASH {
        let new_hi = ((id >> 32) as u32) ^ id_xor;
        let new_id = (id & 0xffff_ffff) | ((new_hi as u64) << 32);
        // SAFETY: `node` is a node of the clone, reached through slots its source row's children
        // hold and with its source node's vtable; its id at +0x80 was read just above.
        unsafe {
            std::ptr::write_volatile((node + 0x80) as *mut u64, new_id);
        }
    }
    if vt == super::icon::VT_FWUI_IMAGE_RVA {
        let vis = (read32(node + 0x154).unwrap_or(0) & 0xff) as u8;
        out_images.push((node, vis));
    }
}

fn accept_behavior(item: usize) -> Option<(usize, usize)> {
    let bag = read64(item + 0x78)?;
    if bag < 0x10000 {
        return None;
    }
    let arr = read64(bag).unwrap_or(0);
    let cnt = (read32(bag + 8).unwrap_or(0) & 0xffff) as usize;
    if arr < 0x10000 || cnt == 0 || cnt > 32 {
        return None;
    }
    for i in 0..cnt {
        let Some(comp) = read64(arr + i * 8) else { continue };
        if comp < 0x10000 {
            continue;
        }
        let cvt = read64(comp).and_then(rva_if_image).unwrap_or(0);
        if cvt == VT_COMP_BEHAVIOR_RVA && read32(comp + 0x38) == Some(ACCEPT_COMP_HASH) {
            return Some((i, comp));
        }
    }
    None
}

fn patch_accept_behavior(item: usize, event_hash: u32) -> bool {
    let Some((i, comp)) = accept_behavior(item) else { return false };
    let old = read32(comp + 0x78).unwrap_or(0);
    unsafe { std::ptr::write_volatile((comp + 0x78) as *mut u32, event_hash) };
    super::log(&format!(
        "menu: patched comp[{i}] @{comp:#x} (+0x38={ACCEPT_COMP_HASH:#x}): event hash {old:#x} -> {event_hash:#x}"
    ));
    old != 0
}

pub(super) fn trace_row_accept_behavior(row: usize) {
    let behavior = accept_behavior(row).map(|(_, comp)| comp);
    let event = behavior.and_then(|comp| read32(comp + 0x78));
    tracing::debug!(
        target: "pengvin_menu",
        row = format_args!("{row:#x}"),
        row_vtable = ?read64(row).and_then(rva_if_image),
        component_bag = ?read64(row + 0x78),
        behavior = ?behavior,
        event = ?event,
        "Run benchmark row accept component"
    );
}

fn clone_sidebar_item(
    base: usize,
    ui_alloc: usize,
    ps: usize,
    settings_item: usize,
    id_xor: u32,
    event_hash: u32,
    label: &str,
) -> Option<(usize, usize, usize, usize)> {
    let deep_clone: extern "win64" fn(usize, usize, *mut usize, usize) -> u8 =
        unsafe { std::mem::transmute(base + FN_DEEP_CLONE_RVA) };
    let mut clone: usize = 0;
    let ok_clone = deep_clone(settings_item, ps, &mut clone as *mut usize, ui_alloc);
    if clone == 0 || clone == settings_item {
        super::log(&format!("menu: DeepClone({label}) failed (ok={ok_clone}, clone={clone:#x})"));
        return None;
    }
    let post_clone_init: extern "win64" fn(usize) =
        unsafe { std::mem::transmute(base + FN_POST_CLONE_INIT_RVA) };
    post_clone_init(clone);

    let mut visited = 0usize;
    let settings_text =
        find_node_dfs(settings_item, VT_FWUI_TEXT_RVA, 0, 8, &mut visited).unwrap_or(0);
    let mut text_node: usize = 0;
    let mut texts = 0usize;
    let mut images: Vec<(usize, u8)> = Vec::new();
    walk_clone(settings_item, clone, 0, &mut |source, node| {
        if read64(node).and_then(rva_if_image) == Some(VT_FWUI_TEXT_RVA) {
            texts += 1;
        }
        if settings_text != 0 && source == settings_text {
            text_node = node;
        }
        customize_clone(node, id_xor, &mut images);
    });
    let patched_accept = patch_accept_behavior(clone, event_hash);
    let (icon_unfoc, icon_foc) = match images.as_slice() {
        [(a, va), (b, vb), ..] if *va == 0 && *vb != 0 => (*b, *a),
        [(a, _), (b, _), ..] => (*a, *b),
        [(a, _)] => (*a, 0),
        _ => (0, 0),
    };
    let set_visible: extern "win64" fn(usize, u8) =
        unsafe { std::mem::transmute(base + FN_SET_VISIBLE_RVA) };
    set_visible(clone, 1);

    super::log(&format!(
        "menu: cloned '{label}' node={clone:#x} text={text_node:#x} (of {} fwuiText) icons=({icon_unfoc:#x},{icon_foc:#x}) accept={patched_accept} text gate: {}",
        texts,
        text_draw_gate(text_node)
    ));
    Some((clone, text_node, icon_unfoc, icon_foc))
}

fn inject_pengvin_entry(page: usize) {
    let base = GAME_BASE.load(Ordering::Relaxed);
    if base == 0 {
        return;
    }
    let mut visited = 0usize;
    let Some(grid) = find_node_dfs(page, VT_FWUI_GRID_RVA, PAUSE_GRID_ID, 10, &mut visited) else {
        super::log(&format!(
            "menu: Pause page {page:#x} attached, but sidebar fwuiGrid not found (visited={visited})"
        ));
        return;
    };

    let nch = read32(grid + 0x16c).unwrap_or(0) as usize;
    let ch_arr = read64(grid + 0x170).unwrap_or(0);
    if nch == 0 || nch > 32 || ch_arr < 0x10000 {
        super::log(&format!("menu: Pause grid {grid:#x} unexpected nch={nch} (skipping)"));
        return;
    }

    let mut settings_found: Option<(usize, usize)> = None;
    for i in 0..nch {
        let Some(item) = read64(ch_arr + i * 8) else { continue };
        let vt = read64(item).and_then(rva_if_image).unwrap_or(0);
        let id = read64(item + 0x80).unwrap_or(0) as u64;
        if vt == VT_FWUI_LIST_ITEM_RVA && id == SETTINGS_ITEM_ID {
            settings_found = Some((i, item));
            break;
        }
    }
    let Some((settings_idx, settings_item)) = settings_found else {
        super::log(&format!("menu: Settings item not found in Pause grid (nch={nch})"));
        return;
    };

    let ui_alloc = read64(base + GLOBAL_UI_ALLOC_RVA).unwrap_or(0);
    if ui_alloc == 0 {
        super::log("menu: g_uiAlloc is null (skipping)");
        return;
    }

    let Some(get_ps_addr) = read64(base + VT_FWUI_LIST_ITEM_RVA + 0x10) else { return };
    let get_ps: extern "win64" fn(usize) -> usize = unsafe { std::mem::transmute(get_ps_addr) };
    let ps = get_ps(settings_item);
    if ps == 0 {
        super::log("menu: GetParStructure returned null");
        return;
    }

    // Pre-grow `grid->m_Children` ONCE for both PengVIn + Exit Game without freeing `.ymt`-owned `old_ptr`.
    let old_cap = read32(grid + 0x168).unwrap_or(0) as usize;
    let old_cnt = read32(grid + 0x16c).unwrap_or(0) as usize;
    let old_ptr = read64(grid + 0x170).unwrap_or(0);
    if old_cnt + 2 > old_cap && old_cnt > 0 && old_ptr > 0x10000 {
        let new_cap: u32 = ((old_cnt + 4).max(16)) as u32;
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
            if new_buf > 0x10000 {
                std::ptr::copy_nonoverlapping(old_ptr as *const usize, new_buf as *mut usize, old_cnt);
                std::ptr::write_volatile((grid + 0x170) as *mut usize, new_buf);
                std::ptr::write_volatile((grid + 0x168) as *mut u32, new_cap);
                SAVED_GRID_NODE.store(grid, Ordering::Release);
                SAVED_GRID_OLD_PTR.store(old_ptr, Ordering::Release);
                SAVED_GRID_OLD_CAP.store(old_cap, Ordering::Release);
                SAVED_GRID_OLD_CNT.store(old_cnt, Ordering::Release);
                super::log(&format!(
                    "menu: pre-grew grid->m_Children safely (old={old_ptr:#x} cap={old_cap} -> new={new_buf:#x} cap={new_cap}, skipped unsafe free)"
                ));
            }
        }
    }

    let insert_child: extern "win64" fn(usize, usize, i32) -> u8 =
        unsafe { std::mem::transmute(base + FN_INSERT_CHILD_RVA) };

    let mut settings_visited = 0usize;
    let settings_text =
        find_node_dfs(settings_item, VT_FWUI_TEXT_RVA, 0, 8, &mut settings_visited).unwrap_or(0);
    super::log(&format!(
        "menu: open #{} Settings row text={settings_text:#x} gate: {}",
        pause_opens(),
        text_draw_gate(settings_text)
    ));

    if let Some((clone, text_node, icon_unfoc, icon_foc)) = clone_sidebar_item(
        base, ui_alloc, ps, settings_item, PENGVIN_ID_XOR, PENGVIN_EVENT_HASH, "PengVIn",
    ) {
        super::icon::set_icon_nodes(icon_unfoc, icon_foc);
        PENGVIN_ITEM_NODE.store(clone, Ordering::Release);
        PENGVIN_TEXT_NODE.store(text_node, Ordering::Release);
        let ok_ins = insert_child(grid, clone, (settings_idx + 1) as i32);
        let new_nch = read32(grid + 0x16c).unwrap_or(0);
        super::log(&format!(
            "menu: InsertChild(PengVIn, idx={}) -> ok={ok_ins} new_nch={new_nch} text gate: {}",
            settings_idx + 1,
            text_draw_gate(text_node)
        ));
    }

    if let Some((clone, text_node, icon_unfoc, icon_foc)) = clone_sidebar_item(
        base, ui_alloc, ps, settings_item, EXIT_ID_XOR, EXIT_EVENT_HASH, "Exit Game",
    ) {
        super::icon::set_exit_icon_nodes(icon_unfoc, icon_foc);
        EXIT_ITEM_NODE.store(clone, Ordering::Release);
        EXIT_TEXT_NODE.store(text_node, Ordering::Release);
        let ok_ins = insert_child(grid, clone, -1);
        let new_nch = read32(grid + 0x16c).unwrap_or(0);
        super::log(&format!(
            "menu: InsertChild(Exit Game, idx=-1 [bottom]) -> ok={ok_ins} new_nch={new_nch} text gate: {}",
            text_draw_gate(text_node)
        ));
    }
}

/// Per-page-id attach counts, so each page's boot order can be read from the event stream.
#[derive(Default)]
struct PageAttaches(std::collections::HashMap<u64, u64>);

impl PageAttaches {
    fn count(&mut self, id: u64) -> u64 {
        let n = self.0.entry(id).or_insert(0);
        *n += 1;
        *n
    }
}

fn report_page_attach(page: usize, id: u64) {
    static ATTACHES: std::sync::Mutex<Option<PageAttaches>> = std::sync::Mutex::new(None);
    let mut attaches = ATTACHES
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let n = attaches.get_or_insert_with(PageAttaches::default).count(id);
    tracing::info!(
        target: "pengvin_menu",
        id = format_args!("{id:#018x}"),
        page = format_args!("{page:#x}"),
        n,
        "page attached to the tree"
    );
}

unsafe extern "win64" fn hk_page_on_attach(page: usize) {
    let orig_addr = ORIG_PAGE_ON_ATTACH.load(Ordering::Acquire);
    let orig: extern "win64" fn(usize) = unsafe { std::mem::transmute(orig_addr) };
    orig(page);

    let id = read64(page + 0x80).unwrap_or(0) as u64;
    report_page_attach(page, id);
    if id == LANDING_PAGE_ID && LANDING_HOOKED.load(Ordering::Acquire) {
        pengvin_hle::benchmark_landing_attached(page);
    }
    if id == PAUSE_PAGE_ID {
        PAUSE_OPENS.fetch_add(1, Ordering::Relaxed);
        PENGVIN_OVERRIDES.store(0, Ordering::Relaxed);
        EXIT_OVERRIDES.store(0, Ordering::Relaxed);
        if let Ok(mut seen) = SETTINGS_TEXT_NODES_SEEN.lock() {
            seen.clear();
        }
        PAUSE_PAGE_NODE.store(page, Ordering::Release);
        let _ = super::gpu_caps::get();
        super::config::reconcile_with_gpu_caps();
        super::theme::on_pause_attached();
        super::log(&format!("menu: Pause fwuiPage OnAttachToTree page={page:#x} id={id:#x}"));
        inject_pengvin_entry(page);
    }
}

unsafe extern "win64" fn hk_page_on_detach(page: usize) {
    if read64(page + 0x80) == Some(LANDING_PAGE_ID as usize) {
        pengvin_hle::benchmark_landing_detached(page);
        tracing::info!(target: "pengvin_menu", page = format_args!("{page:#x}"), "landing page detached from the tree");
    }
    let orig: extern "win64" fn(usize) =
        unsafe { std::mem::transmute(ORIG_PAGE_ON_DETACH.load(Ordering::Acquire)) };
    orig(page);
}

unsafe extern "win64" fn hk_grid_dtor(grid: usize, flags: u32) -> usize {
    if grid != 0 && grid == SAVED_GRID_NODE.load(Ordering::Acquire) {
        let saved_grid = SAVED_GRID_NODE.swap(0, Ordering::AcqRel);
        let old_ptr = SAVED_GRID_OLD_PTR.swap(0, Ordering::AcqRel);
        let old_cap = SAVED_GRID_OLD_CAP.swap(0, Ordering::AcqRel);
        let old_cnt = SAVED_GRID_OLD_CNT.swap(0, Ordering::AcqRel);
        if saved_grid == grid && old_ptr > 0x10000 && old_cnt > 0 {
            unsafe {
                std::ptr::write_volatile((grid + 0x170) as *mut usize, old_ptr);
                std::ptr::write_volatile((grid + 0x16c) as *mut u32, old_cnt as u32);
                std::ptr::write_volatile((grid + 0x168) as *mut u32, old_cap as u32);
            }
            super::log(&format!(
                "menu: fwuiGrid::dtor -> restored stock grid->m_Children (grid={grid:#x} ptr={old_ptr:#x} cnt={old_cnt}/{old_cap}) before teardown"
            ));
        }
        super::log(&format!(
            "menu: open #{} closed: ApplyText overrides PengVIn={} Exit Game={}",
            pause_opens(),
            PENGVIN_OVERRIDES.load(Ordering::Relaxed),
            EXIT_OVERRIDES.load(Ordering::Relaxed)
        ));
        PAUSE_PAGE_NODE.store(0, Ordering::Release);
        LOGGED_EXIT_LAYOUT.store(false, Ordering::Relaxed);
        PENGVIN_ITEM_NODE.store(0, Ordering::Release);
        PENGVIN_TEXT_NODE.store(0, Ordering::Release);
        EXIT_ITEM_NODE.store(0, Ordering::Release);
        EXIT_TEXT_NODE.store(0, Ordering::Release);
        super::icon::set_icon_nodes(0, 0);
        super::icon::set_exit_icon_nodes(0, 0);
    }
    let orig_addr = ORIG_GRID_DTOR.load(Ordering::Acquire);
    let orig: extern "win64" fn(usize, u32) -> usize = unsafe { std::mem::transmute(orig_addr) };
    orig(grid, flags)
}

static LOGGED_EXIT_LAYOUT: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

unsafe extern "win64" fn hk_get_layout_pos(node: usize, out_pos: *mut [f32; 2]) {
    let orig: extern "win64" fn(usize, *mut [f32; 2]) =
        unsafe { std::mem::transmute(ORIG_GET_LAYOUT_POS.load(Ordering::Acquire)) };
    orig(node, out_pos);
    if node != 0 && !out_pos.is_null() && node == EXIT_ITEM_NODE.load(Ordering::Acquire) {
        let page = PAUSE_PAGE_NODE.load(Ordering::Acquire);
        let item_h = f32::from_bits(read32(node + 0x11c).unwrap_or(0));
        let cur_y = unsafe { (*out_pos)[1] };
        let mut parent_abs_y = 0.0f32;
        let mut cur = read64(node + 0x70).unwrap_or(0);
        for _ in 0..8 {
            if cur < 0x10000 || cur == page {
                break;
            }
            let mut ppos = [0.0f32; 2];
            orig(cur, &mut ppos);
            parent_abs_y += ppos[1];
            cur = read64(cur + 0x70).unwrap_or(0);
        }
        // `GetLayoutPos` is Y-up in `fwuiGrid` (`y=0` is the bottom, `cur_y` decreases); `-0.45 * item_h` puts "Exit Game"
        // at the bottom and `.min(cur_y)` keeps it below the other items.
        let eff_item_h = if item_h > 10.0 { item_h } else { 128.0 };
        let target_y = (-eff_item_h * 0.45).min(cur_y);
        if !LOGGED_EXIT_LAYOUT.swap(true, Ordering::Relaxed) {
            super::log(&format!(
                "menu: exit_layout parent_abs_y={parent_abs_y:.1} item_h={eff_item_h:.1} cur_y={cur_y:.1} -> target_y={target_y:.1}"
            ));
        }
        unsafe {
            (*out_pos)[1] = target_y;
        }
    }
}

fn push_exit_confirm_modal() {
    let base = GAME_BASE.load(Ordering::Relaxed);
    if base == 0 || EXIT_ALERT_HANDLE.load(Ordering::Acquire) != 0 {
        return;
    }
    let mgr = read64(base + GLOBAL_ALERT_MGR_RVA).unwrap_or(0);
    if mgr < 0x10000 {
        super::log("menu: CAlertScreenManager is null -> falling back to direct clean exit");
        let _ = super::config::save_if_dirty();
        pengvin_win32::psm::end_title("Exit Game from Pause menu");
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
    // Verified stock Pause/Settings dark alert backdrop style_hash (`0x9e2894f1` at +0x44cef5c)
    const ALERT_STYLE_DARK: u32 = 0x9e28_94f1;
    let handle = push_auto(mgr, H_EXIT_TITLE, H_EXIT_BODY, &buttons, ALERT_STYLE_DARK);
    EXIT_ALERT_HANDLE.store(handle, Ordering::Release);
    super::log(&format!(
        "[PengVIn] Exit Game confirmation modal pushed (mgr={mgr:#x}, handle={handle:#x})"
    ));
}

unsafe extern "win64" fn hk_alert_on_action(mgr: usize, event_obj: usize) {
    let orig: extern "win64" fn(usize, usize) =
        unsafe { std::mem::transmute(ORIG_ALERT_ON_ACTION.load(Ordering::Acquire)) };
    let expected = EXIT_ALERT_HANDLE.load(Ordering::Acquire);
    let mut confirmed = false;
    if expected != 0 && event_obj > 0x10000 {
        let handle = read64(event_obj + 0x08).unwrap_or(0) as u64;
        let action = read32(event_obj + 0x10).unwrap_or(0);
        if handle == expected {
            EXIT_ALERT_HANDLE.store(0, Ordering::Release);
            if action == ALERT_ACT_PRIMARY {
                super::log("[PengVIn] Exit Game modal CONFIRMED -> saving config and suspending title");
                confirmed = true;
            } else if action == ALERT_ACT_SECONDARY {
                super::log("[PengVIn] Exit Game modal CANCELLED -> returning to Pause menu");
            } else {
                super::log(&format!("[PengVIn] Exit Game modal action={action:#x} -> dismissed"));
            }
        }
    }
    orig(mgr, event_obj);
    if confirmed {
        let _ = super::config::save_if_dirty();
        pengvin_win32::psm::end_title("Exit Game confirmed from Pause menu");
    }
}

unsafe extern "win64" fn hk_trigger_flow_action(hash_ptr: *const u32, flow_ctx: *const c_void, flags: u32) -> u32 {
    let orig: extern "win64" fn(*const u32, *const c_void, u32) -> u32 =
        unsafe { std::mem::transmute(ORIG_TRIGGER_FLOW.load(Ordering::Acquire)) };
    let hash = if hash_ptr.is_null() { None } else { Some(unsafe { *hash_ptr }) };
    let (result, handled) = match (hash, (flags & 0x48) != 0) {
        (Some(h), true) if h == PENGVIN_EVENT_HASH => {
            let n = SELECT_COUNT.fetch_add(1, Ordering::Relaxed) + 1;
            super::log(&format!(
                "[PengVIn] Pause sidebar entry 'PengVIn' SELECTED! (count={n}, flags={flags:#x}, ctx={flow_ctx:p}) -> opening PengVIn page"
            ));
            super::page::enter_pengvin_page();
            let settings_hash = SETTINGS_EVENT_HASH;
            (orig(&settings_hash, flow_ctx, flags), true)
        }
        (Some(h), true) if h == EXIT_EVENT_HASH => {
            super::log(&format!(
                "[PengVIn] Pause sidebar entry 'Exit Game' SELECTED! (flags={flags:#x}) -> opening confirmation modal"
            ));
            push_exit_confirm_modal();
            (1, true)
        }
        (Some(h), true) if super::page::queue_native_action(h) => (1, true),
        _ => (orig(hash_ptr, flow_ctx, flags), false),
    };
    tracing::debug!(
        target: "pengvin_menu",
        hash = ?hash,
        ctx = format_args!("{flow_ctx:p}"),
        handled,
        "TriggerFlowAction"
    );
    result
}

pub fn install(base: usize, cave_cursor: &mut usize) {
    GAME_BASE.store(base, Ordering::SeqCst);

    let detached = hook_vtable_slot(
        "fwuiPage::OnDetachFromTree",
        base + VT_FWUI_PAGE_RVA,
        SLOT_PAGE_ON_DETACH,
        base + FN_PAGE_ON_DETACH_RVA,
        hk_page_on_detach as *const () as usize,
        &ORIG_PAGE_ON_DETACH,
    );
    LANDING_HOOKED.store(detached, Ordering::Release);
    hook_vtable_slot(
        "fwuiPage::OnAttachToTree",
        base + VT_FWUI_PAGE_RVA,
        SLOT_PAGE_ON_ATTACH,
        base + FN_PAGE_ON_ATTACH_RVA,
        hk_page_on_attach as *const () as usize,
        &ORIG_PAGE_ON_ATTACH,
    );

    hook_vtable_slot(
        "fwuiGrid::dtor",
        base + VT_FWUI_GRID_RVA,
        SLOT_GRID_DTOR,
        base + FN_GRID_DTOR_RVA,
        hk_grid_dtor as *const () as usize,
        &ORIG_GRID_DTOR,
    );

    hook_inline_n(
        "fwuiObjectBase::GetLayoutPos",
        base + FN_GET_LAYOUT_POS_RVA,
        &[0x56, 0x57, 0x48, 0x83, 0xec, 0x28],
        hk_get_layout_pos as *const () as usize,
        &ORIG_GET_LAYOUT_POS,
        cave_cursor,
    );

    hook_inline_n(
        "TriggerFlowAction",
        base + FN_TRIGGER_FLOW_ACTION_RVA,
        &[0x56, 0x57, 0x48, 0x83, 0xec, 0x28],
        hk_trigger_flow_action as *const () as usize,
        &ORIG_TRIGGER_FLOW,
        cave_cursor,
    );

    hook_inline_n(
        "CAlertScreenManager::OnAlertAction",
        base + FN_ALERT_ON_ACTION_RVA,
        &[0x41, 0x57, 0x41, 0x56, 0x41, 0x55, 0x41, 0x54],
        hk_alert_on_action as *const () as usize,
        &ORIG_ALERT_ON_ACTION,
        cave_cursor,
    );

    super::display::install();
    super::icon::install(base);
    super::theme::install(base, cave_cursor);
    super::ultrawide::install(base, cave_cursor);
    super::engine::install(base);
    super::page::install(base, cave_cursor);
}

#[cfg(test)]
mod tests {
    use super::PageAttaches;

    #[test]
    fn page_attach_counts_stay_per_page_id() {
        let mut attaches = PageAttaches::default();
        assert_eq!(attaches.count(0x11), 1);
        assert_eq!(attaches.count(0x22), 1);
        assert_eq!(attaches.count(0x11), 2);
        assert_eq!(attaches.count(0x22), 2);
        assert_eq!(attaches.count(0x11), 3);
        assert_eq!(attaches.count(0x33), 1);
    }
}
