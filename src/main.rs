//! Rig Hub: one app for your mouse, keyboard, cooler LCD, headset and mic.

#![cfg_attr(windows, windows_subsystem = "windows")]

mod audio;
#[cfg(target_os = "linux")]
mod autostart;
mod diagram;
#[cfg(target_os = "linux")]
mod g535;
mod keys;
mod kraken;
#[cfg(target_os = "linux")]
mod keyboard;
#[cfg(target_os = "linux")]
mod mouse;
#[cfg(target_os = "linux")]
mod sound;
mod theme;
mod workers;

use eframe::egui::{
    self, Align2, Color32, FontFamily, FontId, Frame, Pos2, Rect, RichText, Sense, Slider, Stroke,
    TextureHandle, Ui, Vec2, vec2,
};
use resvg::{tiny_skia, usvg};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use theme::{Palette, bold};
use tray_icon::menu::{Menu, MenuEvent, MenuId, MenuItem, PredefinedMenuItem};
use workers::{lock_state, set_toast, toast_expired, CoolerCmd, Dev, HeadsetCmd, MicCmd, Settings, Shared, State, UpdateCheck, Workers};

const REPO: &str = env!("CARGO_PKG_REPOSITORY");
const VERSION: &str = env!("CARGO_PKG_VERSION");
const ICON_SVG: &[u8] = include_bytes!("../assets/rig-hub.svg");

// ------------------------------------------------------------- platform bits

#[cfg(target_os = "linux")]
pub fn hwmon(prefix: &str) -> Option<PathBuf> {
    std::fs::read_dir("/sys/class/hwmon").ok()?.flatten().map(|e| e.path()).find(|p| {
        std::fs::read_to_string(p.join("name")).is_ok_and(|n| n.trim().starts_with(prefix))
    })
}

/// One hwmon temperature in millidegrees. `f32::from_str` also accepts "nan" and
/// "inf"; those are not readings (same rule as `kraken::hwmon_value`).
#[cfg(target_os = "linux")]
fn parse_temp_milli(text: &str) -> Option<f32> {
    let v = text.trim().parse::<f32>().ok()?;
    v.is_finite().then_some(v)
}

#[cfg(target_os = "linux")]
pub fn cpu_temp() -> Option<f32> {
    let dir = hwmon("k10temp").or_else(|| hwmon("coretemp"))?;
    let milli = parse_temp_milli(&std::fs::read_to_string(dir.join("temp1_input")).ok()?)?;
    Some(milli / 1000.0)
}

/// App icon as straight (non-premultiplied) RGBA.
fn icon_rgba(size: u32) -> Vec<u8> {
    let tree = usvg::Tree::from_data(ICON_SVG, &usvg::Options::default(), &usvg::Resolvers::default()).expect("bundled icon");
    let mut pm = tiny_skia::Pixmap::new(size, size).unwrap();
    let s = size as f32 / tree.size().width();
    resvg::render(&tree, tiny_skia::Transform::from_scale(s, s), &mut pm.as_mut());
    pm.pixels()
        .iter()
        .flat_map(|p| {
            let c = p.demultiply();
            [c.red(), c.green(), c.blue(), c.alpha()]
        })
        .collect()
}

/// After this many `gresource` timeouts in a row, stop retrying until the window reopens.
const ARTWORK_TIMEOUT_LIMIT: u8 = 3;

fn artwork_timeouts_exhausted(timeouts: u8) -> bool {
    timeouts >= ARTWORK_TIMEOUT_LIMIT
}

fn artwork_attempt_changed(previous: Option<&str>, model: &str) -> bool {
    previous != Some(model)
}

/// Use the desktop's own sans font when fontconfig can tell us which one it is.
fn setup_fonts(ctx: &egui::Context) {
    let mut fonts = egui::FontDefinitions::default();
    let mut defaults = fonts.families[&FontFamily::Proportional].clone();
    let find = |pattern: &str| -> Option<Vec<u8>> {
        // audio::command also sets CREATE_NO_WINDOW on Windows, so no black window flashes
        let mut c = audio::command("fc-match");
        c.args(["-f", "%{file}", pattern]);
        let out = audio::output_with_timeout(c, Duration::from_secs(3)).ok()?;
        std::fs::read(String::from_utf8(out.stdout).ok()?).ok()
    };
    if let Some(regular) = find("sans-serif") {
        fonts.font_data.insert("sys".into(), Arc::new(egui::FontData::from_owned(regular)));
        fonts.families.get_mut(&FontFamily::Proportional).unwrap().insert(0, "sys".into());
    }
    if let Some(b) = find("sans-serif:weight=bold") {
        fonts.font_data.insert("sys-bold".into(), Arc::new(egui::FontData::from_owned(b)));
        defaults.insert(0, "sys-bold".into());
    }
    fonts.families.insert(FontFamily::Name("bold".into()), defaults);
    ctx.set_fonts(fonts);
}

/// One window only: a second launch pokes the running app to show itself and exits. Without
/// `poke` (autostart while the app already runs) it exits quietly.
/// The held lock file is `None` when it couldn't be opened (e.g. a read-only runtime
/// dir): the app then runs without an flock, best effort, like on Windows.
#[cfg(unix)]
fn single_instance(poke: bool) -> Result<Option<(std::os::unix::net::UnixListener, Option<std::fs::File>)>, ()> {
    lock_socket(&socket_path(), poke)
}

/// The single-instance socket. Prefer the per-user runtime/cache dir: on macOS
/// (no XDG_RUNTIME_DIR) the old path was `/tmp/rig-hub.sock`, and another user
/// binding that name makes `connect` succeed so this launch exits.
#[cfg(unix)]
fn socket_path() -> PathBuf {
    socket_path_in(private_dir(), std::env::temp_dir())
}

#[cfg(unix)]
fn socket_path_in(private: Option<PathBuf>, temp: PathBuf) -> PathBuf {
    private.unwrap_or(temp).join("rig-hub.sock")
}

/// The single-instance guard. An flock on a lock file next to the socket decides exactly
/// one winner even when two launches race (the old remove+bind alone could let both through
/// and leave the first instance unreachable); the socket itself is what a second launch
/// pokes to make the first show its window. The returned File holds the lock for the
/// app's lifetime — but only if the lock file could be opened; a lock-file open failure
/// (e.g. a read-only runtime dir) is not a running instance, so startup then continues
/// without the flock, best effort.
#[cfg(unix)]
fn lock_socket(path: &Path, poke: bool) -> Result<Option<(std::os::unix::net::UnixListener, Option<std::fs::File>)>, ()> {
    use std::os::unix::net::{UnixListener, UnixStream};
    let lock = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false) // the content is never used, only the flock on it
        .open(path.with_extension("lock"))
        .ok();
    match lock.as_ref() {
        Some(f) if f.try_lock().is_ok() => {}
        Some(_) => {
            // the lock file opened but is held: another instance — poke its socket
            // first, so it shows its window (even when hidden in the tray) before exit
            if poke {
                let _ = UnixStream::connect(path);
            }
            return Err(());
        }
        // The lock file itself couldn't be opened (e.g. a read-only runtime dir): no
        // flock is possible, so this is NOT a running instance — fall through to
        // socket-only detection and start anyway, best effort (as on Windows)
        None => {}
    }
    if UnixStream::connect(path).is_ok() {
        return Err(()); // a live instance (e.g. an older build without the lock file): poke it
    }
    let _ = std::fs::remove_file(path); // stale socket left by a crash
    Ok(UnixListener::bind(path).ok().map(|l| (l, lock)))
}

fn open_url(url: &str) {
    let _ = webbrowser::open(url);
}

// ------------------------------------------------------------- update check

/// (major, minor, patch, (pre-release kind, number)); a release is kind 3, above alpha/beta/rc.
type Ver = (u32, u32, u32, (u8, u32));

fn ver(v: &str) -> Option<Ver> {
    let (core, pre) = match v.split_once('-') {
        Some((c, p)) => (c, Some(p)),
        None => (v, None),
    };
    let mut n = core.split('.');
    let mut num = || n.next()?.parse().ok();
    let nums = (num()?, num()?, num()?);
    if n.next().is_some() {
        return None; // 1.2.3.4 isn't a version we ship
    }
    let (name, n) = match pre {
        Some(p) => p.split_once('.').unwrap_or((p, "0")),
        None => return Some((nums.0, nums.1, nums.2, (3, 0))),
    };
    let kind = match name {
        "alpha" => 0,
        "beta" => 1,
        "rc" => 2,
        _ => return None,
    };
    Some((nums.0, nums.1, nums.2, (kind, n.parse().ok()?)))
}

/// True only when `latest` really is ahead: garbage on either side means no update.
fn is_newer(latest: &str, current: &str) -> bool {
    match (ver(latest), ver(current)) {
        (Some(l), Some(c)) => l > c,
        _ => false,
    }
}

/// The tag out of curl -I's `location:` header, without the leading "v".
fn latest_tag(headers: &str) -> Option<&str> {
    let url = headers
        .lines()
        .rev()
        .find(|l| l.trim_start().get(..9).is_some_and(|p| p.eq_ignore_ascii_case("location:")))?
        .split_once(':')?
        .1
        .trim();
    let tag = url.split("/tag/").nth(1)?.split('/').next()?;
    let tag = tag.strip_prefix('v').unwrap_or(tag);
    ver(tag).is_some().then_some(tag)
}

fn bug_report_url(st: &State) -> String {
    fn line<T>(d: &Dev<T>, name: impl Fn(&T) -> String) -> String {
        match d {
            Dev::Ok(t) => name(t),
            Dev::Missing(why) => format!("unavailable ({why})"),
            Dev::Loading => "loading".into(),
        }
    }
    let kernel = std::fs::read_to_string("/proc/sys/kernel/osrelease").unwrap_or_default();
    let desktop = std::env::var("XDG_CURRENT_DESKTOP").unwrap_or_default();
    let session = std::env::var("XDG_SESSION_TYPE").unwrap_or_default();
    #[cfg(target_os = "linux")]
    let mouse = line(&st.mouse, |m| format!("{} ({})", m.name, m.model));
    #[cfg(not(target_os = "linux"))]
    let mouse = "n/a".to_string();
    #[cfg(target_os = "linux")]
    let keyboard = line(&st.keyboards, |all| all.iter().map(|k| k.public_name()).collect::<Vec<_>>().join(", "));
    #[cfg(not(target_os = "linux"))]
    let keyboard = "n/a".to_string();
    let body = format!(
        "**What happened?**\n\n\n**What did you expect?**\n\n\n**Steps to reproduce**\n1. \n\n\
         ---\n<details><summary>System (filled in by Rig Hub)</summary>\n\n\
         - Rig Hub {VERSION}\n- OS: {} {}\n- Kernel: {}\n- Desktop: {desktop} ({session})\n\
         - Cooler: {}\n- Mouse: {mouse}\n- Keyboard: {keyboard}\n- Headset: {}\n- Mic: {}\n\n</details>\n",
        std::env::consts::OS,
        std::env::consts::ARCH,
        kernel.trim(),
        line(&st.cooler, |c| c.name.to_string()),
        line(&st.headset, |h| h.public_name().to_string()),
        line(&st.mic, |m| format!("ALSA card {}", m.card)),
    );
    format!("{REPO}/issues/new?labels=bug&title={}&body={}", urlencoding::encode("Bug: "), urlencoding::encode(&body))
}

// --------------------------------------------------------------------- tray

enum TrayMsg {
    Show,
    Menu(MenuId),
}

struct Tray {
    _icon: tray_icon::TrayIcon,
    menu: Menu,
    /// greyed-out status rows at the top of the menu, one per `shown_rows` entry
    rows: Vec<MenuItem>,
    show: MenuItem,
    bug: MenuItem,
    quit: MenuItem,
    /// the status file's last content, "" before the first
    last: String,
}

impl Tray {
    fn new(ctx: &workers::Context, tx: Sender<TrayMsg>) -> Option<Self> {
        let show = MenuItem::new("Open Rig Hub", true, None);
        let bug = MenuItem::new("Report a bug…", true, None);
        let quit = MenuItem::new("Quit", true, None);
        let menu = Menu::new();
        menu.append_items(&[&PredefinedMenuItem::separator(), &show, &bug, &quit]).ok()?;
        let icon = tray_icon::Icon::from_rgba(icon_rgba(64), 64, 64).ok()?;
        let tray = tray_icon::TrayIconBuilder::new()
            .with_id("rig-hub")
            .with_title("Rig Hub")
            .with_tooltip("Rig Hub")
            .with_icon(icon)
            .with_menu(Box::new(menu.clone()))
            .with_menu_on_left_click(false)
            .build()
            .ok()?;
        let (c, t) = (ctx.clone(), tx.clone());
        MenuEvent::set_event_handler(Some(Arc::new(move |e: MenuEvent| {
            let _ = t.send(TrayMsg::Menu(e.id));
            c.request_repaint();
        })));
        let c = ctx.clone();
        tray_icon::TrayIconEvent::set_event_handler(Some(move |e| {
            if let tray_icon::TrayIconEvent::Click { button: tray_icon::MouseButton::Left, .. } = e {
                let _ = tx.send(TrayMsg::Show);
                c.request_repaint();
            }
        }));
        Some(Self { _icon: tray, menu, rows: Vec::new(), show, bug, quit, last: String::new() })
    }

    fn refresh(&mut self, st: &State) {
        let rows = shown_rows(st);
        let all = rows.iter().map(|(l, v)| format!("{l}  {v}")).collect::<Vec<_>>();
        let status = status_json(st, &rows);
        if status == self.last {
            return;
        }
        if self.rows.len() != rows.len() {
            // a battery came or went, or the user switched a row
            for item in self.rows.drain(..) {
                let _ = self.menu.remove(&item);
            }
            for i in 0..rows.len() {
                let item = MenuItem::new("", false, None);
                let _ = self.menu.insert(&item, i);
                self.rows.push(item);
            }
        }
        for (item, text) in self.rows.iter().zip(&all) {
            item.set_text(text);
        }
        let _ = self._icon.set_tooltip(Some(if all.is_empty() { "Rig Hub".into() } else { all.join("\n") }));
        // on a failed write keep `last` stale, so the next refresh tries again
        if write_status(&status) {
            self.last = status;
        }
    }
}

/// One reading worth a glance, for the tray menu and the KDE widget.
struct StatusRow {
    /// what Settings remembers the user's choice by
    key: String,
    label: String,
    value: String,
    /// batteries are shown unless switched off, everything else only when switched on
    battery: bool,
}

impl StatusRow {
    fn is_on(&self, s: &Settings) -> bool {
        s.tray_rows.get(&self.key).copied().unwrap_or(self.battery)
    }
}

/// Every reading there is, shown or not.
fn status_rows(st: &State) -> Vec<StatusRow> {
    let row = |key: &str, label: &str, value: String, battery| StatusRow { key: key.into(), label: label.into(), value, battery };
    let headset = match &st.headset {
        Dev::Ok(h) => match &h.battery {
            audio::Battery::Level(p) => format!("{p}%"),
            audio::Battery::Charging(Some(p)) => format!("{p}% ⚡"),
            audio::Battery::Charging(None) => "charging ⚡".into(),
            audio::Battery::Off => "off".into(),
            audio::Battery::Unknown => "unknown".into(),
            audio::Battery::Absent => "no battery".into(),
        },
        // still looking, or headsetcontrol found nothing: not "off"
        // ("off" is a receiver that answered for a headset that did not)
        _ => "–".into(),
    };
    let mut rows = vec![row("headset", "🎧 Headset", headset, true)];
    for b in &st.batteries {
        let value = format!("{}{}", b.level, if b.charging { " ⚡" } else { "" });
        // two controllers of one model have the same name, but not the same serial
        let id = if b.serial.is_empty() { &b.name } else { &b.serial };
        rows.push(row(&format!("battery:{id}"), &format!("🔋 {}", b.name), value, true));
    }
    let status = st.liquid.as_ref();
    let or_dash = |v: Option<String>| v.unwrap_or_else(|| "–".into());
    // an unreadable hwmon file is unknown ("–"), not a fake 0.0 °C / 0 rpm
    rows.push(row("liquid", "💧 Liquid", or_dash(status.and_then(|s| s.liquid_c).map(|t| format!("{t:.1} °C"))), false));
    rows.push(row("cpu", "🌡 CPU", or_dash(st.cpu_c.map(|c| format!("{c:.0} °C"))), false));
    rows.push(row("pump", "🌀 Pump", or_dash(status.and_then(|s| s.pump_rpm).map(|r| format!("{r} rpm"))), false));
    rows.push(row("fans", "🌀 Fans", or_dash(status.and_then(|s| s.fan_rpm).map(|r| format!("{r} rpm"))), false));
    rows.push(row("mouse", "🖱 Mouse", or_dash(current_dpi(st).map(|d| format!("{d} DPI"))), false));
    rows
}

/// (label, value) of the rows to show. A headset that isn't there or has no battery is left out.
fn shown_rows(st: &State) -> Vec<(String, String)> {
    let no_battery = st.headset.ok().is_none_or(|h| h.battery == audio::Battery::Absent);
    status_rows(st)
        .into_iter()
        .filter(|r| r.is_on(&st.settings) && !(r.key == "headset" && no_battery))
        .map(|r| (r.label, r.value))
        .collect()
}

/// Somewhere only this user can write, never a shared /tmp where another user could plant files
/// or symlinks. None if there's no such place: the status file and window raising are skipped.
fn private_dir() -> Option<PathBuf> {
    private_dir_in(dirs::runtime_dir(), dirs::cache_dir())
}

/// `private_dir` with the environment sources as parameters, so tests can point it at temp
/// dirs. `runtime` is the value of XDG_RUNTIME_DIR as `dirs` reports it (None when unset or
/// relative, Some otherwise — even when it doesn't name a directory).
fn private_dir_in(runtime: Option<PathBuf>, cache: Option<PathBuf>) -> Option<PathBuf> {
    // A real XDG_RUNTIME_DIR is owner-only, but don't rely on it: this dir holds the KWin
    // raise script (which KWin executes) and the widget's status file, so a runtime dir
    // that anyone else can write would let another local user replace them. One that isn't
    // even a directory (a stale or wrong env value) can't be written either, so fall back
    // instead of failing every status write forever. metadata() follows a symlinked
    // XDG_RUNTIME_DIR, like the widget's `find -H` does, so both pick the target's mode.
    if let Some(dir) = runtime.filter(|d| d.is_dir()) {
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            if std::fs::metadata(&dir).is_ok_and(|m| m.permissions().mode() & 0o077 == 0) {
                return Some(dir);
            }
        }
        #[cfg(not(unix))]
        return Some(dir);
    }
    // Fallback: our own folder in the cache dir. That folder's directory entry lives in the
    // cache dir, so on unix the cache dir must not let anyone else replace `rig-hub` inside
    // it (the KWin raise script there is executed by KWin): it must be a real directory —
    // symlink_metadata, not followed — owned by us, and not group/other-writable unless it
    // is sticky (like /tmp), where owners can't replace each other's entries. `rig-hub`
    // itself must likewise be a real directory owned by us, never a symlink to write through.
    let cache = cache?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::{MetadataExt, PermissionsExt};
        std::fs::create_dir_all(&cache).ok()?;
        let cm = std::fs::symlink_metadata(&cache).ok()?;
        if !cm.is_dir() || cm.uid() != current_uid() {
            return None;
        }
        let mode = cm.permissions().mode();
        if mode & 0o022 != 0 && mode & 0o1000 == 0 {
            return None; // group/other-writable and not sticky: our rig-hub could be swapped
        }
        let dir = cache.join("rig-hub");
        std::fs::create_dir_all(&dir).ok()?;
        let dm = std::fs::symlink_metadata(&dir).ok()?;
        if !dm.is_dir() || dm.uid() != current_uid() {
            return None;
        }
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700)).ok()?;
        Some(dir)
    }
    #[cfg(not(unix))]
    {
        let dir = cache.join("rig-hub");
        std::fs::create_dir_all(&dir).ok()?;
        Some(dir)
    }
}

/// The process's uid, for the ownership checks on the private dir. Declared here rather
/// than pulling in libc: the symbol is always linked on unix.
#[cfg(unix)]
fn current_uid() -> u32 {
    // SAFETY: getuid() takes no arguments and returns a plain integer; it is always
    // available on unix.
    unsafe extern "C" {
        fn getuid() -> u32;
    }
    unsafe { getuid() }
}

/// For the KDE widget (`plasmoid/`), which polls this file while Rig Hub runs. The widget looks in
/// the same place: XDG_RUNTIME_DIR when it is a directory only the user can write,
/// else `${XDG_CACHE_HOME:-$HOME/.cache}/rig-hub`.
fn status_path() -> Option<PathBuf> {
    Some(private_dir()?.join("rig-hub-status.json"))
}

fn status_json(st: &State, rows: &[(String, String)]) -> String {
    let panel = match st.headset.ok().map(|h| &h.battery) {
        Some(audio::Battery::Level(p)) => format!("{p}%"),
        Some(audio::Battery::Charging(Some(p))) => format!("{p}% ⚡"),
        Some(audio::Battery::Charging(None)) => "charging ⚡".into(),
        Some(audio::Battery::Unknown) => "unknown".to_string(),
        _ => String::new(),
    };
    serde_json::json!({ "panel": panel, "rows": rows }).to_string()
}

fn write_status(body: &str) -> bool {
    // nowhere to write yet: false, so the next refresh tries again
    let Some(path) = status_path() else { return false };
    write_atomic(&path, body, false)
}

/// Write then rename, so readers (the widget, Plasma) never see half a file. `durable`
/// syncs first, so a power cut can't leave the renamed file empty: for settings, not for the
/// status file, which is rewritten constantly (under the State lock) and regenerated anyway.
pub(crate) fn write_atomic(path: &Path, body: impl AsRef<[u8]>, durable: bool) -> bool {
    use std::io::Write;
    let tmp = tmp_path(path);
    let written = open_private(&tmp).and_then(|mut f| {
        f.write_all(body.as_ref())?;
        if durable { f.sync_all() } else { Ok(()) }
    });
    if written.is_ok() && std::fs::rename(&tmp, path).is_ok() {
        return true;
    }
    let _ = std::fs::remove_file(&tmp); // no temp litter next to the file on a failed write
    false
}

/// Temp file name for `write_atomic`: next to the target, with our pid in it. The
/// single-instance guard isn't guaranteed (AGENTS.md), so two instances writing the same
/// file must not race on one shared name and publish interleaved bytes.
fn tmp_path(path: &Path) -> PathBuf {
    path.with_extension(format!("tmp.{}", std::process::id()))
}

/// Owner-only file: settings and the widget's status file are nobody else's business.
/// The temp file is created exclusively (remove + `create_new`, like the KWin raise
/// script): plain create+truncate would follow a symlink planted at the temp name and
/// write through it. `fs.protected_symlinks` usually blocks that in a real runtime dir,
/// but don't rely on it.
fn open_private(path: &Path) -> std::io::Result<std::fs::File> {
    #[cfg(unix)]
    use std::os::unix::fs::OpenOptionsExt;
    let _ = std::fs::remove_file(path);
    let mut o = std::fs::OpenOptions::new();
    o.write(true).create_new(true);
    #[cfg(unix)]
    o.mode(0o600);
    o.open(path)
}

#[cfg(target_os = "linux")]
fn current_dpi(st: &State) -> Option<u32> {
    st.mouse.ok()?.profile_for(st.hid_profile)?.dpi_at(st.dpi_stage).map(|r| r.dpi)
}

#[cfg(not(target_os = "linux"))]
fn current_dpi(_: &State) -> Option<u32> {
    None
}

// ---------------------------------------------------------------- widgets

fn card<R>(ui: &mut Ui, p: &Palette, title: &str, add: impl FnOnce(&mut Ui) -> R) -> R {
    Frame::new()
        .fill(p.surface)
        .stroke(Stroke::new(1.0, p.border))
        .corner_radius(16)
        .inner_margin(20)
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            if !title.is_empty() {
                ui.label(RichText::new(title.to_uppercase()).font(bold(12.0)).color(p.sub));
                ui.add_space(2.0);
            }
            add(ui)
        })
        .inner
}

fn header(ui: &mut Ui, p: &Palette, title: &str, sub: &str) {
    ui.label(RichText::new(title).font(bold(28.0)));
    if !sub.is_empty() {
        ui.label(RichText::new(sub).color(p.sub));
    }
    ui.add_space(6.0);
}

fn missing(ui: &mut Ui, p: &Palette, what: &str, why: &str, help: &[&str]) {
    card(ui, p, "", |ui| {
        ui.label(RichText::new(what).font(bold(17.0)));
        ui.label(RichText::new(why).color(p.sub));
        for h in help {
            ui.add_space(4.0);
            ui.label(RichText::new(*h).monospace().color(p.text));
        }
    });
}

/// /etc/os-release, "" when there is none (Windows, macOS).
fn os_release() -> String {
    std::fs::read_to_string("/etc/os-release").unwrap_or_default()
}

/// How to get HeadsetControl on this system. Only commands that are known to work; the
/// project's own downloads (.deb, .rpm, AppImage, installers) cover the rest.
fn headsetcontrol_help(os_release: &str) -> Vec<&'static str> {
    const DOWNLOAD: &str = "  Downloads for every system: github.com/Sapd/HeadsetControl/releases";
    let field = |k: &str| os_release.lines().find_map(|l| l.strip_prefix(k)).unwrap_or("").trim_matches('"').to_ascii_lowercase();
    // ID first, then what it is based on ("ubuntu debian"), nearest first
    let ids = format!("{} {}", field("ID="), field("ID_LIKE="));
    let command: &[&str] = ids
        .split_whitespace()
        .find_map(|id| {
            Some(match id {
                "arch" | "cachyos" | "manjaro" | "endeavouros" => &["  sudo pacman -S headsetcontrol"][..],
                "ubuntu" => &["  sudo add-apt-repository ppa:sapd/headsetcontrol", "  sudo apt install headsetcontrol"],
                "debian" => &["  Get the .deb below, then: sudo apt install ./headsetcontrol*.deb"],
                "fedora" => &["  sudo dnf copr enable thesapd/headsetcontrol", "  sudo dnf install headsetcontrol"],
                "suse" | "opensuse" => &["  Get the .rpm or the AppImage below"],
                "nixos" => &["  Add pkgs.headsetcontrol to environment.systemPackages and services.udev.packages"],
                "gentoo" => &["  sudo emerge -a headsetcontrol"],
                "altlinux" => &["  sudo apt-get install headsetcontrol"],
                "chimera" => &["  doas apk add headsetcontrol"],
                "guix" => &["  guix install headsetcontrol"],
                _ => return None,
            })
        })
        .unwrap_or_default();
    command.iter().copied().chain([DOWNLOAD]).collect()
}

