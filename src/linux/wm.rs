//! Window, cursor and monitor control on Linux. Wayland deliberately keeps apps from controlling
//! each other's windows, so this talks to the compositor: Hyprland (Lua and classic dispatchers),
//! niri, sway — and X11 window managers through EWMH (wmctrl / xdotool). Whatever a desktop
//! can't do is reported plainly instead of failing obscurely.

use anyhow::{Context, Result, bail};
use serde::Serialize;
use serde_json::Value;

use super::sys;

#[derive(Copy, Clone, PartialEq, Eq, Debug)]
pub enum Wm {
    Hyprland,
    Niri,
    Sway,
    X11,
    Other,
}

/// Which desktop we're on — by a control socket that actually answers (a leftover variable
/// from an earlier session mustn't send us to the wrong compositor).
pub fn detect() -> Wm {
    static WM: std::sync::OnceLock<Wm> = std::sync::OnceLock::new();
    *WM.get_or_init(|| {
        let var = |k: &str| std::env::var(k).ok().filter(|v| !v.is_empty());
        let live = |p: &std::path::Path| std::os::unix::net::UnixStream::connect(p).is_ok();
        let runtime = var("XDG_RUNTIME_DIR").unwrap_or_default();
        if let Some(sig) = var("HYPRLAND_INSTANCE_SIGNATURE")
            && live(&std::path::Path::new(&runtime).join("hypr").join(&sig).join(".socket.sock"))
        {
            return Wm::Hyprland;
        }
        if var("NIRI_SOCKET").is_some_and(|p| live(std::path::Path::new(&p))) {
            return Wm::Niri;
        }
        if var("SWAYSOCK").is_some_and(|p| live(std::path::Path::new(&p))) {
            return Wm::Sway;
        }
        if var("DISPLAY").is_some() && var("WAYLAND_DISPLAY").is_none() {
            return Wm::X11;
        }
        Wm::Other
    })
}

pub fn name(w: Wm) -> &'static str {
    match w {
        Wm::Hyprland => "Hyprland",
        Wm::Niri => "niri",
        Wm::Sway => "sway",
        Wm::X11 => "X11",
        Wm::Other => std::env::var("XDG_CURRENT_DESKTOP").ok().map(|s| Box::leak(s.into_boxed_str()) as &str).unwrap_or("this desktop"),
    }
}

fn not_here(what: &str) -> anyhow::Error {
    let w = detect();
    if w == Wm::Other {
        anyhow::anyhow!(
            "{what}: {} doesn't let other programs control windows (ncmd supports Hyprland, niri, sway and X11 desktops)",
            name(w)
        )
    } else {
        anyhow::anyhow!("{what} isn't possible on {}", name(w))
    }
}

/// Same fields as Windows' `win info`.
#[derive(Serialize, Clone, Debug)]
pub struct Win {
    pub hwnd: String,
    pub pid: u32,
    pub process: String,
    pub class: String,
    pub title: String,
    pub x: i32,
    pub y: i32,
    pub width: i32,
    pub height: i32,
    pub visible: bool,
    pub minimized: bool,
    pub maximized: bool,
    pub topmost: bool,
    #[serde(skip)]
    pub focused: bool,
    #[serde(skip)]
    pub floating: bool,
}

fn process_name(pid: u32) -> String {
    std::fs::read_link(format!("/proc/{pid}/exe"))
        .ok()
        .and_then(|p| p.file_name().map(|n| n.to_string_lossy().trim_end_matches(" (deleted)").to_string()))
        .unwrap_or_default()
}

fn i(v: &Value) -> i32 {
    v.as_f64().map(|f| f.round() as i32).unwrap_or(0)
}

// ------------------------------------------------------------------ Hyprland

/// Hyprland 0.57+ with a Lua config takes Lua dispatchers (`hl.dsp.…`); older / hyprlang configs
/// take the classic ones. Ask once.
fn hypr_lua() -> bool {
    static LUA: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *LUA.get_or_init(|| sys::run("hyprctl", &["dispatch", "hl.dsp.no_op()"]).is_ok_and(|o| o.trim() == "ok"))
}

/// Run a dispatcher: (Lua form, classic form).
fn hypr(lua: &str, classic: &str) -> Result<()> {
    let out = if hypr_lua() {
        sys::run("hyprctl", &["dispatch", lua])?
    } else {
        let (d, a) = classic.split_once(' ').unwrap_or((classic, ""));
        sys::run("hyprctl", &["dispatch", d, a])?
    };
    let o = out.trim();
    if o != "ok" && !o.is_empty() {
        bail!("Hyprland: {o}");
    }
    Ok(())
}

const MIN_WS: &str = "special:ncmd-min";

fn hypr_windows() -> Result<Vec<Win>> {
    let v = sys::json("hyprctl", &["-j", "clients"])?;
    let active = sys::json("hyprctl", &["-j", "activewindow"]).ok().and_then(|a| a["address"].as_str().map(str::to_string));
    Ok(v.as_array()
        .cloned()
        .unwrap_or_default()
        .iter()
        .filter(|c| c["mapped"].as_bool() != Some(false))
        .map(|c| {
            let pid = c["pid"].as_i64().unwrap_or(0).max(0) as u32;
            let ws = c["workspace"]["name"].as_str().unwrap_or("");
            Win {
                hwnd: c["address"].as_str().unwrap_or_default().to_string(),
                pid,
                process: process_name(pid),
                class: c["class"].as_str().unwrap_or_default().to_string(),
                title: c["title"].as_str().unwrap_or_default().to_string(),
                x: i(&c["at"][0]),
                y: i(&c["at"][1]),
                width: i(&c["size"][0]),
                height: i(&c["size"][1]),
                minimized: ws == MIN_WS,
                visible: ws != MIN_WS && c["hidden"].as_bool() != Some(true),
                maximized: c["fullscreen"].as_i64() == Some(1),
                topmost: c["pinned"].as_bool() == Some(true),
                focused: active.as_deref() == c["address"].as_str(),
                floating: c["floating"].as_bool() == Some(true),
            }
        })
        .collect())
}

