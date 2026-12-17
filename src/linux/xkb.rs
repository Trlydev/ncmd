//! The desktop's keyboard layout, so the virtual keyboard types the right characters on non-US
//! layouts (German, French, …). libxkbcommon (on every Linux desktop) is opened at run time, so
//! ncmd doesn't need it to start; without it, or on a US layout, the built-in US table is used.

use std::collections::HashMap;
use std::ffi::{CString, c_char, c_int, c_void};
use std::sync::OnceLock;

use super::sys;

/// A character's key: evdev code, and whether Shift / AltGr are needed.
#[derive(Clone, Copy, Debug)]
pub struct Key {
    pub code: u16,
    pub shift: bool,
    pub altgr: bool,
}

#[repr(C)]
struct RuleNames {
    rules: *const c_char,
    model: *const c_char,
    layout: *const c_char,
    variant: *const c_char,
    options: *const c_char,
}

/// The active layout and variant ("de", "nodeadkeys"), if it can be found.
fn active_layout() -> Option<(String, String)> {
    let first = |s: &str| s.split(',').next().unwrap_or("").trim().to_string();
    // Hyprland
    if super::wm::detect() == super::wm::Wm::Hyprland {
        let get = |o: &str| sys::json("hyprctl", &["getoption", o, "-j"]).ok().and_then(|v| v["str"].as_str().map(first));
        if let Some(l) = get("input:kb_layout").filter(|l| !l.is_empty()) {
            return Some((l, get("input:kb_variant").unwrap_or_default()));
        }
    }
    // X11
    if std::env::var_os("DISPLAY").is_some()
        && let Ok(o) = sys::run("setxkbmap", &["-query"])
    {
        let f = |k: &str| o.lines().find_map(|l| l.strip_prefix(k)).map(|v| first(v.trim()));
        if let Some(l) = f("layout:") {
            return Some((l, f("variant:").unwrap_or_default()));
        }
    }
    // the layout the compositor was started with, then the system default
    if let Ok(l) = std::env::var("XKB_DEFAULT_LAYOUT") {
        return Some((first(&l), std::env::var("XKB_DEFAULT_VARIANT").map(|v| first(&v)).unwrap_or_default()));
    }
    let o = sys::run("localectl", &["status"]).ok()?;
    let f = |k: &str| o.lines().find_map(|l| l.trim().strip_prefix(k)).map(|v| first(v.trim()));
    Some((f("X11 Layout:")?, f("X11 Variant:").unwrap_or_default()))
}

/// char -> key for the active layout; None = US layout or unknown (use the built-in table).
pub fn map() -> Option<&'static HashMap<char, Key>> {
    static MAP: OnceLock<Option<HashMap<char, Key>>> = OnceLock::new();
    MAP.get_or_init(|| {
        let (layout, variant) = active_layout()?;
        debug!("xkb: layout '{layout}' variant '{variant}'");
        if layout == "us" && variant.is_empty() {
            return None;
        }
        let m = build(&layout, &variant);
        if m.is_none() {
            warn!("xkb: couldn't load layout '{layout}' (libxkbcommon missing?); typing with US key positions");
        }
        m
    })
    .as_ref()
}

fn build(layout: &str, variant: &str) -> Option<HashMap<char, Key>> {
    unsafe {
        let lib = ["libxkbcommon.so.0", "libxkbcommon.so"].iter().find_map(|n| {
            let c = CString::new(*n).ok()?;
            let h = libc::dlopen(c.as_ptr(), libc::RTLD_NOW);
            (!h.is_null()).then_some(h)
        })?;
        let sym = |n: &str| -> Option<*mut c_void> {
            let c = CString::new(n).ok()?;
            let p = libc::dlsym(lib, c.as_ptr());
            (!p.is_null()).then_some(p)
        };
        type CtxNew = unsafe extern "C" fn(c_int) -> *mut c_void;
        type KeymapNew = unsafe extern "C" fn(*mut c_void, *const RuleNames, c_int) -> *mut c_void;
        type SymsByLevel = unsafe extern "C" fn(*mut c_void, u32, u32, u32, *mut *const u32) -> c_int;
        type ToUtf32 = unsafe extern "C" fn(u32) -> u32;
        type Unref = unsafe extern "C" fn(*mut c_void);
        let ctx_new: CtxNew = std::mem::transmute(sym("xkb_context_new")?);
        let keymap_new: KeymapNew = std::mem::transmute(sym("xkb_keymap_new_from_names")?);
        let syms_by_level: SymsByLevel = std::mem::transmute(sym("xkb_keymap_key_get_syms_by_level")?);
        let to_utf32: ToUtf32 = std::mem::transmute(sym("xkb_keysym_to_utf32")?);
        let keymap_unref: Unref = std::mem::transmute(sym("xkb_keymap_unref")?);
        let ctx_unref: Unref = std::mem::transmute(sym("xkb_context_unref")?);

        let ctx = ctx_new(0);
        if ctx.is_null() {
            return None;
        }
        let (l, v) = (CString::new(layout).ok()?, CString::new(variant).ok()?);
        let names = RuleNames { rules: std::ptr::null(), model: std::ptr::null(), layout: l.as_ptr(), variant: v.as_ptr(), options: std::ptr::null() };
        let km = keymap_new(ctx, &names, 0);
        if km.is_null() {
            ctx_unref(ctx);
            return None;
        }
        let mut m: HashMap<char, Key> = HashMap::new();
        // levels: 0 plain, 1 Shift, 2 AltGr, 3 Shift+AltGr; keep the simplest way to type each char
        for level in 0..4u32 {
            for xkb_code in 8..256u32 {
                let mut syms: *const u32 = std::ptr::null();
                let n = syms_by_level(km, xkb_code, 0, level, &mut syms);
                if n < 1 || syms.is_null() {
                    continue;
                }
                let cp = to_utf32(*syms);
                if let Some(c) = char::from_u32(cp).filter(|c| *c != '\0') {
                    m.entry(c).or_insert(Key { code: (xkb_code - 8) as u16, shift: level % 2 == 1, altgr: level >= 2 });
                }
            }
        }
        keymap_unref(km);
        ctx_unref(ctx);
        (!m.is_empty()).then_some(m)
    }
}