fn loading(ui: &mut Ui, p: &Palette) {
    ui.horizontal(|ui| {
        ui.spinner();
        ui.label(RichText::new("Looking for the device…").color(p.sub));
    });
}

/// iOS-style switch.
fn toggle(ui: &mut Ui, p: &Palette, on: &mut bool, label: &str, hint: &str) -> bool {
    let mut changed = false;
    ui.horizontal(|ui| {
        let size = vec2(42.0, 24.0);
        let (rect, resp) = ui.allocate_exact_size(size, Sense::click());
        if resp.on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
            *on = !*on;
            changed = true;
        }
        let t = ui.ctx().animate_bool(ui.scope_id().with(label), *on);
        let fill = if *on { p.accent } else { p.surface2 };
        ui.painter().rect(rect, 12.0, fill, Stroke::new(1.0, p.border), egui::StrokeKind::Inside);
        let x = egui::lerp(rect.left() + 12.0..=rect.right() - 12.0, t);
        ui.painter().circle_filled(Pos2::new(x, rect.center().y), 9.0, Color32::WHITE);
        ui.vertical(|ui| {
            ui.spacing_mut().item_spacing.y = 0.0;
            ui.label(label);
            if !hint.is_empty() {
                ui.label(RichText::new(hint).small().color(p.sub));
            }
        });
    });
    changed
}

/// Scope both egui's number editor and our pending arrow/drag value to
/// the device and control. A replacement can appear in the very next frame.
fn device_slider(
    ui: &mut Ui, device: &str, control: &str, current: u32,
    range: std::ops::RangeInclusive<u32>, fmt: impl Fn(u32) -> String,
) -> Option<u32> {
    ui.push_id((device, control), |ui| live_slider(ui, control, current, range, fmt)).inner
}

/// Slider that only reports a value when the user lets go, so devices
/// aren't spammed with every intermediate value while dragging. Clamping is
/// left to edits only, so an out-of-range current value (e.g. from a hand-
/// edited settings.json) fills the slider without counting as a user change
/// and sending anything to the device. Keyboard steps (a held arrow key fires
/// one per repeat) are debounced: only the value KEY_SETTLE after the last
/// step is reported, so a held key sends one value, not dozens. A number typed into the box
/// counts once, when the user presses Enter or leaves it, and means what the label says
/// (`typed_value`).
fn live_slider(ui: &mut Ui, id: &str, current: u32, range: std::ops::RangeInclusive<u32>, fmt: impl Fn(u32) -> String) -> Option<u32> {
    const KEY_SETTLE: f64 = 0.4; // seconds
    let id = ui.scope_id().with(id);
    let due_id = id.with("due");
    // a stored edit outside the range (the device changed meanwhile) is stale: drop it, so it
    // can never index past a shorter DPI list or be sent to the new device
    let stored = ui.data(|d| d.get_temp::<u32>(id));
    let due_now = ui.data(|d| d.get_temp::<f64>(due_id));
    let seen_id = id.with("seen");
    let frame = ui.ctx().cumulative_frame_nr();
    let last_frame = ui.data(|d| d.get_temp::<u64>(seen_id));
    // a slow frame (artwork retry) is still this slider: keep the pending edit.
    // drop it only when this slider skipped a frame (page, mouse, or profile gone)
    let skipped = last_frame.is_some_and(|f| frame > f + 1);
    if stored.is_some_and(|x| !range.contains(&x)) || (due_now.is_some() && skipped) {
        ui.data_mut(|d| {
            d.remove::<u32>(id);
            d.remove::<f64>(due_id);
        });
    }
    ui.data_mut(|d| d.insert_temp(seen_id, frame));
    let stored = ui.data(|d| d.get_temp::<u32>(id));
    let mut v = stored.filter(|x| range.contains(x)).unwrap_or(current);
    let before = v;
    let r = ui.add(
        Slider::new(&mut v, range.clone())
            .clamping(egui::SliderClamping::Edits)
            .update_while_editing(false)
            .custom_formatter(|n, _| fmt(n as u32))
            .custom_parser(|text| typed_value(text, before, range.clone(), &fmt).map(f64::from)),
    );
    let now = ui.input(|i| i.time);
    let due = ui.data(|d| d.get_temp::<f64>(due_id));
    // a held key may repeat slower than KEY_SETTLE (KDE waits 600 ms before the first repeat),
    // so the settle only starts once the arrow keys are up
    use egui::Key::{ArrowDown, ArrowLeft, ArrowRight, ArrowUp};
    let held = ui.input(|i| [ArrowLeft, ArrowRight, ArrowUp, ArrowDown].iter().any(|k| i.key_down(*k)));
    if r.drag_stopped() || due.is_some_and(|t| now >= t && !held && !r.changed() && !r.dragged()) {
        ui.data_mut(|d| {
            d.remove::<u32>(id);
            d.remove::<f64>(due_id);
        });
        return Some(v);
    }
    if r.changed() && !r.dragged() && !held {
        // typed Enter / leaving the box: send now. A page change would otherwise
        // drop the 0.4 s settle because the slider is no longer drawn.
        ui.data_mut(|d| {
            d.remove::<u32>(id);
            d.remove::<f64>(due_id);
        });
        return Some(v);
    }
    if r.changed() && !r.dragged() {
        ui.data_mut(|d| {
            d.insert_temp(id, v);
            d.insert_temp(due_id, now + KEY_SETTLE);
        });
    } else if r.dragged() {
        ui.data_mut(|d| d.insert_temp(id, v));
    } else if held && due.is_some() {
        // restart the settle from the last frame the key was down
        ui.data_mut(|d| d.insert_temp(due_id, now + KEY_SETTLE));
    } else if due.is_none() && stored.is_some() {
        // a drag whose end never reached us (the device vanished under it): forget it, or the
        // slider would show that position instead of the device's value from now on
        ui.data_mut(|d| d.remove::<u32>(id));
        ui.ctx().request_repaint();
    }
    // last frame of this page: send a pending arrow edit now. A device or profile
    // change skips this slider's frames, so the pending edit is dropped.
    if slider_flush(ui)
        && let Some(pending) = ui.data(|d| d.get_temp::<u32>(id)).filter(|x| range.contains(x))
    {
        ui.data_mut(|d| {
            d.remove::<u32>(id);
            d.remove::<f64>(due_id);
        });
        return Some(pending);
    }
    if ui.data(|d| d.get_temp::<f64>(due_id)).is_some() {
        // keep frames coming while a keyboard edit is pending, so it settles without new input
        ui.ctx().request_repaint_after(Duration::from_millis(100));
    }
    None
}

fn slider_flush_id() -> egui::Id {
    egui::Id::unique("live_slider_flush")
}

fn slider_flush(ui: &Ui) -> bool {
    ui.ctx().data(|d| d.get_temp::<bool>(slider_flush_id())).unwrap_or(false)
}

fn set_slider_flush(ctx: &egui::Context, on: bool) {
    ctx.data_mut(|d| d.insert_temp(slider_flush_id(), on));
}

/// The first number in a label or in typed text, e.g. 1600 in "1600 DPI". A comma counts as
/// the decimal point. A minus counts only in front of everything else ("-10", not "DPI-800").
fn first_number(text: &str) -> Option<f64> {
    let text = text.trim_start();
    let mut start = text.find(|c: char| c.is_ascii_digit())?;
    if text[..start].ends_with(['.', ',']) {
        start -= 1; // ".5"
    }
    let sign = if &text[..start] == "-" { -1.0 } else { 1.0 };
    let rest = &text[start..];
    let end = rest.find(|c: char| !c.is_ascii_digit() && c != '.' && c != ',').unwrap_or(rest.len());
    rest[..end].trim_end_matches(['.', ',']).replace(',', ".").parse::<f64>().ok().map(|n| sign * n)
}

/// What a text typed into a slider's number box means. The slider's own number is often not
/// the one on the label (a position in the DPI list, a step out of 128), so egui's parser
/// would turn "800" into the last DPI in the list. Pick the value whose label is closest to the
/// typed number instead; a label without a number ("off", "never") counts as 0 and can be
/// typed as a word. None = not something this slider can show.
fn typed_value(text: &str, current: u32, range: std::ops::RangeInclusive<u32>, fmt: &impl Fn(u32) -> String) -> Option<u32> {
    let text = text.trim();
    let same = |n: u32| fmt(n).eq_ignore_ascii_case(text);
    if same(current) {
        return Some(current); // opened and left unchanged
    }
    // a device may report a huge maximum; never walk more than about 100,000 labels
    let step = (range.end().saturating_sub(*range.start()) / 100_000 + 1) as usize;
    let Some(x) = first_number(text) else { return range.step_by(step).find(|n| same(*n)) };
    // an exact match on the current label wins, checked on the RAW typed number (several
    // steps can share a label, "15%"): the clamp below could move a valid typed number
    // off the label the current value still has (the walked labels can stop one step
    // short of a huge max)
    if x > 0.0
        && range.contains(&current)
        && (first_number(&fmt(current)).unwrap_or(0.0) - x).abs() == 0.0
    {
        return Some(current); // stay on ours
    }
    // Clamp the typed number into the label range first. A number past every label
    // (a long paste, or one so big it parses to inf) must pick the nearest extreme
    // label; without the clamp every |label - x| saturates to the same huge value,
    // the offsets all tie, and min_by returns the FIRST step — the minimum, which
    // is then sent to the device (lowest DPI, or brightness 0 = a black LCD).
    let mut lo = f64::INFINITY;
    let mut hi = f64::NEG_INFINITY;
    for n in range.clone().step_by(step) {
        let l = first_number(&fmt(n)).unwrap_or(0.0);
        lo = lo.min(l);
        hi = hi.max(l);
    }
    let x = x.clamp(lo, hi);
    let off = |n: u32| (first_number(&fmt(n)).unwrap_or(0.0) - x).abs();
    range.step_by(step).min_by(|a, b| off(*a).total_cmp(&off(*b)))
}

/// The LCD rotation slider. Every change it reports is uploaded to the cooler, so a typed
/// angle counts once it is finished, not at every digit.
fn rotation_slider(ui: &mut Ui, a: &mut f32) -> egui::Response {
    ui.add(Slider::new(a, -180.0..=180.0).step_by(15.0).suffix("°").clamping(egui::SliderClamping::Edits).update_while_editing(false))
}

/// The rotation slider's drag-temp id, and the cleanup that runs when the controls are
/// disabled. The slider lives in the `add_enabled_ui` child scope, whose id egui derives as
/// `parent.with("child")` — so this must be called INSIDE that closure: the outer ui's
/// `scope_id().with("angle")` is a different key that the slider never writes. While
/// disabled (no image, or an upload running) a drag cut short would leave its temp behind
/// and the slider would keep showing an angle the LCD never took; drop the temp and the
/// preview draft instead, so the slider falls back to the angle the LCD actually has.
fn angle_temp_id(ui: &mut Ui, enabled: bool, draft: &mut Option<f32>) -> egui::Id {
    let id = ui.scope_id().with("angle");
    if !enabled {
        ui.data_mut(|d| d.remove::<f32>(id));
        *draft = None;
    }
    id
}

fn pill(ui: &mut Ui, text: &str, fill: Color32, fg: Color32) {
    Frame::new().fill(fill).corner_radius(20).inner_margin(egui::Margin::symmetric(12, 5)).show(ui, |ui| {
        ui.label(RichText::new(text).font(bold(13.5)).color(fg));
    });
}

/// One device on the Overview: status dot + title, an "Open" link to its page, then `add`.
/// Returns true when "Open" was clicked. Shared so new devices (e.g. more headsets) are one call.
fn device_card(ui: &mut Ui, p: &Palette, title: &str, status: Color32, add: impl FnOnce(&mut Ui)) -> bool {
    let mut open = false;
    card(ui, p, "", |ui| {
        ui.horizontal(|ui| {
            let (dot, _) = ui.allocate_exact_size(vec2(10.0, 10.0), Sense::hover());
            ui.painter().circle_filled(dot.center(), 4.5, status);
            ui.label(RichText::new(title).font(bold(16.0)));
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                open = ui.add(egui::Button::new(RichText::new("Open ›").color(p.accent)).frame(false)).on_hover_cursor(egui::CursorIcon::PointingHand).clicked();
            });
        });
        ui.add_space(6.0);
        ui.vertical(add); // the columns around it would stretch a wrapped name to the full width
    });
    open
}

/// A ring gauge: a 270° track, an arc filled to `frac` (0..=1, None = unknown, no arc),
/// the value big in the middle and a small label under it.
fn gauge(ui: &mut Ui, p: &Palette, frac: Option<f32>, value: &str, label: &str, sub: &str, color: Color32) {
    ui.vertical_centered(|ui| {
        let side = ui.available_width().clamp(90.0, 150.0);
        let (rect, _) = ui.allocate_exact_size(Vec2::splat(side), Sense::hover());
        let width = (side * 0.075).max(6.0);
        let r = side / 2.0 - width;
        let painter = ui.painter();
        painter.add(egui::Shape::line(gauge_arc(rect.center(), r, 1.0), Stroke::new(width, p.surface2)));
        if let Some(f) = frac.map(|f| f.clamp(0.0, 1.0)).filter(|&f| f > 0.0) {
            let pts = gauge_arc(rect.center(), r, f);
            // round caps
            for end in [pts[0], pts[pts.len() - 1]] {
                painter.circle_filled(end, width / 2.0, color);
            }
            painter.add(egui::Shape::line(pts, Stroke::new(width, color)));
        }
        painter.text(rect.center(), Align2::CENTER_CENTER, value, bold(side * 0.22), color);
        painter.text(rect.center() + vec2(0.0, side * 0.2), Align2::CENTER_CENTER, label.to_uppercase(), bold(11.0), p.sub);
        if !sub.is_empty() {
            ui.label(RichText::new(sub).small().color(p.sub));
        }
    });
}

/// Points along the gauge's 270° arc (opening at the bottom), from its start to `frac` of the way.
fn gauge_arc(c: Pos2, r: f32, frac: f32) -> Vec<Pos2> {
    let (start, sweep) = (0.75 * std::f32::consts::PI, 1.5 * std::f32::consts::PI * frac);
    let n = ((64.0 * frac).ceil() as usize).max(2);
    (0..=n).map(|i| {
        let a = start + sweep * i as f32 / n as f32;
        c + r * vec2(a.cos(), a.sin())
    }).collect()
}

/// How many cards fit side by side at `min` px each (at least 1, at most `max`).
fn fit_columns(width: f32, min: f32, max: usize) -> usize {
    ((width / min) as usize).clamp(1, max)
}

/// Where a temperature sits between `lo` and `hi`, for a gauge.
fn temp_frac(t: f32, lo: f32, hi: f32) -> f32 {
    ((t - lo) / (hi - lo)).clamp(0.0, 1.0)
}

/// A big live number with a small label beside it.
fn big_number(ui: &mut Ui, p: &Palette, value: &str, label: &str, color: Color32) {
    ui.horizontal(|ui| {
        ui.label(RichText::new(value).font(bold(40.0)).color(color));
        if !label.is_empty() {
            ui.label(RichText::new(label.to_uppercase()).font(bold(12.0)).color(p.sub));
        }
    });
}

fn temp_color(p: &Palette, t: f32, warm: f32, hot: f32) -> Color32 {
    if t >= hot { p.bad } else if t >= warm { p.warn } else { p.good }
}

fn mic_status(live: bool, pending: Option<bool>) -> &'static str {
    match pending {
        Some(false) => "Muting…",
        Some(true) => "Unmuting…",
        None if live => "Live",
        None => "Muted",
    }
}

/// (big value, small note, level) for a headset battery reading.
/// "Mic muted" when the HS80 boom read is known-up. Unmuted and unknown stay blank.
fn mic_muted_label(ui: &mut Ui, p: &Palette, muted: Option<bool>) {
    if muted == Some(true) {
        ui.label(RichText::new("Mic muted").small().color(p.bad));
    }
}

fn battery_text(b: &audio::Battery) -> (String, String, Option<u8>) {
    match *b {
        audio::Battery::Level(n) => (format!("{n}%"), "on battery".into(), Some(n)),
        audio::Battery::Charging(n) => (n.map_or("⚡".into(), |n| format!("{n}%")), "charging".into(), n),
        audio::Battery::Off => ("off".into(), "turned off or out of range".into(), None),
        audio::Battery::Unknown => ("unknown".into(), "no level reported".into(), None),
        audio::Battery::Absent => ("–".into(), "no battery to report".into(), None),
    }
}

fn battery_color(p: &Palette, level: Option<u8>) -> Color32 {
    match level {
        Some(n) if n <= 15 => p.bad,
        Some(n) if n <= 35 => p.warn,
        Some(_) => p.good,
        None => p.sub,
    }
}

// --------------------------------------------------------------------- app

#[derive(Clone, Copy, PartialEq, Debug)]
enum Page {
    Overview,
    Cooler,
    Mouse,
    Keyboard,
    Headset,
    Mic,
    Settings,
}

struct App {
    st: Shared,
    w: Workers,
    repaint: workers::Context,
    page: Page,
    /// applied after the current page is drawn, so a slider can commit on lost focus
    pending_page: Option<Page>,
    saved: Settings,
    /// a settings save already failed and the user has been told; stay quiet until one works again
    save_failed: bool,
    theme: String,
    logo: TextureHandle,
    tray: Option<Tray>,
    tray_rx: Receiver<TrayMsg>,
    diagram: Option<(String, Option<diagram::Diagram>)>, // (model, artwork)
    /// a gresource timeout is retried after this, instead of caching "no picture"
    diagram_retry_at: Option<Instant>,
    /// timeouts in a row for the current mouse model; after three, stop until the window reopens
    diagram_timeouts: u8,
    /// true after those timeouts, so the page does not claim Piper is missing
    diagram_gave_up: bool,
    /// model those timeout counts belong to; `diagram` is cleared on a timeout, so it
    /// cannot be the only record of which mouse the retries were for
    diagram_attempt_model: Option<String>,
    selected: Option<usize>,
    /// A recording belongs to one mouse, profile and button.
    capture: Option<egui::Id>,
    preview: Option<(PathBuf, f32, Option<TextureHandle>)>,
    /// decoded + downscaled once per file version (path + mtime); only the rotation re-runs
    /// when the angle changes
    preview_base: Option<(PathBuf, Option<std::time::SystemTime>, Option<image::RgbaImage>)>,
    draft_angle: Option<f32>,
    pick: bool,
    screenshot: Option<(PathBuf, Instant)>,
    /// an equalizer slider being dragged: saved when let go
    #[cfg(target_os = "linux")]
    eq_draft: Option<sound::Gains>,
    /// the name field next to the presets
    #[cfg(target_os = "linux")]
    eq_name: String,
    /// read from the autostart folder when the Settings page opens
    #[cfg(target_os = "linux")]
    autostart: Option<bool>,
    /// holds the single-instance flock for as long as the app runs (never read, only kept)
    #[cfg(unix)]
    _instance_lock: Option<std::fs::File>,
}

impl App {
    fn new(
        ctx: &egui::Context,
        page: Page,
        screenshot: Option<PathBuf>,
        #[cfg(unix)] instance: Option<(std::os::unix::net::UnixListener, Option<std::fs::File>)>,
    ) -> Self {
        setup_fonts(ctx);
        let settings = Settings::load();
        theme::apply(ctx, &theme::by_name(&settings.theme));
        // State::new seeds the confirmed headset values from Settings once, at startup
        let st = Arc::new(Mutex::new(State::new(settings.clone())));
        let repaint = workers::Context::default();
        repaint.set(ctx);
        let w = workers::spawn(st.clone(), repaint.clone());
        let (tx, tray_rx) = channel();
        #[cfg(unix)]
        let instance_lock = instance.and_then(|(l, lock)| {
            let (tx, ctx) = (tx.clone(), repaint.clone());
            std::thread::spawn(move || {
                for conn in l.incoming() {
                    instance_poke(&tx, &ctx, conn);
                }
            });
            lock
        });
        Self {
            // test runs stay out of the tray and the widget's status file
            tray: screenshot.is_none().then(|| Tray::new(&repaint, tx)).flatten(),
            st,
            w,
            repaint,
            page,
            pending_page: None,
            theme: settings.theme.clone(),
            saved: settings,
            save_failed: false,
            logo: load_logo(ctx),
            tray_rx,
            diagram: None,
            diagram_retry_at: None,
            diagram_timeouts: 0,
            diagram_gave_up: false,
            diagram_attempt_model: None,
            selected: None,
            capture: None,
            preview: None,
            preview_base: None,
            draft_angle: None,
            pick: false,
            screenshot: screenshot.map(|p| (p, Instant::now())),
            #[cfg(target_os = "linux")]
            eq_draft: None,
            #[cfg(target_os = "linux")]
            eq_name: String::new(),
            #[cfg(target_os = "linux")]
            autostart: None,
            #[cfg(unix)]
            _instance_lock: instance_lock,
        }
    }

    /// Point at a freshly opened window; its textures and fonts start empty.
    #[cfg(target_os = "linux")]
    fn attach(&mut self, ctx: &egui::Context) {
        setup_fonts(ctx);
        theme::apply(ctx, &theme::by_name(&self.theme));
        self.logo = load_logo(ctx);
        self.diagram = None;
        self.diagram_retry_at = None;
        self.diagram_timeouts = 0;
        self.diagram_gave_up = false;
        self.diagram_attempt_model = None;
        self.preview = None;
        self.preview_base = None;
        self.repaint.set(ctx);
        kwin_raise();
    }

    fn closes_to_tray(&self) -> bool {
        // read the setting first: the host check below must not run under the State lock
        let wanted = lock_state(&self.st).settings.close_to_tray;
        hide_in_tray(wanted, self.tray.is_some(), tray_host_running)
    }

    /// Handles a tray message; true means "show the window".
    fn on_tray(&mut self, msg: TrayMsg) -> bool {
        let t = self.tray.as_ref();
        let id = match msg {
            TrayMsg::Show => return true,
            TrayMsg::Menu(id) => Some(id),
        };
        if id.as_ref() == t.map(|t| t.bug.id()) {
            open_url(&bug_report_url(&lock_state(&self.st)));
        } else if id.as_ref() == t.map(|t| t.quit.id()) {
            // the window may be in the tray, where no frame runs to save worker-made
            // settings changes (a finished LCD upload): one last save before exiting —
            // but only on drift from our last saved copy, because a second instance (no
            // guaranteed exclusive access, Windows has no guard) may have saved meanwhile
            // and an unconditional save would revert its newer settings
            save_settings_if_changed(&self.st, &mut self.saved, &mut self.save_failed, &Settings::save, &Settings::load_quiet_path);
            std::process::exit(0);
        }
        id.as_ref() == t.map(|t| t.show.id())
    }

    /// The window is gone; keep the tray menu current until "Open Rig Hub".
    #[cfg(target_os = "linux")]
    fn wait_in_tray(&mut self) {
        self.repaint.set(&egui::Context::default());
        // closed while an equalizer slider was held: back to what is saved
        if self.eq_draft.take().is_some() {
            let _ = self.w.sound.send((String::new(), sound::Cmd::Refresh));
        }
        loop {
            if let Some(t) = &mut self.tray {
                t.refresh(&lock_state(&self.st));
            }
            // no frame runs while the window is in the tray, so persist worker-made settings
            // changes (e.g. a finished LCD upload) here too, not only at the end of a frame
            save_settings_if_changed(&self.st, &mut self.saved, &mut self.save_failed, &Settings::save, &Settings::load_quiet_path);
            if let Ok(msg) = self.tray_rx.recv_timeout(Duration::from_secs(1))
                && self.on_tray(msg)
            {
                return;
            }
        }
    }
}

/// Close to the tray only when the user wants it, our icon exists and something shows it right
/// now. `host` is asked last, so the D-Bus round trip only happens when it decides.
fn hide_in_tray(wanted: bool, tray: bool, host: impl FnOnce() -> bool) -> bool {
    wanted && tray && host()
}

/// Is a tray host (StatusNotifierWatcher) on the session bus? tray-icon's ksni backend builds
/// the icon even when nothing will show it — stock GNOME has no tray — so `tray.is_some()` alone
/// would hide the window into nothing: the app keeps running and holding the devices, with no
/// icon to reopen or quit it. No session bus means no tray either. zbus has no call timeout, so
/// the check runs on its own thread and a bus that doesn't answer within 2 s counts as no tray.
#[cfg(target_os = "linux")]
fn tray_host_running() -> bool {
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let found = zbus::block_on(async {
            let c = zbus::Connection::session().await.ok()?;
            let dbus = zbus::fdo::DBusProxy::new(&c).await.ok()?;
            dbus.name_has_owner("org.kde.StatusNotifierWatcher".try_into().ok()?).await.ok()
        });
        let _ = tx.send(found.unwrap_or(false));
    });
    rx.recv_timeout(Duration::from_secs(2)).unwrap_or(false)
}

/// Autostart can be quicker than the panel with the tray in it, so give that a moment.
#[cfg(target_os = "linux")]
fn wait_for_tray_host() -> bool {
    let start = Instant::now();
    while !tray_host_running() {
        if start.elapsed() > Duration::from_secs(30) {
            return false;
        }
        std::thread::sleep(Duration::from_secs(1));
    }
    true
}