fn hw(w: &Win) -> String {
    format!("window=\"address:{}\"", w.hwnd)
}

// ------------------------------------------------------------------ niri

fn niri(args: &[&str]) -> Result<()> {
    let mut a = vec!["msg", "action"];
    a.extend_from_slice(args);
    sys::run("niri", &a).map(|_| ())
}

fn niri_windows() -> Result<Vec<Win>> {
    let v = sys::json("niri", &["msg", "--json", "windows"])?;
    Ok(v.as_array()
        .cloned()
        .unwrap_or_default()
        .iter()
        .map(|w| {
            let pid = w["pid"].as_i64().unwrap_or(0).max(0) as u32;
            let l = &w["layout"];
            Win {
                hwnd: w["id"].as_u64().unwrap_or(0).to_string(),
                pid,
                process: process_name(pid),
                class: w["app_id"].as_str().unwrap_or_default().to_string(),
                title: w["title"].as_str().unwrap_or_default().to_string(),
                // niri only knows positions of floating windows (tiled ones scroll)
                x: i(&l["tile_pos_in_workspace_view"][0]),
                y: i(&l["tile_pos_in_workspace_view"][1]),
                width: i(&l["window_size"][0]),
                height: i(&l["window_size"][1]),
                visible: true,
                minimized: false,
                maximized: false,
                topmost: false,
                focused: w["is_focused"].as_bool() == Some(true),
                floating: w["is_floating"].as_bool() == Some(true),
            }
        })
        .collect())
}

// ------------------------------------------------------------------ sway

fn sway(cmd: &str) -> Result<()> {
    let v = sys::json("swaymsg", &[cmd])?;
    if let Some(e) = v.as_array().and_then(|a| a.iter().find(|r| r["success"] == false)) {
        bail!("sway: {}", e["error"].as_str().unwrap_or("command failed"));
    }
    Ok(())
}

fn sway_windows() -> Result<Vec<Win>> {
    let tree = sys::json("swaymsg", &["-t", "get_tree"])?;
    let mut out = Vec::new();
    fn walk(n: &Value, scratch: bool, floating: bool, out: &mut Vec<Win>) {
        let scratch = scratch || n["name"] == "__i3_scratch";
        if n["pid"].as_i64().is_some_and(|p| p > 0) {
            let pid = n["pid"].as_i64().unwrap_or(0) as u32;
            // the visible frame includes the title bar (deco_rect), like on Windows
            let r = &n["rect"];
            let deco = n["deco_rect"]["height"].as_i64().unwrap_or(0) as i32;
            out.push(Win {
                hwnd: n["id"].as_i64().unwrap_or(0).to_string(),
                pid,
                process: process_name(pid),
                class: n["app_id"].as_str().or(n["window_properties"]["class"].as_str()).unwrap_or_default().to_string(),
                title: n["name"].as_str().unwrap_or_default().to_string(),
                x: i(&r["x"]),
                y: i(&r["y"]) - deco,
                width: i(&r["width"]),
                height: i(&r["height"]) + deco,
                visible: n["visible"].as_bool() == Some(true),
                minimized: scratch,
                maximized: n["fullscreen_mode"].as_i64().is_some_and(|m| m > 0),
                topmost: n["sticky"].as_bool() == Some(true),
                focused: n["focused"].as_bool() == Some(true),
                floating,
            });
        }
        for c in n["nodes"].as_array().into_iter().flatten() {
            walk(c, scratch, false, out);
        }
        for c in n["floating_nodes"].as_array().into_iter().flatten() {
            walk(c, scratch, true, out);
        }
    }
    walk(&tree, false, false, &mut out);
    Ok(out)
}

fn sw(w: &Win, cmd: &str) -> Result<()> {
    sway(&format!("[con_id={}] {cmd}", w.hwnd))
}

// ------------------------------------------------------------------ X11 (EWMH)

fn x11_windows() -> Result<Vec<Win>> {
    let out = sys::run("wmctrl", &["-lpGx"]).map_err(|e| anyhow::anyhow!("{e:#} (X11 window control uses wmctrl; install it)"))?;
    let active = sys::run("xdotool", &["getactivewindow"]).ok().and_then(|s| s.trim().parse::<u64>().ok());
    Ok(out
        .lines()
        .filter_map(|l| {
            // 0x03a00003  0 1234   10 20 800 600  foot.Foot  host title…
            let f: Vec<&str> = l.split_whitespace().collect();
            if f.len() < 8 {
                return None;
            }
            let id = u64::from_str_radix(f[0].trim_start_matches("0x"), 16).ok()?;
            let pid: u32 = f[2].parse().unwrap_or(0);
            let class = f[7].split('.').next_back().unwrap_or("").to_string();
            let title = f.get(9..).map(|t| t.join(" ")).unwrap_or_default();
            // wmctrl gives the inner window; add the window manager's frame (border + title bar)
            // so x/y/width/height are the visible frame, like on Windows
            let (l, r, t, b) = frame_extents(id);
            Some(Win {
                hwnd: format!("0x{id:x}"),
                pid,
                process: process_name(pid),
                class,
                title,
                x: f[3].parse::<i32>().unwrap_or(0) - l,
                y: f[4].parse::<i32>().unwrap_or(0) - t,
                width: f[5].parse::<i32>().unwrap_or(0) + l + r,
                height: f[6].parse::<i32>().unwrap_or(0) + t + b,
                visible: f[1] != "-1",
                minimized: false,
                maximized: false,
                topmost: false,
                focused: active == Some(id),
                floating: true,
            })
        })
        .collect())
}