/// Windows and macOS always have a tray (notification area, menu bar).
#[cfg(not(target_os = "linux"))]
fn tray_host_running() -> bool {
    true
}

/// Wayland ignores an app focusing its own window (winit's `focus_window` is a no-op there), so ask
/// KWin to do it with a one-off script. Off KDE the D-Bus calls fail and nothing happens.
#[cfg(target_os = "linux")]
fn kwin_raise() {
    use std::sync::atomic::{AtomicBool, Ordering};
    // both raisers would register the same script name, and KWin refuses the second
    static RAISING: AtomicBool = AtomicBool::new(false);
    if RAISING.swap(true, Ordering::SeqCst) {
        return;
    }
    std::thread::spawn(|| {
        raise();
        RAISING.store(false, Ordering::SeqCst);
    });

    fn raise() {
        use std::io::Write;
        use std::os::unix::fs::OpenOptionsExt;
        let Some(script) = private_dir().map(|d| d.join("rig-hub-raise.js")) else { return };
        let js = r#"for (const w of workspace.windowList()) if (w.resourceClass === "rig-hub") { w.minimized = false; workspace.activeWindow = w; }"#;
        // KWin runs whatever is in this file, so nobody else may be able to write it
        let _ = std::fs::remove_file(&script);
        let written = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&script)
            .and_then(|mut f| f.write_all(js.as_bytes()));
        if written.is_err() {
            return;
        }
        let kwin = |path: &str, method: &str, args: &[&str]| {
            let mut c = std::process::Command::new("dbus-send");
            c.args(["--session", "--print-reply", "--dest=org.kde.KWin", path, method]).args(args);
            audio::output_with_timeout(c, Duration::from_secs(2)).ok()
        };
        // a freshly opened window may not be mapped yet, so try again a bit later
        for wait in [250, 750] {
            std::thread::sleep(Duration::from_millis(wait));
            kwin("/Scripting", "org.kde.kwin.Scripting.unloadScript", &["string:rig-hub-raise"]);
            let Some(out) = kwin("/Scripting", "org.kde.kwin.Scripting.loadScript", &[&format!("string:{}", script.display()), "string:rig-hub-raise"]) else {
                return; // no dbus-send
            };
            // the reply ends with "int32 <script id>"
            if let Some(id) = String::from_utf8_lossy(&out.stdout).split_whitespace().last() {
                kwin(&format!("/Scripting/Script{id}"), "org.kde.kwin.Script.run", &[]);
            }
        }
        std::thread::sleep(Duration::from_millis(250)); // let the last run finish before unloading
        kwin("/Scripting", "org.kde.kwin.Scripting.unloadScript", &["string:rig-hub-raise"]);
    }
}

/// The KDE widget (`plasmoid/`) ships inside the binary, so updating Rig Hub updates the widget too.
/// Plasma loads the new version the next time the widget is added or Plasma restarts.
#[cfg(target_os = "linux")]
fn install_widget() {
    if !std::env::var("XDG_CURRENT_DESKTOP").unwrap_or_default().contains("KDE") {
        return;
    }
    let Some(dir) = dirs::data_dir().map(|d| d.join("plasma/plasmoids/com.susiee.righub")) else { return };
    for (file, body) in [
        ("metadata.json", include_str!("../plasmoid/metadata.json")),
        ("contents/ui/main.qml", include_str!("../plasmoid/contents/ui/main.qml")),
    ] {
        let path = dir.join(file);
        if std::fs::read_to_string(&path).ok().as_deref() != Some(body) {
            let _ = path.parent().map(std::fs::create_dir_all);
            write_atomic(&path, body, false);
        }
    }
}

fn load_logo(ctx: &egui::Context) -> TextureHandle {
    ctx.load_texture("logo", egui::ColorImage::from_rgba_unmultiplied([96, 96], &icon_rgba(96)), egui::TextureOptions::LINEAR)
}

/// One item from the single-instance listener: an accepted connection means "show the
/// window". An accept error (e.g. out of file descriptors) is not a show request — a
/// persistent error would otherwise busy-loop Show messages into the tray channel — so it
/// just waits a moment and stays quiet.
#[cfg(unix)]
fn instance_poke(tx: &Sender<TrayMsg>, ctx: &workers::Context, conn: std::io::Result<std::os::unix::net::UnixStream>) {
    match conn {
        Ok(_) => {
            let _ = tx.send(TrayMsg::Show);
            ctx.request_repaint();
        }
        Err(_) => std::thread::sleep(Duration::from_millis(100)),
    }
}

/// Lets one App outlive its window: Wayland can't hide a window, so closing to the tray destroys it.
#[cfg(target_os = "linux")]
struct Shell(std::rc::Rc<std::cell::RefCell<Option<App>>>);

#[cfg(target_os = "linux")]
impl eframe::App for Shell {
    fn logic(&mut self, ctx: &egui::Context, frame: &mut eframe::Frame) {
        self.0.borrow_mut().as_mut().unwrap().logic(ctx, frame);
    }

    fn ui(&mut self, ui: &mut Ui, frame: &mut eframe::Frame) {
        self.0.borrow_mut().as_mut().unwrap().ui(ui, frame);
    }
}

impl eframe::App for App {
    fn logic(&mut self, ctx: &egui::Context, _: &mut eframe::Frame) {
        while let Ok(msg) = self.tray_rx.try_recv() {
            if self.on_tray(msg) {
                ctx.send_viewport_cmd(egui::ViewportCommand::Visible(true));
                ctx.send_viewport_cmd(egui::ViewportCommand::Minimized(false));
                ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
                #[cfg(target_os = "linux")]
                kwin_raise();
            }
        }

        let st = lock_state(&self.st);
        if let Some(t) = &mut self.tray {
            t.refresh(&st);
        }
        drop(st);
        // Windows/macOS minimize to the tray, so ui() never runs and settings would sit
        // unsaved until the window is shown again
        #[cfg(not(target_os = "linux"))]
        save_settings_if_changed(&self.st, &mut self.saved, &mut self.save_failed, &Settings::save, &Settings::load_quiet_path);
        // on Linux the window really closes and main() keeps the tray going
        #[cfg(not(target_os = "linux"))]
        if ctx.input(|i| i.viewport().close_requested()) && self.closes_to_tray() {
            ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
            ctx.send_viewport_cmd(egui::ViewportCommand::Minimized(true));
        }

        if let Some((path, at)) = &self.screenshot {
            if at.elapsed() > Duration::from_secs(4) {
                let path = path.clone();
                self.screenshot = None;
                ctx.request_screenshot(move |img| {
                    let rgba: Vec<u8> = img.pixels().iter().flat_map(|c| c.to_srgba_unmultiplied()).collect();
                    match image::save_buffer(&path, &rgba, img.width() as u32, img.height() as u32, image::ColorType::Rgba8) {
                        Ok(()) => std::process::exit(0),
                        Err(e) => {
                            eprintln!("screenshot: {e}");
                            std::process::exit(1);
                        }
                    }
                });
            }
            ctx.request_repaint_after(Duration::from_millis(200));
        }
    }

    fn ui(&mut self, ui: &mut Ui, _: &mut eframe::Frame) {
        if std::mem::take(&mut self.pick) {
            self.pick_lcd_image();
        }
        let ctx = ui.ctx().clone();
        // decode the LCD preview and load the mouse artwork BEFORE taking the State lock:
        // a large image or the first mouse-page visit can take a second, and every worker
        // blocks on that lock while the frame runs
        self.preload_heavy();
        // lock through a clone: the guard must not borrow `self`, the panels below capture `&mut self`
        let st = self.st.clone();
        let mut st = lock_state(&st);
        if st.settings.theme != self.theme {
            self.theme = st.settings.theme.clone();
            theme::apply(&ctx, &theme::by_name(&self.theme));
        }
        let p = theme::by_name(&self.theme);

        egui::Panel::left("nav")
            .exact_size(224.0)
            .resizable(false)
            .frame(Frame::new().fill(p.surface).inner_margin(14).stroke(Stroke::new(1.0, p.border)))
            .show(ui, |ui| self.nav(ui, &p, &st));

        // nav click keeps this page for one more frame so sliders can commit; flush
        // pending arrow edits on that frame, before the page is gone
        set_slider_flush(&ctx, self.pending_page.is_some());

        egui::CentralPanel::default()
            .frame(Frame::new().fill(p.bg).inner_margin(egui::Margin { left: 28, right: 28, top: 24, bottom: 16 }))
            .show(ui, |ui| {
                egui::ScrollArea::vertical().auto_shrink(false).show(ui, |ui| match self.page {
                    Page::Overview => self.overview(ui, &p, &mut st),
                    Page::Cooler => self.cooler(ui, &p, &mut st),
                    #[cfg(target_os = "linux")]
                    Page::Mouse => self.mouse(ui, &p, &mut st),
                    #[cfg(not(target_os = "linux"))]
                    Page::Mouse => missing(ui, &p, "Linux only for now", "Mouse support uses libratbag, which is Linux-only.", &[]),
                    #[cfg(target_os = "linux")]
                    Page::Keyboard => self.keyboard(ui, &p, &mut st),
                    #[cfg(not(target_os = "linux"))]
                    Page::Keyboard => missing(ui, &p, "Linux only for now", "Reading and remapping keyboards is only built for Linux.", &[]),
                    Page::Headset => self.headset(ui, &p, &mut st),
                    Page::Mic => self.mic(ui, &p, &mut st),
                    Page::Settings => self.settings(ui, &p, &mut st),
                });
            });

        // an equalizer drag that lost its slider (headset gone, other page) never says it ended
        #[cfg(target_os = "linux")]
        if self.eq_draft.is_some() && !ctx.input(|i| i.pointer.any_down()) {
            self.eq_draft = None;
            let _ = self.w.sound.send((String::new(), sound::Cmd::Refresh));
        }

        toasts(&ctx, &p, &mut st);

        // Saved after the State lock is released: the durable save waits on the disk.
        drop(st);
        save_settings_if_changed(&self.st, &mut self.saved, &mut self.save_failed, &Settings::save, &Settings::load_quiet_path);
        set_slider_flush(&ctx, false);
        if let Some(page) = self.pending_page.take() {
            self.page = page;
            self.capture = None;
            // The desktop has its own autostart page, so look again.
            #[cfg(target_os = "linux")]
            {
                self.autostart = None;
            }
        }
    }
}

/// Persist settings when they drifted from the last saved copy. The workers change settings
/// (a finished LCD upload stores lcd_image/lcd_angle, a refused headset command reverts
/// sidetone/idle) and only a UI frame saves them — while the window sits in the tray no frame
/// runs, so the tray loop calls this too and Quit does a final save before exiting.
/// `save` does the write (`Settings::save` in the app, a temp path in tests) and says whether
/// it reached the disk.
fn save_settings_if_changed(
    st: &Shared,
    saved: &mut Settings,
    save_failed: &mut bool,
    save: &dyn Fn(&Settings) -> bool,
    load_disk: &dyn Fn() -> Option<Settings>,
) {
    let pending = {
        let s = lock_state(st);
        // A restart seeds reconnect writes from this file. Never turn a queued
        // slider edit into a confirmed value just because a frame ended.
        if s.settings == *saved && s.conf_sidetone == saved.sidetone && s.conf_idle == saved.idle_minutes {
            return;
        }
        let mut settings = s.settings.clone();
        settings.sidetone = s.conf_sidetone;
        settings.idle_minutes = s.conf_idle;
        (settings != *saved).then_some(settings)
    };
    let Some(settings) = pending else { return };
    // saved after releasing the State lock: the durable save waits on the disk.
    // When the on-disk file changed since our baseline (a hand edit, or a second
    // instance — the single-instance guard is best-effort), merge instead of
    // overwriting wholesale: start from the disk copy and let OUR changes win
    // conflicts, so a locally confirmed value (e.g. an LCD angle the device just
    // took) is not reverted by a stale disk value.
    let mut merged = settings.clone();
    if let Some(disk) = load_disk()
        && disk != *saved
    {
        merged = disk;
        merged.apply_changes(saved, &settings);
    }
    if save(&merged) {
        // External device edits stay on disk. They have not been applied to the hardware.
        merged.copy_headsets(&settings);
        merged.lcd_angle = settings.lcd_angle;
        merged.lcd_image.clone_from(&settings.lcd_image);
        *saved = merged;

        // Worker changes during I/O belong only in live state until the next save.
        let mut live = saved.clone();
        let mut state = lock_state(st);
        live.apply_changes(&settings, &state.settings);
        state.settings = live;
        *save_failed = false;
    } else if !std::mem::replace(save_failed, true) {
        // first failure only: plain one-time notice, no spam while the disk stays broken;
        // saved stays behind so the retry happens once the disk works again
        set_toast(&mut lock_state(st), "Settings couldn't be saved to disk. Is it full, or is the Rig Hub config folder read-only?", true);
    }
}

fn toasts(ctx: &egui::Context, p: &Palette, st: &mut State) {
    if st.toast.as_ref().is_some_and(|t| toast_expired(t, st.busy.is_some())) {
        st.toast = None;
    }
    if st.busy.is_none() && st.toast.is_none() {
        return;
    }
    egui::Area::new(egui::Id::unique("toast")).anchor(Align2::RIGHT_BOTTOM, vec2(-20.0, -20.0)).show(ctx, |ui| {
        Frame::new()
            .fill(p.surface2)
            .stroke(Stroke::new(1.0, p.border))
            .corner_radius(12)
            .inner_margin(egui::Margin::symmetric(16, 12))
            .shadow(egui::Shadow { offset: [0, 6], blur: 24, spread: 0, color: Color32::from_black_alpha(90) })
            .show(ui, |ui| {
                ui.set_max_width(420.0);
                if let Some(b) = st.busy {
                    ui.horizontal(|ui| {
                        ui.spinner();
                        ui.label(b);
                    });
                }
                if let Some(t) = &mut st.toast {
                    // a new Area runs this callback in an invisible sizing pass first: only a
                    // visible paint counts as displayed, and the first display starts the
                    // readable lifetime (a toast created while hidden to tray must not flash)
                    if ui.is_visible() && !t.shown {
                        t.shown = true;
                        t.at = Instant::now();
                    }
                    let (icon, c) = if t.error { ("⚠", p.bad) } else { ("✔", p.good) };
                    ui.horizontal(|ui| {
                        ui.label(RichText::new(icon).color(c));
                        ui.label(&t.text);
                    });
                }
            });
    });
    ctx.request_repaint_after(Duration::from_millis(500));
}

impl App {
    fn nav(&mut self, ui: &mut Ui, p: &Palette, st: &State) {
        ui.horizontal(|ui| {
            ui.add(egui::Image::new(&self.logo).fit_to_exact_size(vec2(36.0, 36.0)));
            ui.vertical(|ui| {
                ui.spacing_mut().item_spacing.y = 0.0;
                ui.label(RichText::new("Rig Hub").font(bold(19.0)));
                ui.label(RichText::new(VERSION).small().color(p.sub));
            });
        });
        ui.add_space(18.0);

        #[cfg(target_os = "linux")]
        let mouse_dot = dot(&st.mouse, p);
        #[cfg(not(target_os = "linux"))]
        let mouse_dot = p.sub.gamma_multiply(0.5);
        #[cfg(target_os = "linux")]
        let keyboard_dot = keyboard_dot(st, p);
        #[cfg(not(target_os = "linux"))]
        let keyboard_dot = mouse_dot;
        let items = [
            (Page::Overview, "🏠", "Overview", None),
            (Page::Cooler, "❄", "Cooler", Some(dot(&st.cooler, p))),
            (Page::Mouse, "🖱", "Mouse", Some(mouse_dot)),
            (Page::Keyboard, "⌨", "Keyboard", Some(keyboard_dot)),
            (Page::Headset, "🎧", "Headset", Some(dot(&st.headset, p))),
            (Page::Mic, "🎤", "Microphone", Some(dot(&st.mic, p))),
            (Page::Settings, "⚙", "Settings", None),
        ];
        for (page, icon, label, status) in items {
            if nav_item(ui, p, icon, label, self.page == page, status) {
                self.pending_page = Some(page);
            }
        }

        ui.with_layout(egui::Layout::bottom_up(egui::Align::Min), |ui| {
            if ui.add(egui::Button::new("🐞  Report a bug").min_size(vec2(ui.available_width(), 34.0))).clicked() {
                open_url(&bug_report_url(st));
            }
            if let Some(latest) = &st.update
                && ui.small_button(format!("⬆  Rig Hub {latest} is out")).on_hover_text("Opens the release page").clicked()
            {
                open_url(&format!("{REPO}/releases/latest"));
            }
            if let Some(h) = st.headset.ok() {
                let text = match h.battery {
                    audio::Battery::Level(n) => format!("🎧 {n}%"),
                    audio::Battery::Charging(_) => "🎧 charging".into(),
                    audio::Battery::Off => "🎧 off".into(),
                    audio::Battery::Unknown => "🎧 unknown".into(),
                    audio::Battery::Absent => "🎧 connected".into(),
                };
                ui.label(RichText::new(text).small().color(p.sub));
            }
        });
    }

    // ---------------------------------------------------------- overview

    /// The start page: one card per device with its live numbers; "Open" goes to its page.
    /// Read-only — every setting stays on the device pages.
    fn overview(&mut self, ui: &mut Ui, p: &Palette, st: &mut State) {
        header(ui, p, "Overview", "Your devices at a glance");
        // still looking (Dev::Loading at startup) is not the same as not found
        let not_found = |ui: &mut Ui, looking: bool, why: &str| {
            if looking {
                return loading(ui, p);
            }
            ui.label(RichText::new("Not found").font(bold(20.0)).color(p.sub));
            ui.label(RichText::new(why).small().color(p.sub));
        };
        let mut go = None;
        let n = fit_columns(ui.available_width(), 300.0, 2);
        ui.columns(n, |cols| {
            // cooler: temps come from hwmon, so they show even without the LCD
            let i = 0;
            let status = if st.liquid.is_some() { p.good } else { dot(&st.cooler, p) };
            if device_card(&mut cols[i], p, "Cooler", status, |ui| {
                ui.columns(2, |g| {
                    let liq = st.liquid.as_ref().and_then(|s| s.liquid_c);
                    gauge(&mut g[0], p, liq.map(|t| temp_frac(t, 20.0, 60.0)), &liq.map_or("–".into(), |t| format!("{t:.0}°")), "Liquid", "", liq.map_or(p.sub, |t| temp_color(p, t, 40.0, 50.0)));
                    let cpu = st.cpu_c;
                    gauge(&mut g[1], p, cpu.map(|t| temp_frac(t, 20.0, 100.0)), &cpu.map_or("–".into(), |t| format!("{t:.0}°")), "CPU", "", cpu.map_or(p.sub, |t| temp_color(p, t, 75.0, 90.0)));
                });
                if let Some(s) = &st.liquid {
                    let pct = |d: Option<f32>| d.map_or("–".into(), |d| format!("{d:.0}%"));
                    ui.label(RichText::new(format!("Pump {}  ·  Fans {}", pct(s.pump_pct), pct(s.fan_pct))).color(p.sub));
                }
            }) {
                go = Some(Page::Cooler);
            }

            // mouse
            let i = 1 % n;
            #[cfg(target_os = "linux")]
            let (mouse_looking, status, mouse) = (matches!(st.mouse, Dev::Loading), dot(&st.mouse, p), st.mouse.ok().map(|m| (m.name.clone(), m.profile_for(st.hid_profile).map(|p| p.index))));
            #[cfg(not(target_os = "linux"))]
            let (mouse_looking, status, mouse): (bool, Color32, Option<(String, Option<u32>)>) = (false, p.sub.gamma_multiply(0.5), None);
            if device_card(&mut cols[i], p, "Mouse", status, |ui| match mouse {
                Some((name, profile)) => {
                    big_number(ui, p, &current_dpi(st).map_or("–".into(), |d| d.to_string()), "DPI", p.accent);
                    let profile = profile.map_or(String::new(), |i| format!("  ·  profile {}", i + 1));
                    ui.label(RichText::new(format!("{name}{profile}")).color(p.sub));
                }
                None => {
                    #[cfg(target_os = "linux")]
                    let why = match &st.mouse {
                        Dev::Missing(w) => w.as_str(),
                        _ => "Needs ratbagd",
                    };
                    #[cfg(not(target_os = "linux"))]
                    let why = "Linux only for now";
                    not_found(ui, mouse_looking, why)
                }
            }) {
                go = Some(Page::Mouse);
            }

            // keyboard
            #[cfg(target_os = "linux")]
            if device_card(&mut cols[2 % n], p, "Keyboard", keyboard_dot(st, p), |ui| match &st.keyboards {
                Dev::Ok(all) if all.iter().any(|k| k.connected) => {
                    let on = || all.iter().filter(|k| k.connected);
                    match on().find_map(|k| k.battery(&st.batteries)) {
                        Some(b) => big_number(ui, p, &b.level, "battery", battery_color(p, b.level.trim_end_matches('%').parse().ok())),
                        None => _ = ui.label(RichText::new("Connected").font(bold(20.0)).color(p.good)),
                    }
                    for k in on() {
                        ui.label(RichText::new(format!("{}  ·  {}", k.name, k.link)).color(p.sub));
                    }
                }
                Dev::Loading => not_found(ui, true, ""),
                Dev::Missing(why) => not_found(ui, false, why),
                _ => not_found(ui, false, "No keyboard is plugged in"),
            }) {
                go = Some(Page::Keyboard);
            }

            // headset
            let i = 3 % n;
            if device_card(&mut cols[i], p, "Headset", dot(&st.headset, p), |ui| match st.headset.ok() {
                Some(h) => {
                    let (value, sub, level) = battery_text(&h.battery);
                    big_number(ui, p, &value, "battery", battery_color(p, level));
                    // the product name is long; wrap so "Mic muted" stays inside the card
                    ui.horizontal_wrapped(|ui| {
                        ui.label(RichText::new(format!("{}  ·  {sub}", h.name)).color(p.sub));
                        mic_muted_label(ui, p, h.mic_muted);
                    });
                }
                None => {
                    let why = match &st.headset {
                        Dev::Missing(w) => w.as_str(),
                        _ => "Needs HeadsetControl",
                    };
                    not_found(ui, matches!(st.headset, Dev::Loading), why)
                }
            }) {
                go = Some(Page::Headset);
            }

            // mic
            let i = 4 % n;
            if device_card(&mut cols[i], p, "Microphone", dot(&st.mic, p), |ui| match &st.mic {
                Dev::Ok(m) => match &m.gain {
                    Some(g) => {
                        let text = mic_status(g.on, st.mic_mute_pending);
                        let c = if st.mic_mute_pending.is_some() { p.accent } else if g.on { p.good } else { p.bad };
                        big_number(ui, p, text, "", c);
                        ui.label(RichText::new(format!("Gain {}%", percent(g.value, g.max))).color(p.sub));
                    }
                    // the mic is there, only its gain control can't be read
                    None => {
                        ui.label(RichText::new("Connected").font(bold(20.0)).color(p.good));
                        ui.label(RichText::new("Gain not readable").small().color(p.sub));
                    }
                },
                Dev::Loading => not_found(ui, true, ""),
                Dev::Missing(why) => not_found(ui, false, why),
            }) {
                go = Some(Page::Mic);
            }
        });
        if let Some(page) = go {
            self.pending_page = Some(page);
        }
    }

    // ------------------------------------------------------------ cooler

    fn cooler(&mut self, ui: &mut Ui, p: &Palette, st: &mut State) {
        let name = match &st.cooler {
            Dev::Ok(c) => c.name,
            Dev::Loading => return loading(ui, p),
            Dev::Missing(_) => "",
        };
        header(ui, p, "Cooler", name);

        // temps come from the kernel driver, so they show even when the LCD can't be opened
        let s = st.liquid.clone();
        // unreadable readings are "–", not a fake 0.0° / 0 rpm / 0%
        let dash = || "–".to_string();
        let no_driver = if cfg!(target_os = "linux") { "kernel driver not loaded" } else { "temperatures are Linux only" };
        let liq = s.as_ref().and_then(|s| s.liquid_c);
        let duty = |pct: Option<f32>, rpm: Option<u32>| match (&s, pct) {
            (None, _) => (None, dash(), no_driver.to_string()),
            (Some(_), pct) => (pct.map(|d| d / 100.0), pct.map_or_else(dash, |d| format!("{d:.0}%")), rpm.map_or("– rpm".into(), |r| format!("{r} rpm"))),
        };
        let (pump_f, pump_v, pump_s) = duty(s.as_ref().and_then(|s| s.pump_pct), s.as_ref().and_then(|s| s.pump_rpm));
        let (fan_f, fan_v, fan_s) = duty(s.as_ref().and_then(|s| s.fan_pct), s.as_ref().and_then(|s| s.fan_rpm));
        let gauges = [
            (liq.map(|t| temp_frac(t, 20.0, 60.0)), liq.map_or_else(dash, |t| format!("{t:.1}°")), "Liquid", if s.is_some() { "coolant" } else { no_driver }.to_string(), liq.map_or(p.sub, |t| temp_color(p, t, 40.0, 50.0))),
            (st.cpu_c.map(|t| temp_frac(t, 20.0, 100.0)), st.cpu_c.map_or_else(dash, |t| format!("{t:.0}°")), "CPU", if st.cpu_c.is_some() { "package" } else { "no sensor" }.to_string(), st.cpu_c.map_or(p.sub, |t| temp_color(p, t, 75.0, 90.0))),
            (pump_f, pump_v, "Pump", pump_s, p.accent),
            (fan_f, fan_v, "Fans", fan_s, p.accent),
        ];
        card(ui, p, "Live", |ui| {
            // four across when there is room, else two rows of two
            let n = if fit_columns(ui.available_width(), 130.0, 4) >= 4 { 4 } else { 2 };
            for row in gauges.chunks(n) {
                ui.columns(n, |cols| {
                    for (col, (frac, value, label, sub, color)) in cols.iter_mut().zip(row) {
                        gauge(col, p, *frac, value, label, sub, *color);
                    }
                });
            }
        });
        ui.add_space(4.0);

        // rotation and a new image read the confirmed angle, so wait for a queued upload first
        let uploading = st.lcd_pending;
        let mut queued = false;
        let c = match &mut st.cooler {
            Dev::Ok(c) => c,
            Dev::Missing(why) => return missing(ui, p, "LCD unavailable", why, &[]),
            Dev::Loading => return,
        };
        let settings = &mut st.settings;
        card(ui, p, "LCD screen", |ui| {
            ui.horizontal_top(|ui| {
                let side = 220.0;
                let (rect, _) = ui.allocate_exact_size(Vec2::splat(side), Sense::hover());
                self.lcd_preview(ui, p, rect, settings, s.as_ref().and_then(|s| s.liquid_c));
                ui.add_space(18.0);
                ui.vertical(|ui| {
                    ui.label(RichText::new("Show").color(p.sub));
                    ui.horizontal(|ui| {
                        if ui.selectable_label(settings.lcd_image.is_none(), "💧 Liquid temperature").clicked() {
                            // the worker clears the stored image once the LCD has switched
                            let _ = self.w.cooler.send(CoolerCmd::Liquid);
                        }
                        let label = match &settings.lcd_image {
                            Some(path) => format!("🖼 {}", path.file_name().unwrap_or_default().to_string_lossy()),
                            None => "🖼 Image or GIF…".into(),
                        };
                        ui.add_enabled_ui(!uploading, |ui| {
                            if ui.selectable_label(settings.lcd_image.is_some(), label).clicked() {
                                self.pick = true;
                            }
                            if settings.lcd_image.is_some() && ui.button("Change…").clicked() {
                                self.pick = true;
                            }
                        });
                    });
                    ui.add_space(8.0);

                    ui.label(RichText::new("Brightness").color(p.sub));
                    match c.brightness {
                        Some(b) => {
                            if let Some(v) = device_slider(ui, c.name, "brightness", b as u32, 0..=100, |v| format!("{v}%")) {
                                // the worker moves the slider once the cooler has taken the value
                                let _ = self.w.cooler.send(CoolerCmd::Brightness(v as u8));
                            }
                        }
                        None => {
                            ui.label(RichText::new("–").color(p.sub));
                        }
                    }
                    ui.add_space(8.0);

                    ui.label(RichText::new("Rotation").color(p.sub));
                    let rotation_enabled = settings.lcd_image.is_some() && !uploading;
                    ui.add_enabled_ui(rotation_enabled, |ui| {
                        let id = angle_temp_id(ui, rotation_enabled, &mut self.draft_angle);
                        let mut a = ui.data(|d| d.get_temp::<f32>(id)).unwrap_or(settings.lcd_angle);
                        let mut commit = None;
                        ui.horizontal(|ui| {
                            if ui.button("⟲ 90°").clicked() {
                                commit = Some(a - 90.0);
                            }
                            if ui.button("⟳ 90°").clicked() {
                                commit = Some(a + 90.0);
                            }
                            let r = rotation_slider(ui, &mut a);
                            if r.dragged() {
                                ui.data_mut(|d| d.insert_temp(id, a));
                            }
                            if r.drag_stopped() || (r.changed() && !r.dragged()) {
                                commit = Some(a);
                            }
                            // the preview follows the slider; the upload waits for release
                            self.draft_angle = r.dragged().then_some(a);
                        });
                        if let Some(a) = commit {
                            ui.data_mut(|d| d.remove::<f32>(id));
                            let angle = wrap_angle(a);
                            // the worker stores the angle once the LCD has taken the rotation
                            if let Some(path) = &settings.lcd_image {
                                queued = self.w.cooler.send(CoolerCmd::Show(path.clone(), angle)).is_ok();
                            }
                        }
                    });
                    if settings.lcd_image.is_none() {
                        ui.label(RichText::new("Rotation applies to images and GIFs.").small().color(p.sub));
                    }
                });
            });
        });
        // the State lock is held for the whole frame, so the worker can't clear this first
        if queued {
            st.lcd_pending = true;
        }
    }

    /// Decode the LCD preview image and the mouse artwork without holding the State lock
    /// (only the path / model come from it); `lcd_preview` and `mouse` then read the caches.
    fn preload_heavy(&mut self) {
        #[cfg(target_os = "linux")]
        if self.page == Page::Mouse {
            let model = lock_state(&self.st).mouse.ok().map(|m| m.model.clone());
            if let Some(model) = model
                && self.diagram.as_ref().is_none_or(|d| d.0 != model)
            {
                if artwork_attempt_changed(self.diagram_attempt_model.as_deref(), &model) {
                    self.diagram_timeouts = 0;
                    self.diagram_gave_up = false;
                    self.diagram_retry_at = None;
                    self.diagram_attempt_model = Some(model.clone());
                }
                if !self.diagram_gave_up && self.diagram_retry_at.is_none_or(|t| Instant::now() >= t) {
                    match diagram::piper_artwork(&model) {
                        diagram::Artwork::Svg(svg) => {
                            self.diagram = Some((model, diagram::Diagram::new(&svg)));
                            self.diagram_retry_at = None;
                            self.diagram_timeouts = 0;
                            self.diagram_gave_up = false;
                        }
                        diagram::Artwork::Missing => {
                            self.diagram = Some((model, None));
                            self.diagram_retry_at = None;
                            self.diagram_timeouts = 0;
                            self.diagram_gave_up = false;
                        }
                        diagram::Artwork::Timeout => {
                            self.diagram_timeouts = self.diagram_timeouts.saturating_add(1);
                            if artwork_timeouts_exhausted(self.diagram_timeouts) {
                                self.diagram = Some((model, None));
                                self.diagram_retry_at = None;
                                self.diagram_gave_up = true;
                            } else {
                                self.diagram = None;
                                self.diagram_retry_at = Some(Instant::now() + Duration::from_secs(2));
                            }
                        }
                    }
                }
            }
        }
        let Some(path) = lock_state(&self.st).settings.lcd_image.clone() else { return };
        // a file replaced or repaired at the same path counts as a new file
        let mtime = std::fs::metadata(&path).and_then(|m| m.modified()).ok();
        if self.preview_base.as_ref().is_some_and(|(pp, t, _)| pp == &path && *t == mtime) {
            return;
        }
        let img = preview_base(&path);
        self.preview_base = Some((path, mtime, img));
        self.preview = None;
    }

    fn pick_lcd_image(&mut self) {
        // `self.pick` is consumed on the next frame, after that frame's `uploading` gate was
        // read, so re-check under the lock: no second upload while one is pending, and no
        // dialog while the cooler is gone — and no re-arming forever either, or the dialog
        // would pop up on its own much later, when the cooler comes back
        let mut st = lock_state(&self.st);
        match pick_action(&st) {
            PickAction::NotConnected => {
                set_toast(&mut st, "Cooler is not connected; the image was not uploaded.", true);
                return;
            }
            PickAction::Wait => {
                drop(st);
                self.pick = true; // an upload is queued; open the dialog once it finishes
                return;
            }
            PickAction::Ready => {}
        }
        keep_error_toast(&mut st);
        drop(st);
        let path = rfd::FileDialog::new()
            .set_title("Pick an image or GIF for the cooler")
            .add_filter("Images and GIFs", &["png", "jpg", "jpeg", "gif", "webp", "bmp"])
            .pick_file();
        // the dialog blocked rendering: restart an error toast's timer so a failed upload
        // (set before or during the dialog) cannot expire unseen, on cancel or select
        let mut st = lock_state(&self.st);
        keep_error_toast(&mut st);
        drop(st);
        let Some(path) = path else {
            return;
        };
        if path.to_str().is_none() {
            set_toast(&mut lock_state(&self.st), "That file name isn't valid text, so settings couldn't store it.", true);
            return;
        }
        // picking a file (even the same one again) always reloads the preview
        self.preview_base = None;
        self.preview = None;
        // the worker stores the image once the upload has succeeded
        let mut st = lock_state(&self.st);
        match self.w.cooler.send(CoolerCmd::Show(path, st.settings.lcd_angle)) {
            Ok(()) => st.lcd_pending = true,
            Err(_) => {
                // the selection must not disappear silently when the cooler is unreachable
                st.lcd_pending = false;
                set_toast(&mut st, "Cooler is not connected; the image was not uploaded.", true);
            }
        }
    }

    /// Round preview of what the LCD will show.
    fn lcd_preview(&mut self, ui: &mut Ui, p: &Palette, rect: Rect, settings: &Settings, liquid: Option<f32>) {
        let painter = ui.painter();
        let (c, r) = (rect.center(), rect.width() / 2.0);
        painter.circle_filled(c, r, Color32::BLACK);
        match &settings.lcd_image {
            None => {
                let t = liquid.map_or("–".into(), |t| format!("{t:.0}°"));
                painter.text(c, Align2::CENTER_CENTER, t, bold(64.0), Color32::WHITE);
                painter.text(c + vec2(0.0, 48.0), Align2::CENTER_CENTER, "LIQUID", bold(13.0), Color32::from_gray(150));
            }
            Some(path) => {
                let angle = self.draft_angle.unwrap_or(settings.lcd_angle);
                // decoded in preload_heavy, outside the State lock; if the path changed
                // between the two locks (a worker stored a finished upload), decode here
                // once as a fallback — steady-state frames never decode under the lock
                if self.preview_base.as_ref().is_none_or(|(pp, _, _)| pp != path) {
                    let mtime = std::fs::metadata(path).and_then(|m| m.modified()).ok();
                    self.preview_base = Some((path.clone(), mtime, preview_base(path)));
                    self.preview = None;
                }
                if self.preview.as_ref().is_none_or(|(pp, a, _)| pp != path || *a != angle) {
                    let tex = self.preview_base.as_ref().unwrap().2.as_ref().map(|img| {
                        ui.ctx().load_texture("lcd", rotated(img, angle), egui::TextureOptions::LINEAR)
                    });
                    self.preview = Some((path.clone(), angle, tex));
                }
                match &self.preview.as_ref().unwrap().2 {
                    Some(tex) => {
                        painter.image(tex.id(), rect, Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0)), Color32::WHITE);
                        // mask the square corners down to the round screen
                        painter.circle_stroke(c, r * 1.21, Stroke::new(r * 0.42, p.surface));
                    }
                    None => {
                        painter.text(c, Align2::CENTER_CENTER, "can't open file", FontId::proportional(14.0), p.bad);
                    }
                }
            }
        }
        painter.circle_stroke(c, r, Stroke::new(3.0, p.border));
    }
}

/// Fold a rotation into the slider's [-180, 180]. `rem_euclid` alone maps +180
/// onto -180, so a clockwise step from 90° jumps the knob to the opposite end.
/// A positive input keeps +180. A non-finite angle (corrupt settings) is 0°.
/// What the image picker should do now: open the dialog, wait for a queued upload, or drop
/// the request because the cooler is gone (then it must NOT stay armed: the dialog would
/// pop up on its own much later when the cooler comes back).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum PickAction {
    Ready,
    Wait,
    NotConnected,
}

fn pick_action(st: &State) -> PickAction {
    if !matches!(st.cooler, Dev::Ok(_)) {
        PickAction::NotConnected
    } else if st.lcd_pending {
        PickAction::Wait
    } else {
        PickAction::Ready
    }
}

/// Restart an error toast's timer around the modal picker dialog, so a failed upload cannot
/// expire unseen while the dialog blocks rendering (whether it was set before or during it).
fn keep_error_toast(st: &mut State) {
    if let Some(t) = &mut st.toast
        && t.error
    {
        t.at = Instant::now();
    }
}

fn wrap_angle(a: f32) -> f32 {
    if !a.is_finite() {
        return 0.0;
    }
    let wrapped = (a + 180.0).rem_euclid(360.0) - 180.0;
    if wrapped == -180.0 && a > 0.0 { 180.0 } else { wrapped }
}

/// Percent for a mic slider label. u64 math: amixer's `Limits:` line can hold any u32, and
/// `v * 100` overflows u32 for a huge max (a panic in a debug build — while the UI holds the
/// State lock); the value sent to amixer is `v` itself, so only the label was at risk.
fn percent(v: u32, max: u32) -> u32 {
    u32::try_from(u64::from(v) * 100 / u64::from(max.max(1))).unwrap_or(u32::MAX)
}

/// Width of the battery bar. A level over 100 (some headsets report one) must
/// not paint past the track.
fn battery_fill_width(track: f32, level: u8) -> f32 {
    track * (level as f32 / 100.0).min(1.0)
}

/// Decode + downscale once per file; only the rotation below re-runs when the angle changes.
fn preview_base(path: &Path) -> Option<image::RgbaImage> {
    let img = kraken::center_square(&kraken::open_image(path).ok()?.into_rgba8());
    Some(image::imageops::resize(&img, 220, 220, image::imageops::FilterType::Triangle))
}

fn rotated(img: &image::RgbaImage, angle: f32) -> egui::ColorImage {
    // Same rule as the LCD upload: a non-finite angle is no rotation, and whole
    // turns wrap, so the preview matches what `kraken::prepared` sends.
    let angle = if angle.is_finite() { angle.rem_euclid(360.0) } else { 0.0 };
    let img = imageproc::geometric_transformations::rotate_about_center(
        img,
        angle.to_radians(),
        imageproc::geometric_transformations::Interpolation::Bilinear,
        imageproc::geometric_transformations::Border::Constant(image::Rgba([0, 0, 0, 255])),
    );
    egui::ColorImage::from_rgba_unmultiplied([220, 220], img.as_raw())
}

/// Status dot color for a device: found, missing, or still looking.
fn dot<T>(d: &Dev<T>, p: &Palette) -> Color32 {
    match d {
        Dev::Ok(_) => p.good,
        Dev::Missing(_) => p.sub.gamma_multiply(0.5),
        Dev::Loading => p.warn,
    }
}

fn nav_item(ui: &mut Ui, p: &Palette, icon: &str, label: &str, selected: bool, status: Option<Color32>) -> bool {
    let (rect, resp) = ui.allocate_exact_size(vec2(ui.available_width(), 40.0), Sense::click());
    let painter = ui.painter();
    let fill = if selected {
        p.accent.gamma_multiply(0.16)
    } else if resp.hovered() {
        p.surface2
    } else {
        Color32::TRANSPARENT
    };
    painter.rect_filled(rect, 10.0, fill);
    if selected {
        painter.rect_filled(Rect::from_min_size(rect.min + vec2(0.0, 10.0), vec2(3.0, 20.0)), 2.0, p.accent);
    }
    let color = if selected { p.text } else { p.sub };
    painter.text(rect.left_center() + vec2(16.0, 0.0), Align2::LEFT_CENTER, icon, FontId::proportional(17.0), if selected { p.accent } else { p.sub });
    painter.text(rect.left_center() + vec2(46.0, 0.0), Align2::LEFT_CENTER, label, if selected { bold(15.0) } else { FontId::proportional(15.0) }, color);
    if let Some(c) = status {
        painter.circle_filled(rect.right_center() - vec2(16.0, 0.0), 4.0, c);
    }
    resp.on_hover_cursor(egui::CursorIcon::PointingHand).clicked()
}

// ---------------------------------------------------------------- mouse

fn capture_target(model: &str, path: &str, profile: u32, button: u32) -> egui::Id {
    egui::Id::unique((model, path, profile, button))
}

#[cfg(target_os = "linux")]
fn remap_menu(target: egui::Id, menu: &str) -> egui::ComboBox<'_> {
    egui::ComboBox::from_id_salt((target, menu))
}

/// One profile pill in the picker. Clicking the already-shown profile still counts:
/// after a HID++ hardware switch, re-activating the shown profile is how ratbagd is
/// made to agree with it.
#[cfg(target_os = "linux")]
fn profile_pill(ui: &mut Ui, on: bool, index: u32) -> egui::Response {
    ui.selectable_label(on, format!("  {}  ", index + 1))
}

/// The "Use now" button for a DPI stage. The enclosing scope only senses hover, so the
/// click is on the button itself — return the button's response, never the scope's.
#[cfg(target_os = "linux")]
fn use_now_button(ui: &mut Ui, enabled: bool, disabled_hint: &str) -> egui::Response {
    let ir = ui.add_enabled_ui(enabled, |ui| ui.small_button("Use now"));
    if !enabled {
        let _ = ir.response.on_hover_text(disabled_hint);
    }
    ir.inner
}

/// What the button physically is, so people don't have to guess what "button 6" means.
#[cfg(target_os = "linux")]
fn button_name(model: &str, i: u32) -> String {
    const COMMON: &[&str] = &["Left click", "Right click", "Wheel click", "Back (thumb)", "Forward (thumb)"];
    const G502: &[&str] = &["Sniper (thumb)", "DPI down", "DPI up", "Below the wheel", "Wheel tilt right", "Wheel tilt left"];
    if let Some(n) = COMMON.get(i as usize) {
        return n.to_string();
    }
    if model.starts_with("usb:046d:c08b")
        && let Some(n) = G502.get(i as usize - COMMON.len())
    {
        return n.to_string();
    }
    format!("Extra button {}", i - 4)
}

/// Index into `allowed` for the DPI slider. An exact step wins even when the
/// list isn't sorted; a DPI above every step stays on the highest, not the lowest.
#[cfg(target_os = "linux")]
fn dpi_slider_index(allowed: &[u32], dpi: u32) -> usize {
    if let Some(i) = allowed.iter().position(|&d| d == dpi) {
        return i;
    }
    if let Some(i) = allowed.iter().position(|&d| d >= dpi) {
        return i;
    }
    // above every step: the highest value, not the last slot (the list may be unsorted)
    allowed
        .iter()
        .enumerate()
        .max_by_key(|&(_, &d)| d)
        .map(|(i, _)| i)
        .unwrap_or(0)
}

#[cfg(target_os = "linux")]
impl App {
    fn mouse(&mut self, ui: &mut Ui, p: &Palette, st: &mut State) {
        use mouse::{Action, KEY, MACRO};
        use workers::MouseCmd;

        let m = match &mut st.mouse {
            Dev::Ok(m) => m,
            Dev::Loading => return loading(ui, p),
            Dev::Missing(why) => {
                self.capture = None;
                header(ui, p, "Mouse", "");
                return missing(ui, p, "No mouse found", why, &[
                    "Rig Hub talks to mice through libratbag. Install it and start the daemon:",
                    "  sudo pacman -S libratbag      # Arch / CachyOS",
                    "  sudo apt install ratbagd      # Debian / Ubuntu",
                    "  sudo systemctl enable --now ratbagd",
                ]);
            }
        };
        header(ui, p, "Mouse", &m.name);

        // the artwork was loaded in preload_heavy, outside the State lock (gresource +
        // SVG parse can take a moment on the first mouse-page visit)

        // profile picker + live DPI. ratbagd's IsActive doesn't follow the mouse's own
        // profile button, so pick the profile the HID++ reading resolved to when there is one
        let stage = st.dpi_stage;
        let selected = m.profile_for(st.hid_profile).map(|p| p.index);
        let active_idx = m.active().map(|p| p.index);
        ui.horizontal(|ui| {
            ui.label(RichText::new("Profile").color(p.sub));
            for prof in &m.profiles {
                let on = Some(prof.index) == selected;
                if profile_pill(ui, on, prof.index).clicked() {
                    let _ = self.w.mouse.send(MouseCmd::Activate(m.model.clone(), prof.path.clone(), "Profile"));
                }
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let dpi = m.profile_for(st.hid_profile).and_then(|prof| prof.dpi_at(stage));
                if let Some(r) = dpi {
                    pill(ui, &format!("{} DPI", r.dpi), p.accent, theme::on(p.accent));
                    ui.label(RichText::new("now").color(p.sub));
                }
            });
        });
        ui.add_space(4.0);

        let model = m.model.clone();
        let Some(prof) = m.profiles.iter_mut().find(|p| Some(p.index) == selected) else {
            return missing(ui, p, "No active profile", "ratbagd reports no active profile.", &[]);
        };

        card(ui, p, "Buttons", |ui| {
            ui.label(RichText::new("Click a button on the mouse or its label to change what it does.").color(p.sub));
            ui.add_space(6.0);
            let art = self.diagram.as_mut().and_then(|d| d.1.as_mut());
            match art {
                Some(art) => {
                    let labels: Vec<(usize, String)> = prof.buttons.iter().map(|b| (b.index as usize, b.action.label())).collect();
                    ui.vertical_centered(|ui| {
                        if let Some(i) = art.show(ui, &labels, self.selected, p.accent, p.text, p.sub) {
                            self.selected = Some(i);
                            self.capture = None;
                        }
                    });
                }
                None => {
                    // no artwork (Piper not installed): plain list. A timeout leaves
                    // `diagram` empty so the next visit can retry, without the install hint.
                    egui::Grid::new("buttons").num_columns(2).spacing([24.0, 8.0]).show(ui, |ui| {
                        for b in &prof.buttons {
                            let sel = self.selected == Some(b.index as usize);
                            if ui.selectable_label(sel, button_name(&model, b.index)).clicked() {
                                self.selected = Some(b.index as usize);
                                self.capture = None;
                            }
                            ui.label(RichText::new(b.action.label()).color(p.sub));
                            ui.end_row();
                        }
                    });
                    if self.diagram.is_some() && !self.diagram_gave_up {
                        ui.label(RichText::new("Install Piper to get a picture of your mouse here.").small().color(p.sub));
                    }
                }
            }
        });

        let max_button = prof.buttons.iter().map(|b| b.index + 1).max().unwrap_or(11);
        let left_clicks = prof.buttons.iter().filter(|b| b.action == Action::Button(1)).count();
        if let Some(b) = self.selected.and_then(|i| prof.buttons.iter_mut().find(|b| b.index as usize == i)) {
            let mut set = None;
            let target = capture_target(&model, b.path.as_str(), prof.index, b.index);
            if self.capture.is_some_and(|id| id != target) {
                self.capture = None;
            }
            card(ui, p, &format!("{} · button {}", button_name(&model, b.index), b.index + 1), |ui| {
                if b.action == Action::Macro || b.types == [MACRO] {
                    ui.label("This button runs a macro. Macros can be edited in Piper for now.");
                    return;
                }
                if mouse::only_left_click(&b.action, left_clicks) {
                    // one misclick here would write a profile with no left click onto the mouse
                    ui.label("This is the only left click on this profile, so it can't be changed here. Set another button to \"Left click\" first.");
                    return;
                }
                ui.horizontal(|ui| {
                    ui.label(RichText::new("Does").color(p.sub));
                    remap_menu(target, "action").width(240.0).selected_text(b.action.label()).show_ui(ui, |ui| {
                        for a in Action::choices(&b.types, max_button) {
                            if ui.selectable_label(a == b.action, a.label()).clicked() {
                                set = Some(a);
                            }
                        }
                    });
                });
                if !b.types.contains(&KEY) {
                    return;
                }
                ui.add_space(4.0);
                ui.horizontal(|ui| {
                    ui.label(RichText::new("Or types").color(p.sub));
                    if self.capture.is_some() {
                        pill(ui, "Press a key…", p.accent, theme::on(p.accent));
                        if let Some(code) = ui.input(|i| keys::captured(&i.events)) {
                            set = Some(Action::Key(code));
                            self.capture = None;
                        }
                        if ui.button("Cancel").clicked() {
                            self.capture = None;
                        }
                    } else if ui.button("⌨ Record a key").clicked() {
                        self.capture = Some(target);
                    }
                    remap_menu(target, "special-keys").selected_text("Media & modifier keys").show_ui(ui, |ui| {
                        for (code, name) in keys::uncapturable() {
                            if ui.selectable_label(b.action == Action::Key(code), name).clicked() {
                                set = Some(Action::Key(code));
                            }
                        }
                    });
                });
            });
            if let Some(a) = set {
                // the worker applies the action once ratbagd has taken it
                let _ = self.w.mouse.send(MouseCmd::Action(model.clone(), b.path.clone(), a));
            }
        }

        card(ui, p, "DPI stages", |ui| {
            ui.label(RichText::new("Your mouse's DPI buttons step through these.").color(p.sub));
            ui.add_space(4.0);
            let n = prof.resolutions.len();
            let prof_index = prof.index;
            for (i, r) in prof.resolutions.iter_mut().enumerate() {
                let active = stage.map_or(r.active, |s| s as u32 == r.index);
                ui.horizontal(|ui| {
                    let (fill, fg) = if active { (p.accent, theme::on(p.accent)) } else { (p.surface2, p.sub) };
                    pill(ui, &format!("{}", i + 1), fill, fg);
                    let new = if r.allowed.len() > 1 {
                        let at = dpi_slider_index(&r.allowed, r.dpi) as u32;
                        let allowed = r.allowed.clone();
                        // live_slider's id is only for our pending edit. egui's number box
                        // keeps its text on the Slider widget id, so scope that to mouse +
                        // profile + stage: a typed 2500 must not follow a profile switch.
                        ui.push_id((model.as_str(), r.path.as_str(), prof_index, r.index), |ui| {
                            live_slider(ui, &format!("dpi-{}-{}-{i}", model, prof_index), at, 0..=allowed.len() as u32 - 1, move |n| format!("{} DPI", allowed[n as usize]))
                                .map(|n| r.allowed[n as usize])
                        })
                        .inner
                    } else {
                        ui.label(format!("{} DPI", r.dpi));
                        None
                    };
                    if let Some(dpi) = new.filter(|&d| d != r.dpi) {
                        // the worker applies the DPI once ratbagd has taken it
                        let _ = self.w.mouse.send(MouseCmd::Dpi(model.clone(), r.clone(), dpi));
                    }
                    if r.default {
                        ui.label(RichText::new("default").small().color(p.sub));
                    }
                    if !active {
                        // libratbag applies a resolution's active state only when its profile
                        // is ratbagd's active one; with the HID++-selected profile shown, the
                        // commit would still succeed but the stage would not change — so only
                        // offer "Use now" when both profiles agree
                        let enabled = active_idx == Some(prof.index);
                        if use_now_button(ui, enabled, "Activate this profile first (click its number in the picker) — a DPI stage can only be activated on the active profile.").clicked() {
                            let _ = self.w.mouse.send(MouseCmd::Activate(model.clone(), r.path.clone(), "Resolution"));
                        }
                    }
                });
            }
            if n == 0 {
                ui.label(RichText::new("This mouse reports no DPI stages.").color(p.sub));
            }
        });
    }
}