/// (left, right, top, bottom) frame sizes from _NET_FRAME_EXTENTS (0s if unknown).
fn frame_extents(id: u64) -> (i32, i32, i32, i32) {
    sys::run("xprop", &["-id", &format!("0x{id:x}"), "_NET_FRAME_EXTENTS"])
        .ok()
        .and_then(|s| {
            let v: Vec<i32> = s.split('=').nth(1)?.split(',').filter_map(|x| x.trim().parse().ok()).collect();
            (v.len() == 4).then(|| (v[0], v[1], v[2], v[3]))
        })
        .unwrap_or((0, 0, 0, 0))
}

fn wmctrl(args: &[&str]) -> Result<()> {
    sys::run("wmctrl", args).map(|_| ())
}

// ------------------------------------------------------------------ the shared interface

pub fn windows() -> Result<Vec<Win>> {
    match detect() {
        Wm::Hyprland => hypr_windows(),
        Wm::Niri => niri_windows(),
        Wm::Sway => sway_windows(),
        Wm::X11 => x11_windows(),
        Wm::Other => Err(not_here("listing windows")),
    }
}

pub fn focus(w: &Win) -> Result<()> {
    match detect() {
        Wm::Hyprland => hypr(&format!("hl.dsp.focus({{{}}})", hw(w)), &format!("focuswindow address:{}", w.hwnd)),
        Wm::Niri => niri(&["focus-window", "--id", &w.hwnd]),
        Wm::Sway => {
            if w.minimized {
                sw(w, "scratchpad show")?;
            }
            sw(w, "focus")
        }
        Wm::X11 => wmctrl(&["-ia", &w.hwnd]),
        Wm::Other => Err(not_here("activating a window")),
    }
}

pub fn close(w: &Win) -> Result<()> {
    match detect() {
        Wm::Hyprland => hypr(&format!("hl.dsp.window.close({{{}}})", hw(w)), &format!("closewindow address:{}", w.hwnd)),
        Wm::Niri => niri(&["close-window", "--id", &w.hwnd]),
        Wm::Sway => sw(w, "kill"),
        Wm::X11 => wmctrl(&["-ic", &w.hwnd]),
        Wm::Other => Err(not_here("closing a window")),
    }
}

pub fn minimize(w: &Win) -> Result<()> {
    match detect() {
        Wm::Hyprland => hypr(
            &format!("hl.dsp.window.move({{{}, workspace=\"{MIN_WS}\", silent=true}})", hw(w)),
            &format!("movetoworkspacesilent {MIN_WS},address:{}", w.hwnd),
        ),
        Wm::Sway => sw(w, "move scratchpad"),
        Wm::X11 => sys::run("xdotool", &["windowminimize", &w.hwnd]).map(|_| ()),
        Wm::Niri => Err(anyhow::anyhow!("niri has no minimize (windows stay in the scrolling layout)")),
        Wm::Other => Err(not_here("minimizing")),
    }
}

/// Maximize (Hyprland: maximized mode; sway: fullscreen — it has no maximize; niri: maximize column).
pub fn maximize(w: &Win) -> Result<()> {
    if w.maximized {
        return Ok(());
    }
    match detect() {
        Wm::Hyprland => {
            if w.minimized {
                restore(w)?;
            }
            hypr(&format!("hl.dsp.window.fullscreen({{{}, mode=\"maximized\"}})", hw(w)), "fullscreen 1")
        }
        Wm::Sway => sw(w, "fullscreen enable"),
        Wm::Niri => {
            focus(w)?;
            niri(&["maximize-column"])
        }
        Wm::X11 => wmctrl(&["-ir", &w.hwnd, "-b", "add,maximized_vert,maximized_horz"]),
        Wm::Other => Err(not_here("maximizing")),
    }
}

pub fn restore(w: &Win) -> Result<()> {
    match detect() {
        Wm::Hyprland => {
            if w.minimized {
                let ws = sys::json("hyprctl", &["-j", "activeworkspace"])?["id"].as_i64().unwrap_or(1);
                hypr(&format!("hl.dsp.window.move({{{}, workspace={ws}}})", hw(w)), &format!("movetoworkspace {ws},address:{}", w.hwnd))?;
            }
            if w.maximized {
                // the same call toggles maximized off
                hypr(&format!("hl.dsp.window.fullscreen({{{}, mode=\"maximized\"}})", hw(w)), "fullscreen 1")?;
            }
            Ok(())
        }
        Wm::Sway => {
            if w.minimized {
                sw(w, "scratchpad show")?;
                sw(w, "floating disable")?;
            }
            if w.maximized {
                sw(w, "fullscreen disable")?;
            }
            Ok(())
        }
        Wm::Niri => {
            if w.maximized {
                focus(w)?;
                niri(&["maximize-column"])?;
            }
            Ok(())
        }
        Wm::X11 => {
            wmctrl(&["-ir", &w.hwnd, "-b", "remove,maximized_vert,maximized_horz"])?;
            sys::run("xdotool", &["windowmap", &w.hwnd]).map(|_| ())
        }
        Wm::Other => Err(not_here("restoring")),
    }
}