// ------------------------------------------------------------- keyboard

/// Grey, not green, while every keyboard seen so far is unplugged.
#[cfg(target_os = "linux")]
fn keyboard_dot(st: &State, p: &Palette) -> Color32 {
    match &st.keyboards {
        Dev::Ok(all) if !all.iter().any(|k| k.connected) => p.sub.gamma_multiply(0.5),
        d => dot(d, p),
    }
}

#[cfg(target_os = "linux")]
impl App {
    fn keyboard(&mut self, ui: &mut Ui, p: &Palette, st: &mut State) {
        use keyboard::KEYS;
        use workers::KeyboardCmd;

        header(ui, p, "Keyboard", "");
        card(ui, p, "Keyboards", |ui| match &st.keyboards {
            Dev::Loading => loading(ui, p),
            Dev::Missing(why) => {
                ui.label(RichText::new(why).color(p.sub));
            }
            Dev::Ok(all) => {
                for k in all {
                    ui.horizontal_wrapped(|ui| {
                        let (dot, _) = ui.allocate_exact_size(vec2(10.0, 10.0), Sense::hover());
                        ui.painter().circle_filled(dot.center(), 4.5, if k.connected { p.good } else { p.sub.gamma_multiply(0.5) });
                        ui.label(RichText::new(&k.name).font(bold(15.0)));
                        ui.label(RichText::new(if k.connected { k.link } else { "Not connected" }).color(p.sub));
                        if let Some(b) = k.battery(&st.batteries) {
                            ui.label(format!("🔋 {}{}", b.level, if b.charging { " ⚡" } else { "" }));
                        }
                    });
                }
            }
        });

        // shown without a keyboard too: undoing a change must never depend on us recognizing one
        card(ui, p, "Change keys", |ui| {
            let options = match &st.xkb {
                Dev::Loading => return loading(ui, p),
                Dev::Missing(why) => {
                    ui.label(RichText::new(why).color(p.sub));
                    return;
                }
                Dev::Ok(o) => o,
            };
            ui.label(RichText::new("Give a key another job. It works at once, on every keyboard, and stays after a restart.").color(p.sub));
            ui.add_space(6.0);
            egui::Grid::new("remaps").num_columns(2).spacing([24.0, 10.0]).show(ui, |ui| {
                for key in &KEYS {
                    let now = key.current(options);
                    ui.label(key.name);
                    ui.add_enabled_ui(key.outside(options).is_none(), |ui| {
                        egui::ComboBox::from_id_salt(key.name).width(250.0).height(480.0).truncate().selected_text(key.label(now)).show_ui(ui, |ui| {
                            for to in std::iter::once(None).chain(key.choices.iter().map(|c| Some(c.0))) {
                                if ui.selectable_label(now == to, key.label(to)).clicked() && now != to {
                                    let _ = self.w.keyboard.send(KeyboardCmd::Set(key, to));
                                }
                            }
                        });
                    });
                    ui.end_row();
                }
            });
            ui.add_space(6.0);
            let changed = options.iter().any(|o| keyboard::ours(o));
            if ui.add_enabled(changed, egui::Button::new("↺  Put every key back to normal")).clicked() {
                let _ = self.w.keyboard.send(KeyboardCmd::Reset);
            }
            // without a Caps Lock light (1 in 20 people) Rig Hub can't see that it was on
            if KEYS[0].current(options).is_some_and(keyboard::ours) {
                ui.label(RichText::new("Stuck in capitals? Put every key back to normal, then press Caps Lock.").small().color(p.sub));
            }
            ui.label(RichText::new("Letters, numbers, Enter and Space always stay as they are. Many games read the keys directly and ignore changes.\nKDE keeps these settings, so they work without Rig Hub too: System Settings › Keyboard › Key Bindings.").small().color(p.sub));
        });
    }
}

// -------------------------------------------------------------- headset

/// The ten band sliders plus Bass and Treble. Returns (moved, let go) over all of them.
#[cfg(target_os = "linux")]
fn eq_sliders(ui: &mut Ui, p: &Palette, g: &mut sound::Gains) -> (bool, bool) {
    // `Edits`: by default egui rounds the value to the step just by showing it and calls that a
    // change, which would turn a built-in preset with +1.3 dB into a custom one
    fn db(v: &mut f32) -> Slider<'_> {
        Slider::new(v, -workers::EQ_MAX..=workers::EQ_MAX).step_by(0.5).clamping(egui::SliderClamping::Edits)
    }
    let (mut moved, mut done) = (false, false);
    let mut track = |r: egui::Response| {
        moved |= r.changed();
        done |= r.drag_stopped() || (r.changed() && !r.dragged());
        r.changed()
    };
    ui.columns(10, |cols| {
        for (i, col) in cols.iter_mut().enumerate() {
            col.vertical_centered(|ui| {
                ui.label(RichText::new(format!("{:+.1}", g[i])).small().color(p.sub));
                ui.spacing_mut().slider_width = 130.0;
                track(ui.add(db(&mut g[i]).vertical().show_value(false)));
                ui.label(RichText::new(sound::BANDS[i].1).small());
            });
        }
    });
    ui.add_space(6.0);
    let (mut bass, mut treble) = (g[0], g[9]);
    // leaving the number box rounds to the nearest step even when nothing was typed, and Bass and
    // Treble move four bands each: up to half a step is rounding, not an edit
    let edited = |new: f32, old: f32| (new - old).abs() > 0.25;
    egui::Grid::new("bass-treble").num_columns(2).show(ui, |ui| {
        ui.label("Bass");
        if track(ui.add(db(&mut bass).suffix(" dB").update_while_editing(false))) && edited(bass, g[0]) {
            *g = sound::with_bass(*g, bass);
        }
        ui.end_row();
        ui.label("Treble");
        if track(ui.add(db(&mut treble).suffix(" dB").update_while_editing(false))) && edited(treble, g[9]) {
            *g = sound::with_treble(*g, treble);
        }
    });
    (moved, done)
}

impl App {
    fn headset(&mut self, ui: &mut Ui, p: &Palette, st: &mut State) {
        let h = match &st.headset {
            Dev::Ok(h) => h.clone(),
            Dev::Loading => return loading(ui, p),
            Dev::Missing(why) => {
                header(ui, p, "Headset", "");
                // with HeadsetControl there and no headset, installing it again won't help
                let help = if why == workers::NO_HEADSET { Vec::new() } else { headsetcontrol_help(&os_release()) };
                return missing(ui, p, "No headset found", why, &help);
            }
        };
        header(ui, p, "Headset", &h.name);

        #[allow(unused_mut)]
        let (value, mut sub, level) = battery_text(&h.battery);
        #[cfg(target_os = "linux")]
        if let (true, audio::Battery::Level(n)) = (h.live.is_some(), &h.battery) {
            sub += &format!("  ·  about {} h left", g535::hours_left(*n));
        }
        let color = battery_color(p, level);
        card(ui, p, "Battery", |ui| {
            ui.horizontal_wrapped(|ui| {
                ui.label(RichText::new(&value).font(bold(40.0)).color(color));
                ui.label(RichText::new(&sub).color(p.sub));
                mic_muted_label(ui, p, h.mic_muted);
            });
            let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), 10.0), Sense::hover());
            ui.painter().rect_filled(rect, 5.0, p.surface2);
            if let Some(n) = level {
                let w = battery_fill_width(rect.width(), n);
                ui.painter().rect_filled(Rect::from_min_size(rect.min, vec2(w, rect.height())), 5.0, color);
            }
        });

        #[cfg(target_os = "linux")]
        {
            if let Some(s) = st.sound.as_ref().filter(|s| s.usb == h.usb && (s.usb.is_some() || h.bluetooth)) {
                self.headset_sound(ui, p, s);
            }
            if let Some(live) = h.live {
                self.g535_settings(ui, p, live);
            }
            if st.sound.is_some() {
                self.equalizer(ui, p, st);
            }
        }

        let s = &mut st.settings;
        if h.sidetone {
            card(ui, p, "Sidetone", |ui| {
                ui.label(RichText::new("Hear your own voice in the headset while you talk.").color(p.sub));
                // None (never set) shows the headset's own default; setting it records Some(v)
                let cur = (if h.is_g535() { st.g535_fallback.sidetone } else { s.sidetone }).unwrap_or(workers::DEFAULT_SIDETONE);
                if let Some(v) = device_slider(ui, &h.id(), "sidetone", cur, 0..=128, |v| if v == 0 { "off".into() } else { format!("{}%", v * 100 / 128) }) {
                    // the worker reverts to the last confirmed value if the headset rejects
                    // it — but only while this is still the newest edit (the seq)
                    st.sidetone_seq += 1;
                    let seq = st.sidetone_seq;
                    if !h.is_g535() { s.sidetone = Some(v); }
                    let _ = self.w.headset.send(HeadsetCmd::Sidetone(h.id(), seq, v));
                }
            });
        }
        if h.inactive_time {
            card(ui, p, "Auto power-off", |ui| {
                ui.label(RichText::new("Turn the headset off after this long without sound.").color(p.sub));
                let cur = (if h.is_g535() { st.g535_fallback.idle_minutes } else { s.idle_minutes }).unwrap_or(workers::DEFAULT_IDLE_MINUTES);
                if let Some(v) = device_slider(ui, &h.id(), "idle", cur, 0..=90, |v| if v == 0 { "never".into() } else { format!("{v} min") }) {
                    st.idle_seq += 1;
                    let seq = st.idle_seq;
                    if !h.is_g535() { s.idle_minutes = Some(v); }
                    let _ = self.w.headset.send(HeadsetCmd::Idle(h.id(), seq, v));
                }
            });
        }
    }

    /// Volume, mic and Bluetooth codec. They show what PipeWire has, so the desktop's own
    /// volume keys move them too.
    #[cfg(target_os = "linux")]
    fn headset_sound(&self, ui: &mut Ui, p: &Palette, s: &sound::Sound) {
        let send = |cmd: sound::Cmd| {
            if let Some(target) = cmd.target(s) {
                let _ = self.w.sound.send((target.to_owned(), cmd));
            }
        };
        let percent = |v: u32| format!("{v}%");
        card(ui, p, "Volume", |ui| {
            if let Some(v) = device_slider(ui, &s.out.id, "volume", s.out.percent, 0..=100, percent) {
                send(sound::Cmd::Volume(v));
            }
            let mut on = !s.out.muted;
            if toggle(ui, p, &mut on, "Sound on", "") {
                send(sound::Cmd::Mute(!on));
            }
        });
        if let Some(m) = &s.mic {
            card(ui, p, "Headset microphone", |ui| {
                ui.label(RichText::new("How loud you are to others.").color(p.sub));
                if let Some(v) = device_slider(ui, &m.id, "mic", m.percent, 0..=100, percent) {
                    send(sound::Cmd::MicVolume(v));
                }
                let mut on = !m.muted;
                if toggle(ui, p, &mut on, "Microphone on", "") {
                    send(sound::Cmd::MicMute(!on));
                }
            });
        }
        if let Some(c) = s.card.as_ref().filter(|c| c.profiles.len() > 1) {
            card(ui, p, "Bluetooth sound quality", |ui| {
                ui.label(RichText::new("The music modes sound best. The call modes add the microphone but sound worse. If the sound stutters, try AAC or SBC.").color(p.sub));
                let now = c.profiles.iter().find(|(id, _)| *id == c.active).map_or(c.active.as_str(), |(_, l)| l);
                egui::ComboBox::from_id_salt(("codec", &c.id)).selected_text(now).width(240.0).show_ui(ui, |ui| {
                    for (id, label) in &c.profiles {
                        if ui.selectable_label(*id == c.active, label).clicked() {
                            send(sound::Cmd::Profile(id.clone()));
                        }
                    }
                });
            });
        }
    }

    /// The G535 keeps these itself and is asked for them, so nothing is stored here.
    #[cfg(target_os = "linux")]
    fn g535_settings(&self, ui: &mut Ui, p: &Palette, live: audio::Live) {
        let send = |knob, v| _ = self.w.headset.send(HeadsetCmd::Live(knob, v));
        if let Some(now) = live.sidetone {
            card(ui, p, "Sidetone", |ui| {
                ui.label(RichText::new("Hear your own voice in the headset while you talk.").color(p.sub));
                if let Some(v) = live_slider(ui, "g535-sidetone", now.into(), 0..=100, |v| if v == 0 { "off".into() } else { format!("{v}%") }) {
                    send(g535::Knob::Sidetone, v as u8);
                }
            });
        }
        if let Some(now) = live.idle {
            card(ui, p, "Auto power-off", |ui| {
                ui.label(RichText::new("Turn the headset off after this long without sound.").color(p.sub));
                let label = |v: u8| if v == 0 { "never".to_string() } else { format!("{v} min") };
                ui.horizontal_wrapped(|ui| {
                    for v in g535::TIMER_STEPS {
                        if ui.selectable_label(v == now, label(v)).clicked() && v != now {
                            send(g535::Knob::Timer, v);
                        }
                    }
                });
                if !g535::TIMER_STEPS.contains(&now) {
                    ui.label(RichText::new(format!("Now: {}", label(now))).color(p.sub));
                }
            });
        }
    }

    #[cfg(target_os = "linux")]
    fn equalizer(&mut self, ui: &mut Ui, p: &Palette, st: &mut State) {
        let (s, playing, error) = (&mut st.settings, &st.playing, &st.eq_error);
        let before = s.clone();
        let active = workers::active_preset(s, playing).to_string();
        let names: Vec<String> =
            sound::PRESETS.iter().map(|(n, _)| n.to_string()).chain(s.eq_custom.iter().map(|c| c.name.clone())).collect();

        card(ui, p, "Equalizer", |ui| {
            toggle(ui, p, &mut s.eq_on, "Use the equalizer", "Runs on this PC while Rig Hub is open or in the tray.");
            if !s.eq_on {
                return;
            }
            if let Some(e) = error {
                ui.label(RichText::new(e).color(p.bad));
            }
            ui.add_space(6.0);
            ui.horizontal_wrapped(|ui| {
                for n in &names {
                    if ui.selectable_label(*n == s.eq_preset, n).clicked() {
                        s.eq_preset = n.clone();
                        self.eq_draft = None;
                    }
                }
            });
            if active != s.eq_preset {
                ui.label(RichText::new(format!("{active} is on right now, for the program that is playing.")).color(p.accent));
            }
            ui.add_space(6.0);

            let mut g = self.eq_draft.unwrap_or_else(|| workers::preset_gains(s, &s.eq_preset));
            let (moved, done) = eq_sliders(ui, p, &mut g);
            if done {
                self.eq_draft = None;
                if g != workers::preset_gains(s, &s.eq_preset) {
                    workers::edit_preset(s, g);
                }
                // also when nothing changed in the end: it stops the preview
                let _ = self.w.sound.send((String::new(), sound::Cmd::Refresh));
            } else if moved {
                self.eq_draft = Some(g);
                let _ = self.w.sound.send((String::new(), sound::Cmd::Preview(g)));
            }

            ui.add_space(6.0);
            let own = s.eq_custom.iter().position(|c| c.name == s.eq_preset);
            ui.horizontal(|ui| {
                ui.add(egui::TextEdit::singleline(&mut self.eq_name).hint_text("Preset name").desired_width(170.0).char_limit(40));
                let named = !self.eq_name.trim().is_empty();
                if ui.add_enabled(named, egui::Button::new("Save as new")).clicked() {
                    let name = workers::free_preset_name(s, &self.eq_name);
                    s.eq_custom.push(workers::Preset { name: name.clone(), gains: g });
                    s.eq_preset = name;
                    self.eq_name.clear();
                }
                let Some(i) = own else { return };
                if ui.add_enabled(named, egui::Button::new("Rename")).clicked() {
                    let (old, new) = (s.eq_preset.clone(), workers::free_preset_name(s, &self.eq_name));
                    s.eq_custom[i].name.clone_from(&new);
                    s.eq_apps.values_mut().filter(|v| **v == old).for_each(|v| v.clone_from(&new));
                    s.eq_preset = new;
                    self.eq_name.clear();
                }
                if ui.button("Delete").clicked() {
                    let gone = s.eq_custom.remove(i).name;
                    s.eq_apps.retain(|_, v| *v != gone);
                    s.eq_preset = "Flat".into();
                }
            });
            ui.label(RichText::new("Moving a slider on a built-in preset makes your own copy. Boosts turn the rest down a little, so loud parts don't crackle.").small().color(p.sub));
        });

        if s.eq_on {
            card(ui, p, "Equalizer per game", |ui| {
                ui.label(RichText::new("While a program on this list plays sound, its preset is used. Start the game to see it here.").color(p.sub));
                let mut apps: Vec<String> = s.eq_apps.keys().chain(playing).cloned().collect();
                apps.sort();
                apps.dedup();
                for app in apps {
                    let now = s.eq_apps.get(&app).cloned();
                    ui.horizontal(|ui| {
                        egui::ComboBox::from_id_salt(("eq-app", &app)).selected_text(now.as_deref().unwrap_or("–")).width(170.0).show_ui(ui, |ui| {
                            if ui.selectable_label(now.is_none(), "–").clicked() {
                                s.eq_apps.remove(&app);
                            }
                            for n in &names {
                                if ui.selectable_label(now.as_ref() == Some(n), n).clicked() {
                                    s.eq_apps.insert(app.clone(), n.clone());
                                }
                            }
                        });
                        ui.label(&app);
                    });
                }
            });
        }
        if *s != before {
            let _ = self.w.sound.send((String::new(), sound::Cmd::Refresh));
        }
    }

    // ---------------------------------------------------------------- mic

    fn mic(&mut self, ui: &mut Ui, p: &Palette, st: &mut State) {
        let m = match &mut st.mic {
            Dev::Ok(m) => m,
            Dev::Loading => return loading(ui, p),
            Dev::Missing(why) => {
                header(ui, p, "Microphone", "");
                return missing(ui, p, "No microphone found", why, &[]);
            }
        };
        header(ui, p, "Microphone", "Blue Yeti");
        let send = |control, direction, value: String| {
            let _ = self.w.mic.send(MicCmd { card: m.card.clone(), control, direction, value, seq: 0 });
        };

        if m.gain.is_none() && m.monitor.is_none() && m.speaker.is_none() {
            missing(ui, p, "Mixer controls couldn't be read", "The Yeti is plugged in, but amixer did not answer. Install alsa-utils.", &[]);
        }

        if let Some(g) = &mut m.gain {
            let pending = st.mic_mute_pending;
            let text = mic_status(g.on, pending);
            let (icon, fill) = if pending.is_some() { ("🎤", p.accent) } else if g.on { ("🎤", p.good) } else { ("🔇", p.bad) };
            let text = format!("{icon}  {text}");
            let btn = egui::Button::new(RichText::new(text).font(bold(18.0)).color(theme::on(fill)))
                .fill(fill)
                .corner_radius(14)
                .min_size(vec2(200.0, 56.0));
            if ui.add(btn).on_hover_text("Same as the mute button on the mic").clicked() {
                // A second click reverses the request, even before amixer responds.
                let want = !pending.unwrap_or(g.on);
                st.mic_mute_seq += 1;
                let seq = st.mic_mute_seq;
                if self.w.mic.send(MicCmd {
                    card: m.card.clone(),
                    control: "Mic",
                    direction: "capture",
                    value: if want { "cap" } else { "nocap" }.into(),
                    seq,
                }).is_ok() {
                    st.mic_mute_pending = Some(want);
                } else {
                    st.mic_mute_pending = None;
                    set_toast(st, "Mic command could not be sent.", true);
                    return;
                }
            }
            ui.add_space(6.0);
            card(ui, p, "Input gain", |ui| {
                ui.label(RichText::new("How loud you are to others.").color(p.sub));
                let max = g.max;
                if let Some(v) = device_slider(ui, &m.card, "gain", g.value, 0..=max, move |v| format!("{}%", percent(v, max))) {
                    // the worker moves the slider once amixer has taken the value
                    send("Mic", "capture", v.to_string());
                }
            });
        }
        if let Some(l) = &mut m.monitor {
            card(ui, p, "Monitoring", |ui| {
                ui.label(RichText::new("Hear yourself through the headphone jack on the mic.").color(p.sub));
                let max = l.max;
                if let Some(v) = device_slider(ui, &m.card, "monitor", l.value, 0..=max, move |v| format!("{}%", percent(v, max))) {
                    // the worker moves the slider once amixer has taken the value
                    send("Mic", "playback", v.to_string());
                }
            });
        }
        if let Some(l) = &mut m.speaker {
            card(ui, p, "Headphone jack volume", |ui| {
                let max = l.max;
                if let Some(v) = device_slider(ui, &m.card, "speaker", l.value, 0..=max, move |v| format!("{}%", percent(v, max))) {
                    // the worker moves the slider once amixer has taken the value
                    send("Speaker", "playback", v.to_string());
                }
            });
        }
    }

    // ----------------------------------------------------------- settings

    fn settings(&mut self, ui: &mut Ui, p: &Palette, st: &mut State) {
        header(ui, p, "Settings", "");
        let s = &mut st.settings;
        card(ui, p, "Theme", |ui| {
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing = vec2(12.0, 12.0);
                for t in theme::THEMES {
                    let sel = s.theme == t.name;
                    let (rect, resp) = ui.allocate_exact_size(vec2(150.0, 84.0), Sense::click());
                    let painter = ui.painter();
                    painter.rect(rect, 12.0, t.bg, Stroke::new(if sel { 2.5 } else { 1.0 }, if sel { p.accent } else { p.border }), egui::StrokeKind::Inside);
                    let bar = Rect::from_min_size(rect.min + vec2(12.0, 12.0), vec2(rect.width() - 24.0, 26.0));
                    painter.rect_filled(bar, 6.0, t.surface);
                    for (i, c) in [t.accent, t.good, t.warn, t.bad].into_iter().enumerate() {
                        painter.circle_filled(bar.left_center() + vec2(14.0 + i as f32 * 18.0, 0.0), 6.0, c);
                    }
                    painter.text(rect.left_bottom() + vec2(12.0, -14.0), Align2::LEFT_CENTER, t.name, bold(13.5), t.text);
                    if resp.on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
                        s.theme = t.name.into();
                    }
                }
            });
        });
        #[cfg(target_os = "linux")]
        let mut failed = None;
        card(ui, p, "Behaviour", |ui| {
            #[cfg(target_os = "linux")]
            {
                let on = self.autostart.get_or_insert_with(autostart::is_on);
                if toggle(ui, p, on, "Start with the computer", "Starts in the tray, without opening the window.")
                    && let Err(e) = autostart::set(*on)
                {
                    *on = !*on;
                    failed = Some(format!("Autostart: {e:#}"));
                }
            }
            toggle(ui, p, &mut s.close_to_tray, "Keep running in the tray when closed", "Your batteries stay one click away in the system tray.");
            toggle(ui, p, &mut s.notify_dpi, "Notify when DPI changes", "Pop up the new DPI when you press the DPI buttons on your mouse.");
            toggle(ui, p, &mut s.notify_battery, "Warn when headset battery is low", "At 15%, and again at 5%.");
        });
        #[cfg(target_os = "linux")]
        if let Some(e) = failed {
            set_toast(st, e, true);
        }
        card(ui, p, "Tray menu", |ui| {
            let also = if cfg!(target_os = "linux") { " The KDE widget shows the same." } else { "" };
            ui.label(RichText::new(format!("What you see when you point at or right-click the tray icon.{also}")).color(p.sub));
            ui.add_space(6.0);
            for r in status_rows(st) {
                let mut on = r.is_on(&st.settings);
                // its own id: two batteries of one model have the same label, and the knob moves by label
                if ui.push_id(&r.key, |ui| toggle(ui, p, &mut on, &r.label, &r.value)).inner {
                    st.settings.tray_rows.insert(r.key, on);
                }
            }
        });
        card(ui, p, "About", |ui| {
            ui.label(format!("Rig Hub {VERSION}  ·  GPL-3.0-or-later"));
            ui.horizontal(|ui| {
                let running = st.update_check == UpdateCheck::Running;
                if ui.add_enabled(!running, egui::Button::new("Check for updates")).clicked() {
                    st.update_check = UpdateCheck::Running;
                    let (st, ctx) = (self.st.clone(), self.repaint.clone());
                    std::thread::spawn(move || workers::check_update(&st, &ctx));
                }
                match (&st.update, st.update_check) {
                    (_, UpdateCheck::Running) => _ = ui.spinner(),
                    (Some(v), _) => {
                        if ui.button(format!("⬆  Get {v}")).on_hover_text("Opens the release page").clicked() {
                            open_url(&format!("{REPO}/releases/latest"));
                        }
                    }
                    (None, UpdateCheck::Done) => _ = ui.label(RichText::new("You have the newest version.").color(p.good)),
                    (None, UpdateCheck::Failed) => _ = ui.label(RichText::new("Couldn't check. Are you online?").color(p.warn)),
                }
            });
            ui.label(RichText::new("Thanks to libratbag, Piper, liquidctl and HeadsetControl, which this app builds on.").color(p.sub));
            ui.horizontal(|ui| {
                if ui.button("🐞  Report a bug").clicked() {
                    // built only on click: it reads /proc and URL-encodes a long body
                    open_url(&bug_report_url(st));
                }
                if ui.button("💡  Suggest a feature").clicked() {
                    open_url(&format!("{REPO}/issues/new?labels=enhancement"));
                }
                if ui.button("⭐  GitHub").clicked() {
                    open_url(REPO);
                }
            });
        });
    }
}

// -------------------------------------------------------------------- main

/// What `rig-hub` prints for bad flags. Keep in sync with `parse_args` below.
const USAGE: &str = "usage: rig-hub [--page overview|cooler|mouse|keyboard|headset|mic|settings] [--screenshot <file>] [--tray] [--version]";

/// What the command line asks for: run (with an optional start page, screenshot file and
/// "start in the tray"),
/// print the version, or print the usage line.
enum Cli {
    Run(Page, Option<PathBuf>, bool),
    Version,
    Usage,
}

fn parse_args(mut args: impl Iterator<Item = String>) -> Cli {
    let (mut page, mut screenshot, mut tray) = (Page::Overview, None, false);
    while let Some(a) = args.next() {
        match a.as_str() {
            "--page" => {
                page = match args.next().as_deref() {
                    Some("cooler") => Page::Cooler,
                    Some("mouse") => Page::Mouse,
                    Some("keyboard") => Page::Keyboard,
                    Some("headset") => Page::Headset,
                    Some("mic") => Page::Mic,
                    Some("settings") => Page::Settings,
                    _ => Page::Overview,
                }
            }
            "--screenshot" => screenshot = args.next().map(PathBuf::from),
            "--tray" => tray = true,
            "--version" => return Cli::Version,
            _ => return Cli::Usage,
        }
    }
    Cli::Run(page, screenshot, tray)
}