fn ensure_floating(w: &Win) -> Result<()> {
    if w.floating {
        return Ok(());
    }
    // let the compositor finish the switch before sizing it
    struct Settle;
    impl Drop for Settle {
        fn drop(&mut self) {
            std::thread::sleep(std::time::Duration::from_millis(60));
        }
    }
    let _settle = Settle;
    match detect() {
        Wm::Hyprland => hypr(&format!("hl.dsp.window.float({{{}, action=\"enable\"}})", hw(w)), &format!("setfloating address:{}", w.hwnd)),
        Wm::Niri => niri(&["move-window-to-floating", "--id", &w.hwnd]),
        Wm::Sway => sw(w, "floating enable"),
        _ => Ok(()),
    }
}

/// Keep on top (Hyprland: pin — also shows it on every workspace; sway: sticky).
pub fn set_topmost(w: &Win, on: bool) -> Result<()> {
    if w.topmost == on {
        return Ok(());
    }
    match detect() {
        Wm::Hyprland => {
            ensure_floating(w)?;
            hypr(&format!("hl.dsp.window.pin({{{}}})", hw(w)), &format!("pin address:{}", w.hwnd))
        }
        Wm::Sway => {
            ensure_floating(w)?;
            sw(w, if on { "sticky enable" } else { "sticky disable" })
        }
        Wm::X11 => wmctrl(&["-ir", &w.hwnd, "-b", if on { "add,above" } else { "remove,above" }]),
        _ => Err(not_here("keeping a window on top")),
    }
}

pub fn set_opacity(w: &Win, pct: u8) -> Result<()> {
    let v = format!("{:.2}", pct.clamp(1, 100) as f32 / 100.0);
    match detect() {
        Wm::Hyprland => {
            if hypr_lua() {
                hypr(&format!("hl.dsp.window.set_prop({{{}, prop=\"opacity\", value=\"{v}\"}})", hw(w)), "")
            } else {
                sys::run("hyprctl", &["setprop", &format!("address:{}", w.hwnd), "alpha", &v]).map(|_| ())
            }
        }
        Wm::Sway => sw(w, &format!("opacity {v}")),
        Wm::X11 => {
            let val = ((pct.min(100) as u64 * 0xffff_ffff) / 100).to_string();
            sys::run("xprop", &["-id", &w.hwnd, "-f", "_NET_WM_WINDOW_OPACITY", "32c", "-set", "_NET_WM_WINDOW_OPACITY", &val]).map(|_| ())
        }
        _ => Err(not_here("window opacity")),
    }
}

/// Move and/or resize. Tiling desktops make the window floating first (tiled windows have no
/// free position).
pub fn set_frame(w: &Win, x: Option<i32>, y: Option<i32>, cw: Option<i32>, ch: Option<i32>) -> Result<()> {
    let wm = detect();
    if wm == Wm::Other {
        return Err(not_here("moving / resizing windows"));
    }
    ensure_floating(w)?;
    if let (Some(width), Some(height)) = (cw.or(Some(w.width)), ch.or(Some(w.height)))
        && (cw.is_some() || ch.is_some())
    {
        match wm {
            Wm::Hyprland => hypr(
                &format!("hl.dsp.window.resize({{{}, x={width}, y={height}}})", hw(w)),
                &format!("resizewindowpixel exact {width} {height},address:{}", w.hwnd),
            )?,
            Wm::Niri => {
                niri(&["set-window-width", "--id", &w.hwnd, &width.to_string()])?;
                niri(&["set-window-height", "--id", &w.hwnd, &height.to_string()])?;
            }
            Wm::Sway => sw(w, &format!("resize set {width} {height}"))?,
            Wm::X11 => wmctrl(&["-ir", &w.hwnd, "-e", &format!("0,-1,-1,{width},{height}")])?,
            Wm::Other => unreachable!(),
        }
    }
    if x.is_some() || y.is_some() {
        let (nx, ny) = (x.unwrap_or(w.x), y.unwrap_or(w.y));
        match wm {
            Wm::Hyprland => hypr(
                &format!("hl.dsp.window.move({{{}, x={nx}, y={ny}}})", hw(w)),
                &format!("movewindowpixel exact {nx} {ny},address:{}", w.hwnd),
            )?,
            Wm::Niri => niri(&["move-floating-window", "--id", &w.hwnd, "-x", &nx.to_string(), "-y", &ny.to_string()])?,
            // absolute = screen coordinates (plain "move position" is relative to the workspace)
            Wm::Sway => sw(w, &format!("move absolute position {nx} {ny}"))?,
            Wm::X11 => wmctrl(&["-ir", &w.hwnd, "-e", &format!("0,{nx},{ny},-1,-1")])?,
            Wm::Other => unreachable!(),
        }
    }
    Ok(())
}

/// Move / resize, then check: compositors count borders and title bars their own way (and sway
/// can apply a resize a moment before a window has finished becoming floating). One correction pass.
pub fn set_frame_checked(w: &Win, x: Option<i32>, y: Option<i32>, cw: Option<i32>, ch: Option<i32>) -> Result<()> {
    set_frame(w, x, y, cw, ch)?;
    std::thread::sleep(std::time::Duration::from_millis(80));
    let Ok(now) = refresh(w) else { return Ok(()) };
    // a few pixels off = borders/title counted differently: compensate; far off = the resize
    // didn't take (sway race): just ask again
    let fix = |want: Option<i32>, got: i32| {
        want.filter(|&v| (v - got).abs() > 1).map(|v| if (v - got).abs() <= 40 { v + (v - got) } else { v })
    };
    let (fw, fh) = (fix(cw, now.width), fix(ch, now.height));
    if fw.is_some() || fh.is_some() {
        set_frame(&now, None, None, Some(fw.unwrap_or(now.width)), Some(fh.unwrap_or(now.height)))?;
    }
    let Ok(now) = refresh(w) else { return Ok(()) };
    let (fx, fy) = (fix(x, now.x), fix(y, now.y));
    if fx.is_some() || fy.is_some() {
        set_frame(&now, Some(fx.unwrap_or(now.x)), Some(fy.unwrap_or(now.y)), None, None)?;
    }
    Ok(())
}