fn main() -> eframe::Result {
    let (page, screenshot, in_tray) = match parse_args(std::env::args().skip(1)) {
        Cli::Run(page, screenshot, tray) => (page, screenshot, tray),
        Cli::Version => {
            println!("rig-hub {VERSION}");
            return Ok(());
        }
        Cli::Usage => {
            println!("{USAGE}");
            return Ok(());
        }
    };

    #[cfg(unix)]
    let instance = match screenshot {
        Some(_) => None, // test runs don't take the lock
        // only Linux can start without a window, elsewhere `--tray` is a normal launch
        None => match single_instance(!(in_tray && cfg!(target_os = "linux"))) {
            Ok(l) => l,
            Err(()) => return Ok(()),
        },
    };
    // numbers from a previous run would look live until our first refresh
    if let (None, Some(path)) = (&screenshot, status_path()) {
        let _ = std::fs::remove_file(path);
    }
    #[cfg(target_os = "linux")]
    install_widget();
    let icon = egui::IconData { rgba: icon_rgba(128), width: 128, height: 128 };
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title("Rig Hub")
            .with_app_id("rig-hub")
            .with_icon(icon)
            .with_inner_size([1120.0, 780.0])
            .with_min_inner_size([820.0, 560.0]),
        ..Default::default()
    };
    #[cfg(not(target_os = "linux"))]
    let _ = in_tray; // only Linux can run without a window
    #[cfg(not(target_os = "linux"))]
    return eframe::run_native("Rig Hub", options, Box::new(move |cc| Ok(Box::new(App::new(&cc.egui_ctx, page, screenshot, #[cfg(unix)] instance)))));

    #[cfg(target_os = "linux")]
    {
        let app = std::rc::Rc::new(std::cell::RefCell::new(None::<App>));
        let (mut screenshot, mut instance) = (screenshot, instance);
        if in_tray && screenshot.is_none() && wait_for_tray_host() {
            let mut hidden = App::new(&egui::Context::default(), page, None, instance.take());
            // no icon would mean no way back in, so then the window opens after all
            if hidden.tray.is_some() {
                hidden.wait_in_tray();
            }
            *app.borrow_mut() = Some(hidden);
        }
        loop {
            let (a, screenshot, instance) = (app.clone(), screenshot.take(), instance.take());
            eframe::run_native(
                "Rig Hub",
                options.clone(),
                Box::new(move |cc| {
                    let mut slot = a.borrow_mut();
                    match slot.as_mut() {
                        Some(app) => app.attach(&cc.egui_ctx),
                        None => *slot = Some(App::new(&cc.egui_ctx, page, screenshot, instance)),
                    }
                    drop(slot);
                    Ok(Box::new(Shell(a)))
                }),
            )?;
            let mut slot = app.borrow_mut();
            match slot.as_mut() {
                Some(app) if app.closes_to_tray() => app.wait_in_tray(),
                _ => return Ok(()),
            }
        }
    }
}

#[cfg(test)]
mod tray_tests {
    use super::hide_in_tray;

    #[test]
    fn no_tray_host_means_quit() {
        assert!(hide_in_tray(true, true, || true));
        // the icon was built but nothing shows it (stock GNOME): quit, don't vanish
        assert!(!hide_in_tray(true, true, || false));
        // no icon or the user turned it off: quit without asking D-Bus
        assert!(!hide_in_tray(true, false, || panic!("host checked without a tray")));
        assert!(!hide_in_tray(false, true, || panic!("host checked with close_to_tray off")));
    }
}

#[cfg(test)]
mod update_tests {
    use super::{is_newer, latest_tag};

    #[test]
    fn newer_same_older() {
        assert!(is_newer("0.1.1", "0.1.0"));
        assert!(!is_newer("0.1.0", "0.1.0")); // same: no update
        assert!(!is_newer("0.1.0", "0.1.1")); // older
        assert!(is_newer("0.2.0", "0.1.9"));
        assert!(is_newer("1.0.0", "0.9.9"));
    }

    #[test]
    fn pre_releases_compare_numerically_and_below_their_release() {
        assert!(is_newer("0.1.0-alpha.10", "0.1.0-alpha.3")); // numeric, not "10" < "3"
        assert!(!is_newer("0.1.0-alpha.3", "0.1.0-alpha.10"));
        assert!(is_newer("0.1.0-beta.1", "0.1.0-alpha.10"));
        assert!(is_newer("0.1.0", "0.1.0-beta.1"));
        assert!(is_newer("0.1.0", "0.1.0-alpha.3"));
        assert!(is_newer("0.1.1-alpha.1", "0.1.0")); // newer core beats older pre-release
    }

    #[test]
    fn garbage_means_no_update() {
        assert!(!is_newer("", "0.1.0"));
        assert!(!is_newer("banana", "0.1.0"));
        assert!(!is_newer("0.1", "0.1.0"));
        assert!(!is_newer("0.1.0-omega.5", "0.1.0-alpha.3")); // unknown pre-release kind
        assert!(!is_newer("0.1.0", "banana")); // garbage current version: no update either
    }

    #[test]
    fn parses_tag_from_curl_headers() {
        let ok = "HTTP/2 302\r\ncontent-length: 0\r\nlocation: https://github.com/SusieeTheLinuxUser/rig-hub/releases/tag/v0.1.0-alpha.4\r\n\r\n";
        assert_eq!(latest_tag(ok), Some("0.1.0-alpha.4"));
        assert_eq!(latest_tag(""), None); // empty output (offline, curl missing)
        assert_eq!(latest_tag("HTTP/2 404\r\ncontent-length: 0\r\n\r\n"), None);
        assert_eq!(latest_tag("location: https://github.com/x/y/releases/tag/banana\r\n"), None);
    }

    #[test]
    fn parses_tag_from_curl_headers_tolerates_case_and_space() {
        // GitHub answers with "location", but be forgiving: "Location", no space, trailing spaces
        let cap = "HTTP/2 302\r\nLocation:https://github.com/x/y/releases/tag/v0.2.0\r\n\r\n";
        assert_eq!(latest_tag(cap), Some("0.2.0"));
        let slack = "  location:  https://github.com/x/y/releases/tag/v0.3.0  \r\n";
        assert_eq!(latest_tag(slack), Some("0.3.0"));
        // not a release-tag URL (e.g. a redirect to some other page): no update
        assert_eq!(latest_tag("location: https://github.com/x/y/releases/download/thing\r\n"), None);
        assert_eq!(latest_tag("x-location: https://github.com/x/y/releases/tag/v1.0.0\r\n"), None);
    }

    #[test]
    fn ver_understands_the_shipped_shapes_only() {
        use super::ver;
        assert!(ver("0.1.0").is_some());
        assert!(ver("0.1.0-alpha.3").is_some());
        // pre-release without a number counts as .0
        assert_eq!(ver("0.1.0-alpha"), ver("0.1.0-alpha.0"));
        // not our shapes: no update either way
        assert!(ver("").is_none());
        assert!(ver("0.1").is_none());
        assert!(ver("1.2.3.4").is_none());
        assert!(ver("banana").is_none());
        assert!(ver("0.1.0-omega.5").is_none());
        assert!(ver("0.1.0-alpha.5+build").is_none());
        assert!(ver("0.1.0-alpha.ten").is_none());
        assert!(ver("99999999999.0.0").is_none());
    }
}

#[cfg(test)]
mod arg_tests {
    use super::*;

    fn run(args: &[&str]) -> (Page, Option<PathBuf>) {
        match parse_args(args.iter().map(|s| s.to_string())) {
            Cli::Run(p, s, _) => (p, s),
            Cli::Version => panic!("--version is not a Run"),
            Cli::Usage => panic!("usage is not a Run"),
        }
    }

    #[test]
    fn cli_parsing() {
        // no args: the overview page, no screenshot
        assert_eq!(run(&[]), (Page::Overview, None));
        assert_eq!(run(&["--page", "cooler"]).0, Page::Cooler);
        assert_eq!(run(&["--page", "overview"]).0, Page::Overview);
        assert_eq!(run(&["--page", "mouse"]).0, Page::Mouse);
        assert_eq!(run(&["--page", "keyboard"]).0, Page::Keyboard);
        assert_eq!(run(&["--page", "headset"]).0, Page::Headset);
        assert_eq!(run(&["--page", "settings"]).0, Page::Settings);
        // an unknown page or a missing value falls back to the overview
        assert_eq!(run(&["--page", "banana"]).0, Page::Overview);
        assert_eq!(run(&["--page"]).0, Page::Overview);
        // screenshot and page combine in any order
        assert_eq!(run(&["--screenshot", "a.png", "--page", "mic"]), (Page::Mic, Some(PathBuf::from("a.png"))));
        assert_eq!(run(&["--page", "mic", "--screenshot", "a.png"]), (Page::Mic, Some(PathBuf::from("a.png"))));
        // a screenshot without a value is just None
        assert_eq!(run(&["--screenshot"]), (Page::Overview, None));
        // --version and unknown flags short-circuit the rest
        assert!(matches!(parse_args(["--version".to_string()].into_iter()), Cli::Version));
        assert!(matches!(parse_args(["--bogus".to_string()].into_iter()), Cli::Usage));
        // "--page" eats the next token even when it looks like a flag
        assert_eq!(run(&["--page", "--version"]), (Page::Overview, None));
    }

    #[test]
    fn the_install_help_fits_the_distro() {
        let first = |os: &str| super::headsetcontrol_help(os)[0].to_string();
        assert!(first("NAME=x\nID=cachyos\nID_LIKE=arch\n").contains("pacman"));
        // derivatives go by what they are based on, the nearest first
        assert!(first("ID=linuxmint\nID_LIKE=\"ubuntu debian\"\n").contains("ppa:"));
        assert!(first("ID=debian\n").contains(".deb"));
        assert!(first("ID=nobara\nID_LIKE=\"rhel centos fedora\"").contains("copr"));
        assert!(first("ID=\"opensuse-tumbleweed\"\nID_LIKE=\"opensuse suse\"").contains(".rpm"));
        // unknown or no Linux at all: the download page, never a wrong command
        for os in ["", "ID=void", "ID_LIKE=", "garbage"] {
            assert_eq!(super::headsetcontrol_help(os).len(), 1);
            assert!(first(os).contains("releases"));
        }
    }

    #[test]
    fn the_usage_line_names_every_flag() {
        for flag in ["--page", "--screenshot", "--tray", "--version"] {
            assert!(super::USAGE.contains(flag), "the usage line is missing {flag}: {}", super::USAGE);
        }
    }
}

#[cfg(all(test, unix))]
mod tests {
    #[test]
    fn a_refused_second_launch_still_pokes_the_running_instance() {
        let path = std::env::temp_dir().join(format!("rig-hub-test-poke-{}.sock", std::process::id()));
        let lock = path.with_extension("lock");
        let first = super::lock_socket(&path, true).unwrap();
        assert!(first.is_some());
        let (listener, _lockfile) = first.unwrap(); // keep the flock held for the whole test
        listener.set_nonblocking(true).unwrap();
        // `--tray` is refused without a word: no window may pop up at login
        assert!(super::lock_socket(&path, false).is_err());
        assert!(listener.accept().is_err(), "a quiet launch must not poke the running app");
        // the second launch is refused, but must connect to the socket so the running
        // instance's accept loop sends TrayMsg::Show (a tray-hidden window comes back)
        assert!(super::lock_socket(&path, true).is_err());
        let mut poked = false;
        for _ in 0..100 {
            match listener.accept() {
                Ok(_) => {
                    poked = true;
                    break;
                }
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => std::thread::sleep(std::time::Duration::from_millis(20)),
                Err(e) => panic!("accept failed: {e}"),
            }
        }
        assert!(poked, "the refused second launch must poke the socket, or a tray-hidden window stays hidden");
        let _ = std::fs::remove_file(&path);
        let _ = std::fs::remove_file(&lock);
    }

    #[test]
    fn a_lock_file_that_cannot_be_opened_is_not_a_running_instance() {
        // e.g. a read-only runtime dir: opening rig-hub.lock fails while no instance runs —
        // startup must continue best-effort (no flock), not exit as if one were running.
        // A parent dir that doesn't exist makes the lock open, the socket connect and the
        // bind all fail, without needing special permissions.
        let dir = std::env::temp_dir().join(format!("rig-hub-test-nodir-{}", std::process::id()));
        let path = dir.join("rig-hub.sock");
        assert!(!dir.exists());
        let r = super::lock_socket(&path, true).unwrap();
        assert!(r.is_none(), "no lock file and no live socket: start without the guard");
    }

    #[test]
    fn second_launch_is_refused() {
        let path = std::env::temp_dir().join(format!("rig-hub-test-{}.sock", std::process::id()));
        let lock = path.with_extension("lock");
        let first = super::lock_socket(&path, true).unwrap();
        assert!(first.is_some());
        // the flock (not just the socket) refuses a second launch at the same moment
        assert!(super::lock_socket(&path, true).is_err());
        drop(first);
        // a file left by a crash must not block the next launch (a plain file: macOS can still
        // accept connections on a just-closed listener for a moment, which made this flaky)
        std::fs::remove_file(&path).unwrap();
        std::fs::write(&path, "").unwrap();
        let next = super::lock_socket(&path, true).unwrap();
        assert!(next.is_some());
        drop(next);
        let _ = std::fs::remove_file(&path);
        let _ = std::fs::remove_file(&lock);
    }

    #[test]
    fn write_atomic_does_not_follow_a_symlink_planted_at_the_temp_name() {
        // the temp file is created exclusively (remove + create_new): a symlink at the
        // temp name is replaced, not followed, so nothing is written through it
        let dir = std::env::temp_dir().join(format!("rig-hub-test-symlink-tmp-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let p = dir.join("rig-hub-status.json");
        let victim = dir.join("victim");
        std::fs::write(&victim, "precious").unwrap();
        std::os::unix::fs::symlink(&victim, super::tmp_path(&p)).unwrap();
        assert!(super::write_atomic(&p, "new", false));
        assert_eq!(std::fs::read_to_string(&p).unwrap(), "new");
        assert_eq!(std::fs::read_to_string(&victim).unwrap(), "precious", "the planted symlink must not be followed");
        assert!(!super::tmp_path(&p).exists(), "the temp was renamed onto the target, leaving no symlink behind");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_instance_socket_prefers_a_private_dir() {
        let private = std::path::PathBuf::from("/run/user/1000");
        let temp = std::path::PathBuf::from("/tmp");
        assert_eq!(
            super::socket_path_in(Some(private.clone()), temp.clone()),
            private.join("rig-hub.sock")
        );
        // no home and no runtime dir: the shared temp dir is the last resort
        assert_eq!(super::socket_path_in(None, temp.clone()), temp.join("rig-hub.sock"));
    }

    #[test]
    fn an_accept_error_does_not_become_a_show_message() {
        use super::*;
        let (tx, rx) = channel();
        let ctx = workers::Context::default();
        let (a, _b) = std::os::unix::net::UnixStream::pair().unwrap();
        // a second launch connected: show the window
        instance_poke(&tx, &ctx, Ok(a));
        assert!(matches!(rx.try_recv(), Ok(TrayMsg::Show)));
        // a persistent accept error (e.g. EMFILE): no Show, so no tray-channel flood
        instance_poke(&tx, &ctx, Err(std::io::Error::other("too many open files")));
        assert!(rx.try_recv().is_err(), "an accept error must not become a Show message");
    }

    #[test]
    fn the_picker_waits_for_an_upload_but_never_rearms_without_a_cooler() {
        use super::PickAction::*;
        let cooler = || super::Dev::Ok(super::workers::Cooler { name: "Kraken", brightness: Some(100) });
        // cooler connected + upload queued: re-arm (open the dialog once it finishes)
        assert_eq!(super::pick_action(&super::State { lcd_pending: true, cooler: cooler(), ..Default::default() }), Wait);
        // cooler gone: drop the request — even if an upload is somehow still pending, the
        // dialog must not pop up on its own hours later when the cooler comes back
        assert_eq!(super::pick_action(&super::State { cooler: super::Dev::Missing("gone".into()), ..Default::default() }), NotConnected);
        assert_eq!(
            super::pick_action(&super::State { lcd_pending: true, cooler: super::Dev::Missing("gone".into()), ..Default::default() }),
            NotConnected
        );
        assert_eq!(super::pick_action(&super::State { cooler: cooler(), ..Default::default() }), Ready);
    }

    #[test]
    fn an_error_toast_survives_the_picker_dialog() {
        let old = std::time::Instant::now() - std::time::Duration::from_secs(60);
        // an expired-looking error toast gets a fresh timer when the dialog opens/closes
        let mut st = super::State {
            toast: Some(super::workers::Toast { text: "upload failed".into(), error: true, at: old, shown: false }),
            ..Default::default()
        };
        super::keep_error_toast(&mut st);
        assert!(st.toast.as_ref().unwrap().at.elapsed() < std::time::Duration::from_secs(1));
        // a plain toast is left alone
        let mut st = super::State {
            toast: Some(super::workers::Toast { text: "ok".into(), error: false, at: old, shown: false }),
            ..Default::default()
        };
        super::keep_error_toast(&mut st);
        assert_eq!(st.toast.as_ref().unwrap().at, old);
    }

    #[test]
    fn a_toast_expires_only_after_it_was_shown_and_idle() {
        let old = std::time::Instant::now() - std::time::Duration::from_secs(60);
        // an undisplayed error is never expired, even when idle (reopen from tray must show it)
        let unseen = super::workers::Toast { text: "upload failed".into(), error: true, at: old, shown: false };
        assert!(!super::toast_expired(&unseen, false));
        assert!(!super::toast_expired(&unseen, true));
        // once displayed, it expires when idle past its lifetime, but not while busy
        let shown_old = super::workers::Toast { text: "upload failed".into(), error: true, at: old, shown: true };
        assert!(super::toast_expired(&shown_old, false));
        assert!(!super::toast_expired(&shown_old, true));
        // a toast first displayed just now (e.g. created while hidden to tray) has a full
        // readable lifetime ahead of it
        let shown_fresh = super::workers::Toast { text: "upload failed".into(), error: true, at: std::time::Instant::now(), shown: true };
        assert!(!super::toast_expired(&shown_fresh, false));
    }
}

#[cfg(test)]
mod save_tests {
    use super::*;

    #[test]
    fn worker_rollback_during_write_reaches_the_next_save() {
        let mut saved = Settings { sidetone: Some(64), ..Default::default() };
        let st: Shared = Arc::new(Mutex::new(State::new(saved.clone())));
        let mut failed = false;
        lock_state(&st).settings.sidetone = Some(100);
        lock_state(&st).settings.theme = "Nord".into();
        save_settings_if_changed(&st, &mut saved, &mut failed, &|s| {
            // The theme save must never persist the still-pending 100.
            assert_eq!(s.sidetone, Some(64));
            lock_state(&st).settings.sidetone = Some(64);
            true
        }, &|| None);
        assert_eq!(saved.theme, "Nord");
        assert_eq!(lock_state(&st).settings, saved);
        save_settings_if_changed(&st, &mut saved, &mut failed, &|_| panic!("rollback was already saved"), &|| None);
    }

    #[test]
    fn worker_confirmation_during_write_reaches_the_next_save() {
        let st: Shared = Arc::new(Mutex::new(State::new(Settings { sidetone: Some(100), ..Default::default() })));
        let mut saved = Settings { sidetone: Some(64), ..Default::default() };
        let mut failed = false;
        save_settings_if_changed(&st, &mut saved, &mut failed, &|s| {
            assert_eq!(s.sidetone, Some(100));
            let mut s = lock_state(&st);
            s.settings.sidetone = Some(64);
            s.conf_sidetone = Some(64);
            true
        }, &|| None);

        let disk = saved.clone();
        let written = std::cell::Cell::new(None);
        save_settings_if_changed(&st, &mut saved, &mut failed, &|s| {
            written.set(s.sidetone);
            true
        }, &|| Some(disk.clone()));
        assert_eq!(written.get(), Some(64));
    }

    #[test]
    fn external_lcd_edits_stay_on_disk_until_applied() {
        let st: Shared = Arc::new(Mutex::new(State::default()));
        let mut saved = Settings::default();
        let mut failed = false;
        let disk = Settings { lcd_angle: 90.0, lcd_image: Some("other.png".into()), ..Default::default() };
        lock_state(&st).settings.theme = "Nord".into();
        save_settings_if_changed(&st, &mut saved, &mut failed, &|s| {
            assert_eq!(s.lcd_angle, disk.lcd_angle);
            assert_eq!(s.lcd_image, disk.lcd_image);
            true
        }, &|| Some(disk.clone()));
        let state = lock_state(&st);
        assert_eq!(state.settings.lcd_angle, 0.0);
        assert_eq!(state.settings.lcd_image, None);
        assert_eq!(state.settings, saved);
    }

    #[test]
    fn settings_changes_are_saved_when_no_frame_runs_and_failure_is_reported_once() {
        // the tray loop / the Quit path: settings the workers changed (what lcd_done and
        // angle_done do after a finished LCD upload) must reach the disk even though no UI
        // frame runs, or quitting from the tray loses them
        let dir = std::env::temp_dir().join(format!("rig-hub-test-savechg-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let p = dir.join("settings.json");
        let st: Shared = Arc::new(Mutex::new(State::default()));
        let mut saved = Settings::default();
        let mut save_failed = false;
        let write = |s: &Settings| std::fs::write(&p, serde_json::to_string_pretty(s).unwrap()).is_ok();
        // no drift: the save closure is not called at all — an unchanged instance must not
        // write on quit either, since a second instance (no guaranteed exclusive access)
        // may have saved newer settings meanwhile
        let calls = std::cell::Cell::new(0);
        save_settings_if_changed(&st, &mut saved, &mut save_failed, &|s| {
            calls.set(calls.get() + 1);
            write(s)
        }, &|| None);
        assert_eq!(calls.get(), 0);
        // the cooler worker stored a finished upload
        lock_state(&st).settings.lcd_angle = 90.0;
        save_settings_if_changed(&st, &mut saved, &mut save_failed, &|s| {
            calls.set(calls.get() + 1);
            write(s)
        }, &|| None);
        assert_eq!(calls.get(), 1);
        assert_eq!(saved.lcd_angle, 90.0, "the saved copy moves with the disk write");
        let on_disk: Settings = serde_json::from_str(&std::fs::read_to_string(&p).unwrap()).unwrap();
        assert_eq!(on_disk.lcd_angle, 90.0);
        // a failed save: reported once (toast + flag), and the last good copy stays behind
        let failing = |_s: &Settings| false;
        lock_state(&st).settings.lcd_angle = 180.0;
        save_settings_if_changed(&st, &mut saved, &mut save_failed, &failing, &|| None);
        assert!(save_failed);
        let guard = lock_state(&st);
        let t = guard.toast.as_ref().unwrap();
        assert!(t.error && t.text.contains("couldn't be saved"), "{}", t.text);
        let at = t.at;
        drop(guard);
        save_settings_if_changed(&st, &mut saved, &mut save_failed, &failing, &|| None);
        let guard = lock_state(&st);
        assert_eq!(guard.toast.as_ref().unwrap().at, at, "only the first failure raises the notice");
        drop(guard);
        assert_eq!(saved.lcd_angle, 90.0, "a failed save leaves the last good copy for the retry");
        // recovers: the save works again and the flag clears
        save_settings_if_changed(&st, &mut saved, &mut save_failed, &|s| {
            calls.set(calls.get() + 1);
            write(s)
        }, &|| None);
        assert!(!save_failed);
        assert_eq!(saved.lcd_angle, 180.0);
        let _ = std::fs::remove_dir_all(&dir);
    }
}

#[cfg(test)]
mod status_tests {
    use super::*;

    #[test]
    fn artwork_retries_stop_after_three_timeouts() {
        assert!(!artwork_timeouts_exhausted(1));
        assert!(!artwork_timeouts_exhausted(2));
        assert!(artwork_timeouts_exhausted(3));
        assert!(artwork_timeouts_exhausted(4));
    }

    #[test]
    fn artwork_retries_reset_when_the_mouse_model_changes() {
        assert!(artwork_attempt_changed(None, "usb:046d:c08b:0"));
        assert!(!artwork_attempt_changed(Some("usb:046d:c08b:0"), "usb:046d:c08b:0"));
        assert!(artwork_attempt_changed(Some("usb:046d:c08b:0"), "usb:046d:c539:0"));
    }

    fn state() -> State {
        State {
            headset: Dev::Ok(audio::Headset {
                name: "HS80".into(),
                battery: audio::Battery::Level(42),
                sidetone: true,
                inactive_time: false,
                ..Default::default()
            }),
            batteries: vec![audio::PowerDevice {
                name: "G305".into(),
                level: "57%".into(),
                charging: true,
                serial: String::new(),
            }],
            liquid: Some(kraken::Status {
                liquid_c: Some(31.25),
                pump_rpm: Some(2100),
                pump_pct: Some(60.0),
                fan_rpm: Some(900),
                fan_pct: Some(40.0),
            }),
            cpu_c: Some(63.4),
            ..Default::default()
        }
    }

    #[test]
    fn rows_show_all_readings() {
        let st = state();
        let rows = status_rows(&st);
        let values: Vec<(String, String)> = rows.into_iter().map(|r| (r.label, r.value)).collect();
        assert!(values.contains(&("🎧 Headset".into(), "42%".into())));
        assert!(values.contains(&("🔋 G305".into(), "57% ⚡".into())));
        assert!(values.contains(&("💧 Liquid".into(), "31.2 °C".into())));
        assert!(values.contains(&("🌡 CPU".into(), "63 °C".into())));
        assert!(values.contains(&("🌀 Pump".into(), "2100 rpm".into())));
        assert!(values.contains(&("🌀 Fans".into(), "900 rpm".into())));
    }

    #[test]
    fn the_tray_shows_batteries_and_what_the_user_switched_on() {
        let labels = |st: &State| shown_rows(st).into_iter().map(|(l, _)| l).collect::<Vec<_>>();
        let mut st = state();
        assert_eq!(labels(&st), ["🎧 Headset", "🔋 G305"]);
        st.settings.tray_rows = [("cpu".into(), true), ("battery:G305".into(), false)].into();
        assert_eq!(labels(&st), ["🎧 Headset", "🌡 CPU"]);
        // of two of the same model, only the one that was switched off goes
        let pad = |serial: &str| audio::PowerDevice { name: "Pad".into(), level: "50%".into(), charging: false, serial: serial.into() };
        st.batteries = vec![pad("a"), pad("b")];
        st.settings.tray_rows.insert("battery:a".into(), false);
        assert_eq!(labels(&st), ["🎧 Headset", "🔋 Pad", "🌡 CPU"]);
        st.batteries.clear();
        // no headset, or one without a battery: nothing to say about it
        st.headset = Dev::Missing("gone".into());
        assert_eq!(labels(&st), ["🌡 CPU"]);
        st.headset = Dev::Ok(audio::Headset { battery: audio::Battery::Absent, ..Default::default() });
        assert_eq!(labels(&st), ["🌡 CPU"]);
    }

    #[test]
    fn rows_fall_back_to_dashes_when_nothing_is_read() {
        let rows = status_rows(&State::default());
        let values: Vec<&str> = rows.iter().map(|r| (r.label.as_str(), r.value.as_str()))
            .filter(|(l, _)| *l == "💧 Liquid" || *l == "🌡 CPU" || *l == "🌀 Pump" || *l == "🌀 Fans" || *l == "🖱 Mouse")
            .map(|(_, v)| v)
            .collect();
        assert_eq!(values, ["–", "–", "–", "–", "–"]);
        // a driver dir that exists but whose files are unreadable is also "–", not "0.0 °C"/"0 rpm"
        let st = State {
            liquid: Some(kraken::Status { liquid_c: None, pump_rpm: None, pump_pct: None, fan_rpm: None, fan_pct: None }),
            ..Default::default()
        };
        let rows = status_rows(&st);
        let values: Vec<&str> = rows.iter().map(|r| (r.label.as_str(), r.value.as_str()))
            .filter(|(l, _)| *l == "💧 Liquid" || *l == "🌀 Pump" || *l == "🌀 Fans")
            .map(|(_, v)| v)
            .collect();
        assert_eq!(values, ["–", "–", "–"], "an unreadable reading must not render as 0.0 °C / 0 rpm");
    }

    #[test]
    fn a_missing_headset_is_not_shown_as_off() {
        // Loading and Missing used to fall through to "off", which is only for a
        // headset that answered and has no battery.
        assert_eq!(status_rows(&State::default())[0].value, "–");
        let missing = State {
            headset: Dev::Missing("No headset found by headsetcontrol.".into()),
            ..Default::default()
        };
        assert_eq!(status_rows(&missing)[0].value, "–");
        let off = State {
            headset: Dev::Ok(audio::Headset {
                name: "HS80".into(),
                battery: audio::Battery::Off,
                sidetone: false,
                inactive_time: false,
                ..Default::default()
            }),
            ..Default::default()
        };
        assert_eq!(status_rows(&off)[0].value, "off");
    }

    #[test]
    fn rotation_keeps_plus_180_and_rejects_a_broken_angle() {
        assert_eq!(wrap_angle(90.0), 90.0);
        assert_eq!(wrap_angle(-90.0), -90.0);
        assert_eq!(wrap_angle(0.0), 0.0);
        // clockwise 90° from 90° is upside down, and the slider's +180 end must hold
        assert_eq!(wrap_angle(180.0), 180.0);
        assert_eq!(wrap_angle(-180.0), -180.0);
        assert_eq!(wrap_angle(270.0), -90.0);
        assert_eq!(wrap_angle(-270.0), 90.0);
        assert_eq!(wrap_angle(360.0), 0.0);
        assert_eq!(wrap_angle(540.0), 180.0);
        assert_eq!(wrap_angle(-540.0), -180.0);
        assert_eq!(wrap_angle(f32::INFINITY), 0.0);
        assert_eq!(wrap_angle(f32::NAN), 0.0);
    }

    #[test]
    fn gauge_arc_spans_270_degrees_and_temps_clamp() {
        let c = Pos2::ZERO;
        let full = gauge_arc(c, 10.0, 1.0);
        // starts bottom-left, ends bottom-right, every point on the circle
        assert!(full[0].x < 0.0 && full[0].y > 0.0);
        let end = full[full.len() - 1];
        assert!(end.x > 0.0 && end.y > 0.0);
        assert!(full.iter().all(|p| (p.to_vec2().length() - 10.0).abs() < 1e-3));
        // halfway is straight up (egui's y grows downward)
        let half = gauge_arc(c, 10.0, 0.5);
        let top = half[half.len() - 1];
        assert!(top.x.abs() < 1e-3 && top.y < 0.0);
        assert!(gauge_arc(c, 10.0, 0.0).len() >= 2);
        assert_eq!(temp_frac(10.0, 20.0, 60.0), 0.0);
        assert_eq!(temp_frac(40.0, 20.0, 60.0), 0.5);
        assert_eq!(temp_frac(99.0, 20.0, 60.0), 1.0);
        assert_eq!(fit_columns(250.0, 300.0, 2), 1);
        assert_eq!(fit_columns(2000.0, 300.0, 2), 2);
    }

    #[test]
    fn battery_bar_stops_at_the_end_of_the_track() {
        assert_eq!(battery_fill_width(200.0, 0), 0.0);
        assert_eq!(battery_fill_width(200.0, 50), 100.0);
        assert_eq!(battery_fill_width(200.0, 100), 200.0);
        // a level over 100 used to paint past the track
        assert_eq!(battery_fill_width(200.0, 150), 200.0);
        assert_eq!(battery_fill_width(200.0, 255), 200.0);
    }

    #[test]
    fn mic_percent_labels_survive_a_huge_alsa_max() {
        assert_eq!(percent(50, 100), 50);
        assert_eq!(percent(0, 100), 0);
        assert_eq!(percent(7, 0), 700); // no max: the value is its own max, as in parse_amixer
        // a Limits line with max near u32::MAX: v * 100 would overflow u32 (panic in a
        // debug build, while the UI holds the State lock)
        assert_eq!(percent(u32::MAX, u32::MAX), 100);
        // 429_496_730 * 100 = 42_949_673_000 > u32::MAX: the old `v * 100` overflowed here
        assert_eq!(percent(429_496_730, u32::MAX), 10);
        assert_eq!(percent(u32::MAX, 1), u32::MAX);
    }

    #[test]
    fn preview_rotation_matches_a_normal_angle_for_a_broken_one() {
        let mut img = image::RgbaImage::from_pixel(220, 220, image::Rgba([0, 0, 0, 255]));
        img.put_pixel(10, 20, image::Rgba([255, 0, 0, 255]));
        let plain = rotated(&img, 0.0);
        assert_eq!(rotated(&img, 360.0).pixels(), plain.pixels());
        assert_eq!(rotated(&img, f32::NAN).pixels(), plain.pixels());
        assert_eq!(rotated(&img, f32::INFINITY).pixels(), plain.pixels());
    }

    #[cfg(target_os = "linux")]
    fn mouse_with_stages() -> crate::mouse::Mouse {
        use crate::mouse::{Mouse, Profile, Resolution};
        let path: zbus::OwnedObjectPath = "/org/freedesktop/ratbag1".try_into().unwrap();
        let res = |index: u32, dpi: u32, active: bool| Resolution {
            path: path.clone(),
            index,
            dpi,
            pair: false,
            allowed: vec![],
            active,
            default: false,
        };
        Mouse {
            path: path.clone(),
            name: "Test".into(),
            model: "usb:0000:0000:0".into(),
            profiles: vec![Profile {
                path: path.clone(),
                index: 0,
                active: true,
                resolutions: vec![res(0, 400, false), res(1, 800, true)],
                buttons: vec![],
            }],
        }
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn current_dpi_follows_the_live_stage_when_it_can() {
        let mut st = state();
        st.mouse = Dev::Ok(mouse_with_stages());
        // the HID++ stage wins over ratbagd's active stage
        st.dpi_stage = Some(0);
        assert_eq!(current_dpi(&st), Some(400));
        st.dpi_stage = Some(1);
        assert_eq!(current_dpi(&st), Some(800));
        // a stage the mouse doesn't have: no reading instead of the wrong DPI
        st.dpi_stage = Some(9);
        assert_eq!(current_dpi(&st), None);
        // without HID++, fall back to ratbagd's active stage
        st.dpi_stage = None;
        assert_eq!(current_dpi(&st), Some(800));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn current_dpi_follows_a_hardware_profile_switch() {
        use crate::mouse::{Mouse, Profile, Resolution};
        let res = |p: &str, index: u32, dpi: u32, active: bool| Resolution {
            path: zbus::OwnedObjectPath::try_from(format!("/org/ratbag/{p}/r{index}")).unwrap(),
            index,
            dpi,
            pair: false,
            allowed: vec![],
            active,
            default: false,
        };
        let prof = |p: &str, index: u32, active: bool, dpis: &[(u32, u32, bool)]| Profile {
            path: zbus::OwnedObjectPath::try_from(format!("/org/ratbag/{p}")).unwrap(),
            index,
            active,
            resolutions: dpis.iter().map(|(i, d, a)| res(p, *i, *d, *a)).collect(),
            buttons: vec![],
        };
        // two onboard profiles with different DPI tables; ratbagd still reports profile 0 active
        let m = Mouse {
            path: "/org/ratbag/device0".try_into().unwrap(),
            name: "Test".into(),
            model: "usb:0000:0000:0".into(),
            profiles: vec![
                prof("p0", 0, true, &[(0, 400, true), (1, 800, false)]),
                prof("p1", 1, false, &[(0, 1600, true), (1, 3200, false)]),
            ],
        };
        let mut st = state();
        st.mouse = Dev::Ok(m);
        st.dpi_stage = Some(1);
        assert_eq!(current_dpi(&st), Some(800), "no HID++ reading: the active profile's stage");
        // the mouse's own profile button switched to profile 1 and HID++ reported it:
        // the readout uses that profile's DPI table, not the stale active profile's
        st.hid_profile = Some(1);
        assert_eq!(current_dpi(&st), Some(3200));
        st.dpi_stage = Some(0);
        assert_eq!(current_dpi(&st), Some(1600));
        // a resolved index with no matching profile falls back to the active one
        st.dpi_stage = Some(1);
        st.hid_profile = Some(9);
        assert_eq!(current_dpi(&st), Some(800));
    }

    #[test]
    fn a_key_recording_cannot_move_to_another_mouse() {
        let start = capture_target("usb:046d:c08b:0", "/mouse0/p0/b4", 0, 4);
        assert_ne!(start, capture_target("usb:046d:c539:0", "/mouse0/p0/b4", 0, 4));
        assert_ne!(start, capture_target("usb:046d:c08b:0", "/mouse1/p0/b4", 0, 4));
    }

    #[test]
    fn a_key_recording_only_applies_to_the_profile_and_button_where_it_started() {
        let start = capture_target("g502", "/button", 1, 4);
        assert_eq!(start, capture_target("g502", "/button", 1, 4));
        assert_ne!(start, capture_target("g502", "/button", 2, 4));
        assert_ne!(start, capture_target("g502", "/button", 1, 5));
    }

    #[cfg(target_os = "linux")]
    fn run_frame(ctx: &egui::Context, events: Vec<egui::Event>, mut f: impl FnMut(&mut egui::Ui)) {
        let raw = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(400.0, 300.0))),
            events,
            ..Default::default()
        };
        let mut out = ctx.run_ui(raw, |ui| f(ui));
        // headless: no GPU, so just drop the font-atlas delta instead of applying it
        out.textures_delta.clear();
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn rotation_slider_does_not_phantom_commit_off_grid_angle() {
        let ctx = egui::Context::default();
        let mut a = 100.0_f32;
        let slider = rotation_slider;
        let mut pos = egui::Pos2::ZERO;
        run_frame(&ctx, vec![], |ui| {
            let r = slider(ui, &mut a);
            assert!(!r.changed());
            assert_eq!(a, 100.0);
            pos = r.rect.left_center() + egui::vec2(20.0, 0.0);
        });
        let press = egui::Event::PointerButton {
            pos, button: egui::PointerButton::Primary, pressed: true, modifiers: Default::default(),
        };
        run_frame(&ctx, vec![egui::Event::PointerMoved(pos), press], |ui| {
            assert!(slider(ui, &mut a).changed());
            assert_eq!(a % 15.0, 0.0);
        });
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn showing_a_built_in_preset_does_not_edit_it() {
        for (name, gains) in &sound::PRESETS {
            let ctx = egui::Context::default();
            let mut g = *gains;
            for _ in 0..2 {
                run_frame(&ctx, vec![], |ui| {
                    assert_eq!(eq_sliders(ui, &theme::by_name(""), &mut g), (false, false), "{name}");
                });
                assert_eq!(g, *gains, "{name}");
            }
        }
    }

    /// Clicks into the Bass and Treble number boxes and out again, typing `text` in between.
    #[cfg(target_os = "linux")]
    fn visit_bass_and_treble(start: sound::Gains, text: &str) -> sound::Gains {
        let ctx = egui::Context::default();
        let mut g = start;
        let mut time = 0.0;
        let mut frame = |events: Vec<egui::Event>| {
            time += 0.5;
            let raw = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(900.0, 400.0))),
                time: Some(time),
                events,
                ..Default::default()
            };
            let mut end = egui::Pos2::ZERO;
            ctx.run_ui(raw, |ui| {
                eq_sliders(ui, &theme::by_name(""), &mut g);
                end = ui.cursor().min;
            })
            .textures_delta
            .clear();
            end
        };
        frame(vec![]);
        let bottom = frame(vec![]).y;
        let click = |pos, pressed| {
            let button = egui::Event::PointerButton { pos, button: egui::PointerButton::Primary, pressed, modifiers: Default::default() };
            vec![egui::Event::PointerMoved(pos), button]
        };
        let mut focused = 0;
        // both rows, from the bottom up: the boxes are right of their 100 wide sliders
        for up in [14.0, 36.0] {
            let at = egui::pos2(185.0, bottom - up);
            frame(click(at, true));
            frame(click(at, false));
            frame(vec![]);
            focused += ctx.memory(|m| m.focused().is_some()) as u32;
            if !text.is_empty() {
                frame(vec![egui::Event::Text(text.into())]);
            }
            let away = egui::pos2(850.0, 390.0);
            frame(click(away, true));
            frame(click(away, false));
            frame(vec![]);
        }
        assert_eq!(focused, 2, "the clicks must land in both number boxes");
        g
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn looking_into_a_number_box_does_not_edit_a_preset() {
        for (name, gains) in &sound::PRESETS {
            assert_eq!(visit_bass_and_treble(*gains, ""), *gains, "{name}");
            let typed = visit_bass_and_treble(*gains, "-7");
            assert_eq!((typed[0], typed[9]), (-7.0, -7.0), "{name}: a typed value still counts");
        }
    }

    /// Clicks the number box right of a slider, types `keys` one per frame and presses Enter,
    /// then lets a second pass. Returns everything `f` reported, in order.
    #[cfg(target_os = "linux")]
    fn type_into_slider<T>(keys: &str, mut f: impl FnMut(&mut egui::Ui) -> (egui::Rect, Option<T>)) -> Vec<T> {
        let ctx = egui::Context::default();
        let mut out = Vec::new();
        let mut time = 0.0;
        let mut rect = egui::Rect::NOTHING;
        let mut frame = |events: Vec<egui::Event>, dt: f64| {
            time += dt;
            let raw = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(400.0, 300.0))),
                time: Some(time),
                events,
                ..Default::default()
            };
            let mut full = ctx.run_ui(raw, |ui| {
                let (r, v) = f(ui);
                rect = r;
                out.extend(v);
            });
            full.textures_delta.clear();
            rect
        };
        let rect = frame(vec![], 0.1);
        let pos = rect.right_center() - egui::vec2(12.0, 0.0);
        let button = |pressed| egui::Event::PointerButton { pos, button: egui::PointerButton::Primary, pressed, modifiers: Default::default() };
        let key = |key, pressed| egui::Event::Key { key, physical_key: None, pressed, repeat: false, modifiers: Default::default() };
        frame(vec![egui::Event::PointerMoved(pos)], 0.1);
        frame(vec![button(true)], 0.05);
        frame(vec![button(false)], 0.05);
        frame(vec![], 0.1);
        for c in keys.chars() {
            // slower than the keyboard settle time: a person thinking about the next digit
            frame(vec![egui::Event::Text(c.to_string())], 0.5);
            frame(vec![], 0.5);
        }
        frame(vec![key(egui::Key::Enter, true)], 0.1);
        frame(vec![key(egui::Key::Enter, false)], 0.1);
        for _ in 0..5 {
            frame(vec![], 0.3);
        }
        out
    }

    #[cfg(target_os = "linux")]
    fn type_into_live_slider(keys: &str, current: u32, range: std::ops::RangeInclusive<u32>, fmt: impl Fn(u32) -> String) -> Vec<u32> {
        type_into_slider(keys, |ui| {
            let r = ui.scope(|ui| live_slider(ui, "x", current, range.clone(), &fmt));
            (r.response.rect, r.inner)
        })
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_typed_volume_cannot_follow_a_replacement_mic() {
        let mut card = "Yeti";
        let sent = type_into_slider("90", |ui| {
            if ui.input(|i| i.key_pressed(egui::Key::Enter)) {
                card = "Yeti_1";
            }
            let r = ui.scope(|ui| device_slider(ui, card, "speaker", 10, 0..=100, |v| format!("{v}%")));
            (r.response.rect, r.inner)
        });
        assert_eq!(card, "Yeti_1");
        assert!(sent.is_empty(), "sent {sent:?} to the replacement");
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn typing_a_dpi_sets_that_dpi_not_the_list_position() {
        let steps: Vec<u32> = (1..=256).map(|n| n * 100).collect();
        let fmt = |n: u32| format!("{} DPI", steps[n as usize]);
        // 800 used to be taken as position 800 in the list, clamped to the last one: 25600 DPI
        // (or, typed slowly, as position 8 after the first digit)
        assert_eq!(type_into_live_slider("800", 15, 0..=255, fmt), vec![7]);
        // between two steps: the closest
        assert_eq!(type_into_live_slider("1630", 3, 0..=255, fmt), vec![15]);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn typing_a_percent_sets_that_percent() {
        let sidetone = |v: u32| if v == 0 { "off".to_string() } else { format!("{}%", v * 100 / 128) };
        assert_eq!(type_into_live_slider("50", 10, 0..=128, sidetone), vec![64]);
        assert_eq!(type_into_live_slider("0", 10, 0..=128, sidetone), vec![0]);
        assert_eq!(type_into_live_slider("off", 10, 0..=128, sidetone), vec![0]);
        // the Yeti's gain has 22 steps: "50" used to mean step 50, so full gain
        assert_eq!(type_into_live_slider("50", 2, 0..=22, |v| format!("{}%", percent(v, 22))), vec![11]);
        // below the range is the lowest value, not the number without its sign
        assert_eq!(type_into_live_slider("-10", 10, 0..=128, sidetone), vec![0]);
        // text that means nothing sends nothing
        assert_eq!(type_into_live_slider("abc", 10, 0..=128, sidetone), Vec::<u32>::new());
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_typed_number_past_every_label_picks_the_nearest_extreme_not_the_minimum() {
        let fmt = |v: u32| format!("{} DPI", (v + 1) * 800);
        let typed = |keys: &str, range: std::ops::RangeInclusive<u32>| {
            type_into_live_slider(keys, 3, range, fmt)
        };
        // exact label still works
        assert_eq!(typed("25600", 0..=5), vec![5]);
        // a number beyond every label used to tie every |label - x| at the same huge
        // f64 (a 400-digit paste even parses to inf), so min_by returned the FIRST
        // step — the minimum — and that was sent to the device
        assert_eq!(typed(&"9".repeat(30), 0..=5), vec![5]);
        assert_eq!(typed(&"9".repeat(400), 0..=5), vec![5]);
        assert_eq!(typed(&format!("-{}", "9".repeat(400)), 0..=5), vec![0]);
        // the brightness slider (labels 0%..=100%) must not go dark on a huge paste
        let pct = |v: u32| format!("{v}%");
        let got = type_into_live_slider(&"9".repeat(400), 50, 0..=100, pct);
        assert_eq!(got, vec![100]);
    }

    #[test]
    fn a_typed_number_matching_the_current_label_stays_on_the_current_value() {
        // a mixer max of 100001: the label walk (step 2) stops at 100000 ("99%"), so the
        // walked label max is 99 while the current value 100001 still labels "100%".
        // Typing "100" must stay on 100001, not be clamped to 99 and moved to 100000.
        let max = 100_001u32;
        let fmt = |v: u32| format!("{}%", percent(v, max));
        assert_eq!(typed_value("100", max, 0..=max, &fmt), Some(max));
        // and a huge paste still picks the high end of the labels, not the minimum
        let got = typed_value(&"9".repeat(400), 50, 0..=max, &fmt);
        let high = got.is_some_and(|v| v > 90_000);
        assert!(high, "huge paste picks the high end, got {got:?}");
    }

    #[test]
    fn first_number_keeps_the_sign_and_a_leading_decimal_point() {
        for (text, n) in [("800 DPI", 800.0), ("-10", -10.0), (" -10%", -10.0), (".5", 0.5), (",5", 0.5), ("-.5", -0.5), ("1,5 h", 1.5), ("DPI-800", 800.0)] {
            assert_eq!(first_number(text), Some(n), "{text:?}");
        }
        assert_eq!(first_number("off"), None);
        assert_eq!(first_number("-"), None);
    }

    #[test]
    fn the_preview_of_a_very_wide_image_stays_small() {
        // scaling this to 220 px high before cropping would need 7,208,960 x 220 RGBA, about 6 GB
        let p = std::env::temp_dir().join(format!("rig-hub-test-wide-{}.png", std::process::id()));
        image::RgbaImage::from_pixel(32768, 1, image::Rgba([9, 8, 7, 255])).save(&p).unwrap();
        let img = preview_base(&p);
        let _ = std::fs::remove_file(&p);
        let img = img.unwrap();
        assert_eq!((img.width(), img.height()), (220, 220));
        assert_eq!(img.get_pixel(110, 110).0, [9, 8, 7, 255]);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn typing_a_rotation_uploads_once_not_once_per_digit() {
        let mut a = 0.0_f32;
        let sent = type_into_slider("90", |ui| {
            let r = rotation_slider(ui, &mut a);
            let v = (r.changed() && !r.dragged()).then_some(a);
            (r.rect, v)
        });
        assert_eq!(sent, vec![90.0]);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_drag_cut_off_by_a_lost_device_does_not_leave_a_stale_value() {
        let ctx = egui::Context::default();
        let shown = std::cell::Cell::new(0);
        let rect = std::cell::Cell::new(egui::Rect::NOTHING);
        let show = |ui: &mut egui::Ui| {
            let r = ui.scope(|ui| {
                live_slider(ui, "x", 10, 0..=100, |v| {
                    shown.set(v);
                    v.to_string()
                })
            });
            rect.set(r.response.rect);
            assert_eq!(r.inner, None, "nothing was let go of on the slider");
        };
        run_frame(&ctx, vec![], show);
        let from = rect.get().left_center() + egui::vec2(20.0, 0.0);
        let to = from + egui::vec2(40.0, 0.0);
        let button = |pos, pressed| egui::Event::PointerButton { pos, button: egui::PointerButton::Primary, pressed, modifiers: Default::default() };
        run_frame(&ctx, vec![egui::Event::PointerMoved(from)], show);
        run_frame(&ctx, vec![button(from, true)], show);
        run_frame(&ctx, vec![egui::Event::PointerMoved(to)], show);
        assert!(shown.get() > 30, "the drag moved the knob: {}", shown.get());
        // the device is unplugged mid-drag, so the page has no slider while the button goes up
        run_frame(&ctx, vec![], |_| {});
        run_frame(&ctx, vec![button(to, false)], |_| {});
        run_frame(&ctx, vec![], |_| {});
        // back again: what the device has, not the knob position from back then
        run_frame(&ctx, vec![], show);
        run_frame(&ctx, vec![], show);
        assert_eq!(shown.get(), 10);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_typed_dpi_does_not_follow_a_profile_switch() {
        let ctx = egui::Context::default();
        let profile = std::cell::Cell::new(0u32);
        let sent = std::cell::RefCell::new(Vec::new());
        let rect = std::cell::Cell::new(egui::Rect::NOTHING);
        let mut time = 0.0;
        let mut frame = |events: Vec<egui::Event>, dt: f64| {
            time += dt;
            let raw = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(400.0, 300.0))),
                time: Some(time),
                events,
                ..Default::default()
            };
            let mut full = ctx.run_ui(raw, |ui| {
                let p = profile.get();
                // same layout as the mouse page: widget id scoped to mouse + profile + stage
                let r = ui.push_id(("g502", p, 0usize), |ui| {
                    live_slider(ui, &format!("dpi-g502-{p}-0"), if p == 0 { 3 } else { 15 }, 0..=31, |n| format!("{} DPI", (n + 1) * 100))
                });
                rect.set(r.response.rect);
                if let Some(v) = r.inner {
                    sent.borrow_mut().push((p, v));
                }
            });
            full.textures_delta.clear();
        };
        frame(vec![], 0.1);
        let pos = rect.get().right_center() - egui::vec2(12.0, 0.0);
        let button = |pressed| egui::Event::PointerButton { pos, button: egui::PointerButton::Primary, pressed, modifiers: Default::default() };
        frame(vec![egui::Event::PointerMoved(pos), button(true)], 0.05);
        frame(vec![button(false)], 0.05);
        for c in "2500".chars() {
            frame(vec![egui::Event::Text(c.to_string())], 0.05);
        }
        // mouse profile button: the other profile's slider must not keep "2500"
        profile.set(1);
        frame(vec![], 0.1);
        frame(vec![egui::Event::PointerMoved(egui::Pos2::new(10.0, 10.0)), button(true)], 0.05);
        frame(vec![button(false)], 0.05);
        frame(vec![], 0.1);
        assert!(sent.borrow().is_empty(), "typed 2500 leaked onto the other profile: {:?}", sent.borrow());
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn an_arrow_edit_is_sent_when_the_page_changes() {
        let ctx = egui::Context::default();
        let sent = std::cell::RefCell::new(Vec::new());
        let slider_id = std::cell::Cell::new(egui::Id::NULL);
        let time = std::cell::Cell::new(0.0);
        let frame = |flush: bool, id: &str, dt: f64| {
            time.set(time.get() + dt);
            set_slider_flush(&ctx, flush);
            let raw = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(400.0, 300.0))),
                time: Some(time.get()),
                ..Default::default()
            };
            let mut full = ctx.run_ui(raw, |ui| {
                ui.scope(|ui| {
                    slider_id.set(ui.scope_id().with(id));
                    if let Some(v) = live_slider(ui, id, 10, 0..=100, |v| v.to_string()) {
                        sent.borrow_mut().push(v);
                    }
                });
            });
            full.textures_delta.clear();
            set_slider_flush(&ctx, false);
        };
        frame(false, "dpi-g502-0-0", 0.1);
        // arrow keys store the new value and a 0.4 s settle; leaving the page used to
        // drop that pending edit because the slider was no longer drawn
        let id = slider_id.get();
        let due = time.get() + 0.4;
        ctx.data_mut(|d| {
            d.insert_temp(id, 11u32);
            d.insert_temp(id.with("due"), due);
        });
        frame(false, "dpi-g502-0-0", 0.05);
        assert!(sent.borrow().is_empty(), "the arrow edit is still inside the 0.4 s settle: {:?}", sent.borrow());
        frame(true, "dpi-g502-0-0", 0.05);
        assert_eq!(*sent.borrow(), vec![11], "page change must send the pending arrow value");

        sent.borrow_mut().clear();
        frame(false, "dpi-g502-0-0", 0.1);
        let id = slider_id.get();
        let due = time.get() + 0.4;
        ctx.data_mut(|d| {
            d.insert_temp(id, 12u32);
            d.insert_temp(id.with("due"), due);
        });
        // profile changed: different id, so the pending edit is dropped
        frame(true, "dpi-g502-1-0", 0.05);
        assert!(sent.borrow().is_empty(), "a profile change must drop the pending arrow edit: {:?}", sent.borrow());
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_slow_frame_does_not_drop_a_pending_arrow_edit() {
        let ctx = egui::Context::default();
        let sent = std::cell::RefCell::new(Vec::new());
        let slider_id = std::cell::Cell::new(egui::Id::NULL);
        let time = std::cell::Cell::new(0.0);
        let frame = |id: &str, dt: f64| {
            time.set(time.get() + dt);
            let raw = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(400.0, 300.0))),
                time: Some(time.get()),
                ..Default::default()
            };
            let mut full = ctx.run_ui(raw, |ui| {
                ui.scope(|ui| {
                    slider_id.set(ui.scope_id().with(id));
                    if let Some(v) = live_slider(ui, id, 10, 0..=100, |v| v.to_string()) {
                        sent.borrow_mut().push(v);
                    }
                });
            });
            full.textures_delta.clear();
        };
        frame("dpi-g502-0-0", 0.1);
        let id = slider_id.get();
        let due = time.get() + 0.4;
        ctx.data_mut(|d| {
            d.insert_temp(id, 11u32);
            d.insert_temp(id.with("due"), due);
        });
        // artwork retry can block ~3 s; the slider is still this one, so keep the edit
        frame("dpi-g502-0-0", 3.0);
        assert_eq!(*sent.borrow(), vec![11], "a slow frame must still send the pending arrow value: {:?}", sent.borrow());
    }

    /// Runs hover, press and release at `pos` — building the UI via `f` in every frame,
    /// since egui hit-tests against the previous frame's widget rects — and returns
    /// whether the widget built by `f` in the release frame reported the click.
    #[cfg(target_os = "linux")]
    fn click_reports(ctx: &egui::Context, pos: egui::Pos2, mut f: impl FnMut(&mut egui::Ui) -> bool) -> bool {
        let mods = egui::Modifiers::default();
        let press = egui::Event::PointerButton { pos, button: egui::PointerButton::Primary, pressed: true, modifiers: mods };
        let release = egui::Event::PointerButton { pos, button: egui::PointerButton::Primary, pressed: false, modifiers: mods };
        let mut clicked = false;
        for events in [vec![egui::Event::PointerMoved(pos)], vec![press], vec![release]] {
            run_frame(ctx, events, |ui| clicked = f(ui));
        }
        clicked
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn open_remap_menus_do_not_follow_a_profile_switch() {
        for menu in ["action", "special-keys"] {
            let ctx = egui::Context::default();
            let show = |ui: &mut Ui, profile| {
                let target = capture_target("g502", "/button", profile, 4);
                remap_menu(target, menu).selected_text(menu).show_ui(ui, |ui| { ui.label("Choice"); })
            };
            let mut pos = egui::Pos2::ZERO;
            run_frame(&ctx, vec![], |ui| pos = show(ui, 0).response.rect.center());
            click_reports(&ctx, pos, |ui| show(ui, 0).response.clicked());
            run_frame(&ctx, vec![], |ui| assert!(show(ui, 0).inner.is_some(), "{menu} should open"));
            run_frame(&ctx, vec![], |ui| assert!(show(ui, 1).inner.is_none(), "{menu} followed the switch"));
        }
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn use_now_click_is_read_from_the_button_not_the_hover_only_scope() {
        let ctx = egui::Context::default();
        let mut rect = egui::Rect::NOTHING;
        run_frame(&ctx, vec![], |ui| {
            egui::CentralPanel::default().show(ui, |ui| {
                rect = use_now_button(ui, true, "hint").rect;
            });
        });
        assert!(rect.is_positive(), "the button should have a real rect");
        // enabled: the click registers (reading the scope's response instead — it only
        // senses hover — would never see it)
        let clicked = click_reports(&ctx, rect.center(), |ui| {
            egui::CentralPanel::default().show(ui, |ui| use_now_button(ui, true, "hint").clicked()).inner
        });
        assert!(clicked, "the button's own response must carry the click");
        // disabled: the same click must not activate
        let clicked = click_reports(&ctx, rect.center(), |ui| {
            egui::CentralPanel::default().show(ui, |ui| use_now_button(ui, false, "hint").clicked()).inner
        });
        assert!(!clicked, "a disabled Use now must not activate");
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn clicking_the_already_selected_profile_pill_still_reports_a_click() {
        let ctx = egui::Context::default();
        let mut rect = egui::Rect::NOTHING;
        run_frame(&ctx, vec![], |ui| {
            egui::CentralPanel::default().show(ui, |ui| {
                rect = profile_pill(ui, true, 0).rect;
            });
        });
        assert!(rect.is_positive());
        let clicked = click_reports(&ctx, rect.center(), |ui| {
            egui::CentralPanel::default().show(ui, |ui| profile_pill(ui, true, 0).clicked()).inner
        });
        assert!(clicked, "clicking the shown profile must still activate it, so a HID++ hardware switch can be reconciled");
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn button_names_are_common_then_model_specific_then_numbered() {
        let common = ["Left click", "Right click", "Wheel click", "Back (thumb)", "Forward (thumb)"];
        for (i, name) in common.iter().enumerate() {
            // the first five buttons are the same for every model
            assert_eq!(button_name("usb:046d:c08b:0", i as u32), *name);
            assert_eq!(button_name("usb:046d:c07f:0", i as u32), *name);
        }
        // the G502 gets its own names for buttons 6-11
        let g502 = "usb:046d:c08b:0";
        assert_eq!(button_name(g502, 5), "Sniper (thumb)");
        assert_eq!(button_name(g502, 10), "Wheel tilt left");
        // past the model-specific table it falls back to a plain number
        assert_eq!(button_name(g502, 11), "Extra button 7");
        // another model has no specific names at all
        assert_eq!(button_name("usb:046d:c07f:0", 6), "Extra button 2");
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn dpi_slider_picks_the_exact_step_or_the_top_when_above_all() {
        let steps = [400, 800, 1600];
        assert_eq!(dpi_slider_index(&steps, 800), 1);
        // above every step: the highest value, not the last slot
        assert_eq!(dpi_slider_index(&steps, 3200), 2);
        assert_eq!(dpi_slider_index(&[1600, 400, 800], 3200), 0);
        // between steps: the next one up, same as before
        assert_eq!(dpi_slider_index(&steps, 900), 2);
        // an exact step that isn't the first value >= dpi
        assert_eq!(dpi_slider_index(&[1600, 400, 800], 800), 2);
    }

    #[test]
    fn bug_report_url_fully_encodes_the_body() {
        let st = State {
            headset: Dev::Ok(audio::Headset {
                name: "A & B #1".into(),
                battery: audio::Battery::Level(42),
                sidetone: true,
                inactive_time: false,
                ..Default::default()
            }),
            cooler: Dev::Missing("x y".into()),
            ..Default::default()
        };
        let url = bug_report_url(&st);
        assert!(url.starts_with(&format!("{REPO}/issues/new?labels=bug&title=")));
        let body = url.split_once("body=").unwrap().1;
        // everything after body= is percent-encoded: no raw '&', '#' or space
        assert!(!body.contains(['&', '#', ' ']), "raw special char in {body}");
        let decoded = urlencoding::decode(body).unwrap();
        assert!(decoded.contains("Headset: A & B #1"), "{decoded}");
        assert!(decoded.contains("Cooler: unavailable (x y)"), "{decoded}");
        assert!(decoded.contains("Mic: loading"), "{decoded}");
        assert!(decoded.contains(VERSION), "{decoded}");
    }

    #[test]
    fn a_bluetooth_headset_name_stays_out_of_the_bug_report() {
        let headset = Dev::Ok(audio::Headset { name: "Anna's Buds".into(), bluetooth: true, ..Default::default() });
        let url = bug_report_url(&State { headset, ..Default::default() });
        let decoded = urlencoding::decode(&url).unwrap();
        assert!(!decoded.contains("Anna"), "{decoded}");
        assert!(decoded.contains("Headset: Bluetooth"), "{decoded}");
    }

    #[test]
    fn icon_rgba_is_size_by_size_rgba_with_some_visible_pixels() {
        assert_eq!(icon_rgba(16).len(), 16 * 16 * 4);
        let big = icon_rgba(64);
        assert_eq!(big.len(), 64 * 64 * 4);
        assert!(big.chunks(4).any(|px| px[3] != 0));
    }
}

#[cfg(test)]
mod angle_temp_tests {
    use super::*;

    /// One frame of the cooler page's rotation row: the cleanup runs inside the
    /// `add_enabled_ui` closure, and a drag stores its angle under the id it returned.
    fn rotation_frame(
        ctx: &egui::Context,
        outer: &mut Option<egui::Id>,
        inner: &mut Option<egui::Id>,
        draft: &mut Option<f32>,
        enabled: bool,
    ) {
        let out = ctx.run_ui(egui::RawInput::default(), |ui| {
            egui::CentralPanel::default().show(ui, |ui| {
                *outer = Some(ui.scope_id().with("angle"));
                ui.add_enabled_ui(enabled, |ui| {
                    let id = angle_temp_id(ui, enabled, &mut *draft);
                    *inner = Some(id);
                    if enabled {
                        ui.data_mut(|d| d.insert_temp(id, 90.0f32));
                    }
                });
            });
        });
        out.drop_without_applying_deltas();
    }

    /// A mid-drag temp stored under the rotation slider's child-scope id must be removed
    /// once the controls render disabled — and it must be the child id that is removed:
    /// egui derives the `add_enabled_ui` child scope as `parent.with("child")`, so the
    /// outer ui's `scope_id().with("angle")` is a different key the slider never writes.
    #[test]
    fn disabled_rotation_controls_drop_the_pending_angle_temp() {
        let ctx = egui::Context::default();
        let mut draft = Some(45.0f32);
        let mut outer = None;
        let mut inner = None;
        rotation_frame(&ctx, &mut outer, &mut inner, &mut draft, true); // the drag starts: the temp is stored
        assert_eq!(ctx.data(|d| d.get_temp::<f32>(inner.unwrap())), Some(90.0), "the temp persists across frames while enabled");
        rotation_frame(&ctx, &mut outer, &mut inner, &mut draft, true); // still enabled: the cleanup must not run
        assert_eq!(ctx.data(|d| d.get_temp::<f32>(inner.unwrap())), Some(90.0));
        rotation_frame(&ctx, &mut outer, &mut inner, &mut draft, false); // an upload starts mid-drag: disabled
        assert_ne!(outer, inner, "the child scope id must differ from the outer ui's");
        assert_eq!(ctx.data(|d| d.get_temp::<f32>(inner.unwrap())), None, "the pending angle temp must be gone");
        assert_eq!(draft, None, "the preview draft must be cleared too");
    }
}

#[cfg(test)]
mod dir_tests {
    use super::*;

    fn scratch(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("rig-hub-test-dir-{tag}-{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        // deterministic mode whatever the runner's umask is (a umask of 002 would make the
        // scratch dir group-writable, which the private-dir checks rightly refuse)
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&d, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        d
    }

    #[test]
    fn private_dir_uses_a_real_runtime_dir_untouched() {
        let run = scratch("run");
        let cache = scratch("cache");
        // a real XDG_RUNTIME_DIR is owner-only (0700); a scratch dir is created 0755, so set it
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&run, std::fs::Permissions::from_mode(0o700)).unwrap();
        }
        assert_eq!(private_dir_in(Some(run.clone()), Some(cache.clone())), Some(run.clone()));
        // nothing was created in the cache dir
        assert!(!cache.join("rig-hub").exists());
        let _ = std::fs::remove_dir_all(&run);
        let _ = std::fs::remove_dir_all(&cache);
    }

    #[test]
    fn private_dir_falls_back_to_cache_without_a_runtime_dir() {
        let cache = scratch("cache2");
        let dir = private_dir_in(None, Some(cache.clone())).unwrap();
        assert_eq!(dir, cache.join("rig-hub"));
        assert!(dir.is_dir());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&dir).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o700, "the fallback folder must be owner-only");
        }
        let _ = std::fs::remove_dir_all(&cache);
    }

    #[test]
    fn private_dir_ignores_an_unusable_runtime_dir() {
        // XDG_RUNTIME_DIR pointing nowhere or at a plain file can't be written: fall back,
        // so the widget's status file works again instead of failing writes forever
        let cache = scratch("cache3");
        let gone = cache.join("no-such-run-dir");
        assert_eq!(private_dir_in(Some(gone), Some(cache.clone())), Some(cache.join("rig-hub")));
        let file = scratch("file").join("plain");
        std::fs::write(&file, "").unwrap();
        assert_eq!(private_dir_in(Some(file), Some(cache.clone())), Some(cache.join("rig-hub")));
        assert_eq!(private_dir_in(None, Some(cache.clone())), Some(cache.join("rig-hub")));
        // no cache dir either: nowhere private to write
        assert_eq!(private_dir_in(None, None), None);
        let _ = std::fs::remove_dir_all(&cache);
    }

    #[cfg(unix)]
    #[test]
    fn private_dir_rejects_a_runtime_dir_others_can_write() {
        use std::os::unix::fs::PermissionsExt;
        let cache = scratch("cache4");
        // owner-only runtime dir: used as is (the normal /run/user/1000 case)
        let run = scratch("run700");
        std::fs::set_permissions(&run, std::fs::Permissions::from_mode(0o700)).unwrap();
        assert_eq!(private_dir_in(Some(run.clone()), Some(cache.clone())), Some(run.clone()));
        // group- or world-writable runtime dir: NOT used — this dir holds the KWin raise
        // script (which KWin executes) and the widget's status file, so another local user
        // must not be able to replace them; fall back to the owner-only cache folder
        for mode in [0o755, 0o770, 0o777, 0o702] {
            let loose = scratch(&format!("run{mode:o}"));
            std::fs::set_permissions(&loose, std::fs::Permissions::from_mode(mode)).unwrap();
            assert_eq!(
                private_dir_in(Some(loose), Some(cache.clone())),
                Some(cache.join("rig-hub")),
                "mode {mode:o} must fall back to the cache dir"
            );
        }
        let _ = std::fs::remove_dir_all(&cache);
    }

    #[cfg(unix)]
    #[test]
    fn private_dir_rejects_a_cache_dir_others_can_replace_entries_in() {
        use std::os::unix::fs::PermissionsExt;
        // the rig-hub folder's directory entry is only protected by its parent's mode:
        // a non-sticky group/other-writable cache dir would let another user swap the
        // folder (the KWin raise script in it is executed by KWin), so refuse it
        for mode in [0o775, 0o770, 0o777, 0o757] {
            let cache = scratch(&format!("cache{mode:o}"));
            std::fs::set_permissions(&cache, std::fs::Permissions::from_mode(mode)).unwrap();
            assert_eq!(private_dir_in(None, Some(cache.clone())), None, "non-sticky mode {mode:o} must be refused");
            let _ = std::fs::remove_dir_all(&cache);
        }
        // sticky like /tmp: owners can't replace each other's entries, so it is safe
        let cache = scratch("cache1777");
        std::fs::set_permissions(&cache, std::fs::Permissions::from_mode(0o1777)).unwrap();
        assert_eq!(private_dir_in(None, Some(cache.clone())), Some(cache.join("rig-hub")));
        let _ = std::fs::remove_dir_all(&cache);
    }

    #[cfg(unix)]
    #[test]
    fn private_dir_rejects_a_symlinked_cache_dir_or_rig_hub_folder() {
        use std::os::unix::fs::PermissionsExt;
        // a symlinked cache dir is not followed (symlink_metadata): the widget would read
        // through the link while we must not write through it
        let real = scratch("real-cache");
        let link = std::env::temp_dir().join(format!("rig-hub-test-cache-link-{}", std::process::id()));
        let _ = std::fs::remove_file(&link);
        std::os::unix::fs::symlink(&real, &link).unwrap();
        assert_eq!(private_dir_in(None, Some(link.clone())), None);
        let _ = std::fs::remove_file(&link);
        // a rig-hub that is a symlink must not be written or chmodded through
        let cache = scratch("cache-symlink-child");
        std::fs::set_permissions(&cache, std::fs::Permissions::from_mode(0o755)).unwrap();
        let target = scratch("symlink-target");
        std::os::unix::fs::symlink(&target, cache.join("rig-hub")).unwrap();
        assert_eq!(private_dir_in(None, Some(cache.clone())), None);
        let mode = std::fs::metadata(&target).unwrap().permissions().mode() & 0o777;
        assert_ne!(mode, 0o700, "the symlink target must not have been chmodded");
        let _ = std::fs::remove_dir_all(&cache);
        let _ = std::fs::remove_dir_all(&real);
        let _ = std::fs::remove_dir_all(&target);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn cpu_temp_rejects_nan_and_inf() {
        assert_eq!(parse_temp_milli("  45000\n"), Some(45000.0));
        assert_eq!(parse_temp_milli("-12000"), Some(-12000.0));
        assert_eq!(parse_temp_milli(""), None);
        assert_eq!(parse_temp_milli("garbage"), None);
        assert_eq!(parse_temp_milli("nan"), None);
        assert_eq!(parse_temp_milli("inf"), None);
        assert_eq!(parse_temp_milli("-inf"), None);
        assert_eq!(parse_temp_milli("1e999"), None);
    }
}

#[cfg(test)]
mod prop_tests {
    use super::*;
    use proptest::prelude::*;

    proptest! {
        #[test]
        fn ver_never_panics(s in any::<String>()) {
            let _ = ver(&s);
        }

        #[cfg(target_os = "linux")]
        #[test]
        fn parse_temp_milli_never_panics_and_is_finite_or_none(s in any::<String>()) {
            // hwmon text is kernel-provided: any parse result must be a finite reading
            let v = parse_temp_milli(&s);
            prop_assert!(v.is_none_or(|x| x.is_finite()), "{:?} gave {:?}", s, v);
        }

        #[test]
        fn ver_accepts_three_numbers_and_only_the_known_pre_release_kinds(
            a in any::<u32>(),
            b in any::<u32>(),
            c in any::<u32>(),
            pre in prop_oneof![Just(String::new()), Just("-alpha.1".to_string()), Just("-beta.2".to_string()), Just("-rc.3".to_string())],
        ) {
            let s = format!("{a}.{b}.{c}{pre}");
            prop_assert!(ver(&s).is_some());
        }

        #[test]
        fn is_newer_is_antisymmetric_and_never_true_for_equal(a in any::<String>(), b in any::<String>()) {
            prop_assert!(!(is_newer(&a, &b) && is_newer(&b, &a)));
            prop_assert!(!is_newer(&a, &a), "{:?} is never newer than itself", a);
        }

        #[test]
        fn is_newer_orders_pre_releases_below_their_release_and_numerically(
            n in 0..100u32,
            m in 0..100u32,
        ) {
            prop_assert_eq!(is_newer(&format!("1.0.0-alpha.{n}"), &format!("1.0.0-alpha.{m}")), n > m);
            prop_assert!(is_newer("1.0.0", "1.0.0-alpha.99"));
            prop_assert!(is_newer("1.0.0-rc.1", "1.0.0-beta.99"));
        }

        #[test]
        fn latest_tag_never_panics_and_only_returns_a_parseable_tag(headers in any::<String>()) {
            if let Some(tag) = latest_tag(&headers) {
                prop_assert!(ver(tag).is_some(), "unparseable tag {:?}", tag);
                prop_assert!(!tag.starts_with('v'), "leading v not stripped: {:?}", tag);
            }
        }

        #[test]
        fn latest_tag_extracts_a_valid_tag_from_a_redirect_header(
            a in any::<u32>(),
            b in any::<u32>(),
            c in any::<u32>(),
            pre in 0..100u32,
        ) {
            let tag = format!("{a}.{b}.{c}-alpha.{pre}");
            let headers = format!("HTTP/2 302\r\nlocation: https://github.com/x/y/releases/tag/v{tag}\r\n\r\n");
            prop_assert_eq!(latest_tag(&headers), Some(tag.as_str()));
        }

        #[test]
        fn wrap_angle_stays_inside_the_slider_range(a in any::<f32>()) {
            let w = wrap_angle(a);
            if a.is_finite() {
                prop_assert!((-180.0..=180.0).contains(&w), "{} wrapped to {}", a, w);
            } else {
                prop_assert_eq!(w, 0.0);
            }
        }

        #[test]
        fn battery_fill_never_leaves_the_track(track in 0.0f32..1e6, level in any::<u8>()) {
            let w = battery_fill_width(track, level);
            prop_assert!((0.0..=track).contains(&w), "track {} level {} -> {}", track, level, w);
        }

        #[test]
        fn percent_never_panics_and_stays_within_100_when_the_value_fits(
            v in any::<u32>(),
            max in any::<u32>(),
        ) {
            let p = percent(v, max);
            if max > 0 && v <= max {
                prop_assert!(p <= 100, "v={v} max={max} -> {p}");
            }
        }

        #[test]
        fn parse_args_never_panics(args in proptest::collection::vec(any::<String>(), 0..8)) {
            let _ = parse_args(args.into_iter());
        }
    }
}

#[cfg(all(test, unix))]
mod prop_tests_unix {
    use super::*;
    use proptest::prelude::*;

    proptest! {
        #[test]
        fn socket_path_in_never_panics(private in prop::option::of(any::<PathBuf>()), temp in any::<PathBuf>()) {
            let p = socket_path_in(private, temp);
            prop_assert!(p.ends_with("rig-hub.sock"));
        }
    }
}

#[cfg(all(test, target_os = "linux"))]
mod prop_tests_linux {
    use super::*;
    use proptest::prelude::*;

    proptest! {
        #[test]
        fn button_name_never_panics_and_is_never_empty(model in any::<String>(), i in any::<u32>()) {
            prop_assert!(!button_name(&model, i).is_empty());
        }

        #[test]
        fn dpi_slider_index_stays_inside_the_allowed_list(allowed in proptest::collection::vec(any::<u32>(), 0..10), dpi in any::<u32>()) {
            let i = dpi_slider_index(&allowed, dpi);
            if allowed.is_empty() {
                prop_assert_eq!(i, 0);
            } else {
                prop_assert!(i < allowed.len(), "index {} outside {} entries", i, allowed.len());
            }
        }
    }
}