pub fn center(w: &Win) -> Result<()> {
    ensure_floating(w)?;
    match detect() {
        Wm::Hyprland => hypr(&format!("hl.dsp.window.center({{{}}})", hw(w)), "centerwindow"),
        Wm::Niri => niri(&["center-window", "--id", &w.hwnd]),
        Wm::Sway => sw(w, "move position center"),
        Wm::X11 => {
            let m = monitors()?.into_iter().find(|m| m.primary).context("no monitor")?;
            set_frame(w, Some(m.x + (m.width - w.width) / 2), Some(m.y + (m.height - w.height) / 2), None, None)
        }
        Wm::Other => Err(not_here("centering")),
    }
}

pub fn set_title(w: &Win, t: &str) -> Result<()> {
    match detect() {
        Wm::X11 => wmctrl(&["-ir", &w.hwnd, "-N", t]),
        _ => Err(anyhow::anyhow!("on Wayland a window's title belongs to its app — it can't be changed from outside")),
    }
}

// ------------------------------------------------------------------ cursor

pub fn cursor_pos() -> Result<(i32, i32)> {
    match detect() {
        Wm::Hyprland => {
            let s = sys::run("hyprctl", &["cursorpos"])?;
            let (a, b) = s.trim().split_once(',').context("unexpected cursorpos output")?;
            Ok((a.trim().parse()?, b.trim().parse()?))
        }
        Wm::X11 => {
            let s = sys::run("xdotool", &["getmouselocation", "--shell"])?;
            let g = |k: &str| s.lines().find_map(|l| l.strip_prefix(&format!("{k}="))).and_then(|v| v.parse().ok()).unwrap_or(0);
            Ok((g("X"), g("Y")))
        }
        _ => Err(not_here("reading the mouse position")),
    }
}

pub fn move_cursor(x: i32, y: i32) -> Result<()> {
    match detect() {
        Wm::Hyprland => hypr(&format!("hl.dsp.cursor.move({{x={x}, y={y}}})"), &format!("movecursor {x} {y}")),
        Wm::Sway => sway(&format!("seat - cursor set {x} {y}")),
        Wm::X11 => sys::run("xdotool", &["mousemove", &x.to_string(), &y.to_string()]).map(|_| ()),
        _ => Err(not_here("moving the mouse to exact coordinates")),
    }
}

// ------------------------------------------------------------------ monitors

/// Same fields as Windows' `monitor list`.
#[derive(Serialize, Clone)]
pub struct Monitor {
    pub index: usize,
    pub device: String,
    pub primary: bool,
    pub x: i32,
    pub y: i32,
    pub width: i32,
    pub height: i32,
    pub refresh_hz: u32,
}

#[derive(Serialize, Clone)]
pub struct Mode {
    pub width: u32,
    pub height: u32,
    pub refresh_hz: u32,
    pub bits: u32,
}

pub fn monitors() -> Result<Vec<Monitor>> {
    let mut v: Vec<Monitor> = match detect() {
        Wm::Hyprland => sys::json("hyprctl", &["-j", "monitors"])?
            .as_array()
            .cloned()
            .unwrap_or_default()
            .iter()
            .map(|m| Monitor {
                index: 0,
                device: m["name"].as_str().unwrap_or_default().into(),
                primary: m["focused"].as_bool() == Some(true),
                x: i(&m["x"]),
                y: i(&m["y"]),
                width: i(&m["width"]),
                height: i(&m["height"]),
                refresh_hz: m["refreshRate"].as_f64().unwrap_or(0.0).round() as u32,
            })
            .collect(),
        Wm::Niri => {
            let o = sys::json("niri", &["msg", "--json", "outputs"])?;
            o.as_object()
                .cloned()
                .unwrap_or_default()
                .values()
                .map(|m| {
                    let cur = &m["modes"][m["current_mode"].as_u64().unwrap_or(0) as usize];
                    Monitor {
                        index: 0,
                        device: m["name"].as_str().unwrap_or_default().into(),
                        primary: false,
                        x: i(&m["logical"]["x"]),
                        y: i(&m["logical"]["y"]),
                        width: i(&cur["width"]),
                        height: i(&cur["height"]),
                        refresh_hz: (cur["refresh_rate"].as_u64().unwrap_or(0) as f64 / 1000.0).round() as u32,
                    }
                })
                .collect()
        }
        Wm::Sway => sys::json("swaymsg", &["-t", "get_outputs"])?
            .as_array()
            .cloned()
            .unwrap_or_default()
            .iter()
            .map(|m| Monitor {
                index: 0,
                device: m["name"].as_str().unwrap_or_default().into(),
                primary: m["focused"].as_bool() == Some(true),
                x: i(&m["rect"]["x"]),
                y: i(&m["rect"]["y"]),
                width: i(&m["current_mode"]["width"]),
                height: i(&m["current_mode"]["height"]),
                refresh_hz: (m["current_mode"]["refresh"].as_u64().unwrap_or(0) as f64 / 1000.0).round() as u32,
            })
            .collect(),
        Wm::X11 => sys::run("xrandr", &["--listmonitors"])?
            .lines()
            .skip(1)
            .filter_map(|l| {
                // " 0: +*HDMI-1 1920/527x1080/296+0+0  HDMI-1"
                let f: Vec<&str> = l.split_whitespace().collect();
                let geo = f.get(2)?;
                let (wh, xy) = geo.split_once('+')?;
                let (w, h) = wh.split_once('x')?;
                let (x, y) = xy.split_once('+')?;
                Some(Monitor {
                    index: 0,
                    device: f.last()?.to_string(),
                    primary: f.get(1)?.contains('*'),
                    x: x.parse().ok()?,
                    y: y.parse().ok()?,
                    width: w.split('/').next()?.parse().ok()?,
                    height: h.split('/').next()?.parse().ok()?,
                    refresh_hz: 0,
                })
            })
            .collect(),
        Wm::Other => return Err(not_here("listing monitors")),
    };
    v.sort_by_key(|m| (m.x, m.y));
    if !v.iter().any(|m| m.primary)
        && let Some(f) = v.first_mut()
    {
        f.primary = true;
    }
    for (n, m) in v.iter_mut().enumerate() {
        m.index = n;
    }
    Ok(v)
}

pub fn modes(index: Option<usize>) -> Result<Vec<Mode>> {
    let mons = monitors()?;
    let m = pick_monitor(&mons, index)?;
    let parse = |s: &str| -> Option<Mode> {
        // "1920x1080@60.00Hz"
        let (wh, hz) = s.split_once('@')?;
        let (w, h) = wh.split_once('x')?;
        Some(Mode { width: w.parse().ok()?, height: h.parse().ok()?, refresh_hz: hz.trim_end_matches("Hz").parse::<f64>().ok()?.round() as u32, bits: 32 })
    };
    Ok(match detect() {
        Wm::Hyprland => sys::json("hyprctl", &["-j", "monitors"])?
            .as_array()
            .and_then(|a| a.iter().find(|x| x["name"] == m.device.as_str()).cloned())
            .and_then(|x| x["availableModes"].as_array().cloned())
            .unwrap_or_default()
            .iter()
            .filter_map(|s| parse(s.as_str()?))
            .collect(),
        Wm::Niri => sys::json("niri", &["msg", "--json", "outputs"])?[m.device.as_str()]["modes"]
            .as_array()
            .cloned()
            .unwrap_or_default()
            .iter()
            .map(|x| Mode { width: x["width"].as_u64().unwrap_or(0) as u32, height: x["height"].as_u64().unwrap_or(0) as u32, refresh_hz: (x["refresh_rate"].as_u64().unwrap_or(0) as f64 / 1000.0).round() as u32, bits: 32 })
            .collect(),
        Wm::Sway => sys::json("swaymsg", &["-t", "get_outputs"])?
            .as_array()
            .and_then(|a| a.iter().find(|x| x["name"] == m.device.as_str()).cloned())
            .and_then(|x| x["modes"].as_array().cloned())
            .unwrap_or_default()
            .iter()
            .map(|x| Mode { width: x["width"].as_u64().unwrap_or(0) as u32, height: x["height"].as_u64().unwrap_or(0) as u32, refresh_hz: (x["refresh"].as_u64().unwrap_or(0) as f64 / 1000.0).round() as u32, bits: 32 })
            .collect(),
        _ => return Err(not_here("listing display modes")),
    })
}

fn pick_monitor(mons: &[Monitor], index: Option<usize>) -> Result<Monitor> {
    match index {
        Some(i) => mons.get(i).cloned().with_context(|| format!("no monitor {i} (see `ncmd monitor list`)")),
        None => mons.iter().find(|m| m.primary).cloned().context("no monitor found"),
    }
}

pub fn power(on: bool) -> Result<()> {
    match detect() {
        Wm::Hyprland => hypr(&format!("hl.dsp.dpms({{action=\"{}\"}})", if on { "on" } else { "off" }), if on { "dpms on" } else { "dpms off" }),
        Wm::Niri => niri(&[if on { "power-on-monitors" } else { "power-off-monitors" }]),
        Wm::Sway => sway(&format!("output * power {}", if on { "on" } else { "off" })),
        Wm::X11 => sys::run("xset", &["dpms", "force", if on { "on" } else { "off" }]).map(|_| ()),
        Wm::Other => Err(not_here("turning screens off")),
    }
}

/// Change resolution / refresh rate (the compositor applies it until the next config reload).
pub fn set_mode(index: Option<usize>, width: Option<u32>, height: Option<u32>, hz: Option<u32>) -> Result<()> {
    let mons = monitors()?;
    let m = pick_monitor(&mons, index)?;
    let (w, h) = (width.unwrap_or(m.width as u32), height.unwrap_or(m.height as u32));
    let rate = hz.unwrap_or(m.refresh_hz);
    match detect() {
        Wm::Hyprland => {
            let spec = format!("{},{w}x{h}@{rate},{}x{},1", m.device, m.x, m.y);
            if hypr_lua() {
                sys::run("hyprctl", &["eval", &format!("hl.monitor({{output=\"{}\", mode=\"{w}x{h}@{rate}\", position=\"{}x{}\", scale=1}})", m.device, m.x, m.y)])?;
            } else {
                sys::run("hyprctl", &["keyword", "monitor", &spec])?;
            }
        }
        Wm::Niri => {
            sys::run("niri", &["msg", "output", &m.device, "mode", &format!("{w}x{h}@{rate}")])?;
        }
        Wm::Sway => sway(&format!("output {} mode {w}x{h}@{rate}Hz", m.device))?,
        Wm::X11 => {
            sys::run("xrandr", &["--output", &m.device, "--mode", &format!("{w}x{h}"), "--rate", &rate.to_string()])?;
        }
        Wm::Other => return Err(not_here("changing the resolution")),
    }
    Ok(())
}

// ------------------------------------------------------------------ floating / pinned / workspaces

/// Floating (free-moving) instead of tiled.
pub fn set_floating(w: &Win, on: bool) -> Result<()> {
    if w.floating == on {
        return Ok(());
    }
    let act = if on { "enable" } else { "disable" };
    match detect() {
        Wm::Hyprland => hypr(&format!("hl.dsp.window.float({{{}, action=\"{act}\"}})", hw(w)), &format!("{} address:{}", if on { "setfloating" } else { "settiled" }, w.hwnd)),
        Wm::Niri => niri(&[if on { "move-window-to-floating" } else { "move-window-to-tiling" }, "--id", &w.hwnd]),
        Wm::Sway => sw(w, &format!("floating {act}")),
        Wm::X11 => Err(anyhow::anyhow!("X11 windows always float (there is no tiling to leave)")),
        Wm::Other => Err(not_here("floating windows")),
    }
}

/// Show on every workspace.
pub fn set_pinned(w: &Win, on: bool) -> Result<()> {
    match detect() {
        Wm::Hyprland => {
            if w.topmost == on {
                return Ok(());
            }
            ensure_floating(w)?;
            hypr(&format!("hl.dsp.window.pin({{{}}})", hw(w)), &format!("pin address:{}", w.hwnd))
        }
        Wm::Sway => {
            ensure_floating(w)?;
            sw(w, if on { "sticky enable" } else { "sticky disable" })
        }
        Wm::X11 => wmctrl(&["-ir", &w.hwnd, "-b", if on { "add,sticky" } else { "remove,sticky" }]),
        Wm::Niri => Err(anyhow::anyhow!("niri has no windows on every workspace (each monitor scrolls its own)")),
        Wm::Other => Err(not_here("pinning windows")),
    }
}

#[derive(Serialize, Clone)]
pub struct Workspace {
    pub name: String,
    pub monitor: String,
    pub windows: usize,
    pub active: bool,
}

pub fn workspaces() -> Result<Vec<Workspace>> {
    let mut v: Vec<Workspace> = match detect() {
        Wm::Hyprland => {
            let active = sys::json("hyprctl", &["activeworkspace", "-j"])?["id"].as_i64();
            sys::json("hyprctl", &["workspaces", "-j"])?
                .as_array()
                .cloned()
                .unwrap_or_default()
                .iter()
                .filter(|w| w["id"].as_i64().unwrap_or(0) > 0) // not special: workspaces
                .map(|w| Workspace {
                    name: w["name"].as_str().unwrap_or_default().to_string(),
                    monitor: w["monitor"].as_str().unwrap_or_default().to_string(),
                    windows: w["windows"].as_u64().unwrap_or(0) as usize,
                    active: w["id"].as_i64() == active,
                })
                .collect()
        }
        Wm::Niri => {
            let wins = sys::json("niri", &["msg", "-j", "windows"])?;
            let ws = sys::json("niri", &["msg", "-j", "workspaces"])?;
            ws.as_array()
                .cloned()
                .unwrap_or_default()
                .iter()
                .map(|w| Workspace {
                    name: w["name"].as_str().map(str::to_string).unwrap_or_else(|| w["idx"].to_string()),
                    monitor: w["output"].as_str().unwrap_or_default().to_string(),
                    windows: wins.as_array().map_or(0, |a| a.iter().filter(|x| x["workspace_id"] == w["id"]).count()),
                    active: w["is_focused"].as_bool() == Some(true),
                })
                .collect()
        }
        Wm::Sway => {
            let tree = sys::json("swaymsg", &["-t", "get_tree", "-r"])?;
            fn count(n: &Value) -> usize {
                let own = usize::from(n["pid"].as_u64().is_some() && n["type"] == "con" || n["type"] == "floating_con");
                own + n["nodes"].as_array().into_iter().flatten().chain(n["floating_nodes"].as_array().into_iter().flatten()).map(count).sum::<usize>()
            }
            let mut counts = std::collections::HashMap::new();
            fn find(n: &Value, counts: &mut std::collections::HashMap<String, usize>) {
                if n["type"] == "workspace" {
                    counts.insert(n["name"].as_str().unwrap_or_default().to_string(), n["nodes"].as_array().into_iter().flatten().chain(n["floating_nodes"].as_array().into_iter().flatten()).map(count).sum());
                    return;
                }
                for c in n["nodes"].as_array().into_iter().flatten() {
                    find(c, counts);
                }
            }
            find(&tree, &mut counts);
            sys::json("swaymsg", &["-t", "get_workspaces", "-r"])?
                .as_array()
                .cloned()
                .unwrap_or_default()
                .iter()
                .map(|w| {
                    let name = w["name"].as_str().unwrap_or_default().to_string();
                    Workspace { windows: counts.get(&name).copied().unwrap_or(0), monitor: w["output"].as_str().unwrap_or_default().to_string(), active: w["focused"].as_bool() == Some(true), name }
                })
                .collect()
        }
        Wm::X11 => {
            sys::run("wmctrl", &["-d"])?
                .lines()
                .map(|l| {
                    let f: Vec<&str> = l.split_whitespace().collect();
                    let idx: usize = f.first().and_then(|x| x.parse().ok()).unwrap_or(0);
                    let wins = sys::run("wmctrl", &["-l"]).unwrap_or_default().lines().filter(|w| w.split_whitespace().nth(1).and_then(|d| d.parse::<usize>().ok()) == Some(idx)).count();
                    Workspace { name: (idx + 1).to_string(), monitor: String::new(), windows: wins, active: f.get(1) == Some(&"*") }
                })
                .collect()
        }
        Wm::Other => return Err(not_here("workspaces")),
    };
    v.sort_by(|a, b| match (a.name.parse::<i64>(), b.name.parse::<i64>()) {
        (Ok(x), Ok(y)) => x.cmp(&y),
        _ => a.name.cmp(&b.name),
    });
    Ok(v)
}

/// X11 desktops are 0-based internally, 1-based for people.
fn x11_desktop(name: &str) -> Result<String> {
    let n: usize = name.parse().map_err(|_| anyhow::anyhow!("X11 workspaces are numbers (1, 2, …)"))?;
    Ok(n.saturating_sub(1).to_string())
}

pub fn switch_workspace(name: &str) -> Result<()> {
    match detect() {
        Wm::Hyprland => hypr(&format!("hl.dsp.focus({{workspace=\"{name}\"}})"), &format!("workspace {name}")),
        Wm::Niri => niri(&["focus-workspace", name]),
        Wm::Sway => sway(&if name.parse::<i64>().is_ok() { format!("workspace number {name}") } else { format!("workspace {name}") }),
        Wm::X11 => wmctrl(&["-s", &x11_desktop(name)?]),
        Wm::Other => Err(not_here("switching workspaces")),
    }
}

pub fn move_to_workspace(w: &Win, name: &str, follow: bool) -> Result<()> {
    match detect() {
        Wm::Hyprland => hypr(
            &format!("hl.dsp.window.move({{{}, workspace=\"{name}\", follow={follow}}})", hw(w)),
            &format!("{} {name},address:{}", if follow { "movetoworkspace" } else { "movetoworkspacesilent" }, w.hwnd),
        ),
        Wm::Niri => niri(&["move-window-to-workspace", "--window-id", &w.hwnd, "--focus", if follow { "true" } else { "false" }, name]),
        Wm::Sway => {
            let ws = if name.parse::<i64>().is_ok() { format!("number {name}") } else { name.to_string() };
            sw(w, &format!("move container to workspace {ws}"))?;
            if follow { sway(&format!("workspace {ws}")) } else { Ok(()) }
        }
        Wm::X11 => {
            let d = x11_desktop(name)?;
            wmctrl(&["-i", "-r", &w.hwnd, "-t", &d])?;
            if follow { wmctrl(&["-s", &d]) } else { Ok(()) }
        }
        Wm::Other => Err(not_here("moving windows between workspaces")),
    }
}

// ------------------------------------------------------------------ selectors

/// Same selector syntax as Windows: active | title:<t> | exact:<t> | class:<c> | process:<exe> |
/// pid:<n> | hwnd:<id> (or id:<id>) | <text> = title substring.
pub fn resolve(sel: &str) -> Result<Vec<Win>> {
    let all = windows()?;
    let l = sel.to_lowercase();
    let (k, v) = sel.split_once(':').map(|(k, v)| (k.to_lowercase(), v)).unwrap_or_default();
    let hits: Vec<Win> = match (l.as_str(), k.as_str()) {
        ("active" | "foreground" | "fg", _) => all.into_iter().filter(|w| w.focused).collect(),
        ("cursor" | "mouse", _) => under_cursor(all)?.into_iter().collect(),
        (_, "title" | "t") => all.into_iter().filter(|w| w.title.to_lowercase().contains(&v.to_lowercase())).collect(),
        (_, "exact") => all.into_iter().filter(|w| w.title == v).collect(),
        (_, "class" | "c" | "app") => all.into_iter().filter(|w| w.class.eq_ignore_ascii_case(v)).collect(),
        (_, "process" | "proc" | "exe" | "p") => {
            let want = crate::util::norm_exe(v);
            all.into_iter().filter(|w| crate::util::norm_exe(&w.process) == want).collect()
        }
        (_, "pid") => all.into_iter().filter(|w| w.pid.to_string() == v).collect(),
        (_, "hwnd" | "handle" | "id") => all.into_iter().filter(|w| w.hwnd.eq_ignore_ascii_case(v)).collect(),
        _ => all.into_iter().filter(|w| w.title.to_lowercase().contains(&l)).collect(),
    };
    if hits.is_empty() {
        bail!("no window matches '{sel}'");
    }
    // the focused one first
    let mut hits = hits;
    hits.sort_by_key(|w| !w.focused);
    Ok(hits)
}

/// The window under the mouse pointer.
fn under_cursor(all: Vec<Win>) -> Result<Option<Win>> {
    if detect() == Wm::X11 {
        // xdotool knows the exact window, stacking included
        let o = sys::run("xdotool", &["getmouselocation", "--shell"])?;
        let id = o.lines().find_map(|l| l.strip_prefix("WINDOW=")).and_then(|v| v.trim().parse::<u64>().ok()).unwrap_or(0);
        let want = format!("0x{id:x}");
        // the pointer may be over a child of the managed window: fall back to the frame test
        if let Some(w) = all.iter().find(|w| w.hwnd == want) {
            return Ok(Some(w.clone()));
        }
    }
    let (cx, cy) = cursor_pos().map_err(|_| anyhow::anyhow!("the `cursor` selector needs the pointer position, which {} doesn't share", name(detect())))?;
    let mut hits: Vec<Win> = all.into_iter().filter(|w| w.visible && !w.minimized && cx >= w.x && cy >= w.y && cx < w.x + w.width && cy < w.y + w.height).collect();
    // overlapping windows: the focused one is on top, then floating ones (above tiled)
    hits.sort_by_key(|w| (!w.focused, !w.floating));
    Ok(hits.into_iter().next())
}

/// Re-read a window after changing it.
pub fn refresh(w: &Win) -> Result<Win> {
    windows()?.into_iter().find(|x| x.hwnd == w.hwnd).context("the window is gone")
}
