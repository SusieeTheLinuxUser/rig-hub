//! Shared state, settings, and one background thread per device. The UI only
//! reads `State` and sends commands; all device I/O happens here.

use crate::{audio, kraken};
#[cfg(target_os = "linux")]
use crate::{g535, sound};
use eframe::egui;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

// --------------------------------------------------------------- settings

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct HeadsetValues {
    pub sidetone: Option<u32>,
    pub idle_minutes: Option<u32>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    pub theme: String,
    pub close_to_tray: bool,
    pub notify_dpi: bool,
    pub notify_battery: bool,
    pub lcd_image: Option<PathBuf>,
    pub lcd_angle: f32,
    // headsetcontrol can't read these back, so we remember what was set. None = the user
    // never set it: the headset worker re-sends these on reconnect, and a fresh install
    // must not push default values onto the headset unasked
    pub headset_name: Option<String>,
    pub other_headsets: std::collections::BTreeMap<String, HeadsetValues>,
    pub sidetone: Option<u32>,
    pub idle_minutes: Option<u32>,
    pub eq_on: bool,
    /// the preset in use, built in or the user's own
    pub eq_preset: String,
    pub eq_custom: Vec<Preset>,
    /// program name -> preset while that program plays sound
    pub eq_apps: BTreeMap<String, String>,
    /// what the user switched on or off in the tray menu, by row key; the rest is up to the row
    pub tray_rows: BTreeMap<String, bool>,
    #[cfg(target_os = "linux")]
    pub lights: crate::lights::Lights,
}

/// One of the user's own equalizer presets: dB for each of the ten bands.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Preset {
    pub name: String,
    pub gains: [f32; 10],
}

/// The most one equalizer band can be raised or lowered, in dB.
pub const EQ_MAX: f32 = 12.0;

/// What the sliders show for a value the user never set (the headset's own defaults).
pub const DEFAULT_SIDETONE: u32 = 0;
pub const DEFAULT_IDLE_MINUTES: u32 = 10;

impl Default for Settings {
    fn default() -> Self {
        Self {
            theme: "Midnight".into(),
            close_to_tray: true,
            notify_dpi: true,
            notify_battery: true,
            lcd_image: None,
            lcd_angle: 0.0,
            headset_name: None,
            other_headsets: Default::default(),
            sidetone: None,
            idle_minutes: None,
            eq_on: false,
            eq_preset: FIRST_PRESET.into(),
            eq_custom: Vec::new(),
            eq_apps: BTreeMap::new(),
            tray_rows: BTreeMap::new(),
            #[cfg(target_os = "linux")]
            lights: Default::default(),
        }
    }
}

fn settings_path() -> Option<PathBuf> {
    Some(dirs::config_dir()?.join("rig-hub").join("settings.json"))
}

impl Settings {
    pub fn load() -> Self {
        match settings_path() {
            Some(p) => Self::load_from(&p),
            None => Default::default(),
        }
    }

    /// What load() does with a file it found: parse it field by field, or fall back to defaults.
    /// `load_from` instead of `load` so tests can point at a temp dir.
    fn load_from(path: &Path) -> Self {
        // Temp files from a crashed save sit next to the write target. For a
        // symlinked settings.json that is the target's directory, not the link's.
        clean_tmp(&settings_target(path).unwrap_or_else(|| path.to_path_buf()));
        // bytes, not read_to_string: a file with invalid UTF-8 is unparseable all the same
        // and must be kept as .bad before the next save overwrites it
        let Ok(bytes) = std::fs::read(path) else { return Default::default() };
        let text = String::from_utf8_lossy(&bytes).into_owned();
        if std::str::from_utf8(&bytes).is_err() {
            // lossy decoding may still parse (a bad byte inside a string), but it changed the data
            keep_bad_copy(path, &bytes);
        }
        // anything that isn't a JSON object can't be recovered field by field
        let Ok(v) = serde_json::from_str::<serde_json::Value>(&text) else {
            keep_bad_copy(path, &bytes);
            return Default::default();
        };
        let serde_json::Value::Object(map) = v else {
            keep_bad_copy(path, &bytes);
            return Default::default();
        };
        let (settings, dropped) = Self::parse_fields(map);
        if dropped {
            // the file was readable, but something in it was lost: keep the original so
            // what was dropped can be recovered by hand (first copy wins, like below)
            keep_bad_copy(path, &bytes);
        }
        settings
    }

    pub fn load_quiet_path() -> Option<Self> {
        Self::load_quiet(&settings_path()?)
    }

    // A save-time read must never sweep temp files or create a recovery copy.
    fn load_quiet(path: &Path) -> Option<Self> {
        let bytes = std::fs::read(path).ok()?;
        let map = serde_json::from_slice(&bytes).ok()?;
        Some(Self::parse_fields(map).0)
    }

    fn parse_fields(map: serde_json::Map<String, serde_json::Value>) -> (Self, bool) {
        // the normal case: every field is fine, so serde takes the whole struct
        if let Ok(s) = serde_json::from_value::<Self>(serde_json::Value::Object(map.clone())) {
            return (s.in_range(), false);
        }
        let mut s = Self::default();
        let mut dropped = false;
        // take one known field at a time: a wrong-typed (or null) one falls back to its
        // default while every good field survives. Unknown fields stay ignored.
        macro_rules! field {
            ($name:ident) => {
                match map.get(stringify!($name)).map(|v| serde_json::from_value::<_>(v.clone())) {
                    Some(Ok(value)) => s.$name = value,
                    Some(Err(_)) => dropped = true, // the default from Self::default() stands
                    None => {}
                }
            };
        }
        field!(theme);
        field!(close_to_tray);
        field!(notify_dpi);
        field!(notify_battery);
        field!(lcd_image);
        field!(lcd_angle);
        field!(headset_name);
        field!(other_headsets);
        field!(sidetone);
        field!(idle_minutes);
        field!(eq_on);
        field!(eq_preset);
        field!(eq_custom);
        field!(eq_apps);
        field!(tray_rows);
        #[cfg(target_os = "linux")]
        field!(lights);
        // A damaged model name is not a legacy file. Its values cannot
        // safely be assigned to whichever headset is detected next.
        if map.get("headset_name").is_some_and(|v| !v.is_null() && !v.is_string()) {
            s.sidetone = None;
            s.idle_minutes = None;
        }
        (s.in_range(), dropped)
    }

    /// Apply only fields changed since the baseline. The incoming edit wins conflicts.
    pub fn apply_changes(&mut self, baseline: &Self, incoming: &Self) {
        macro_rules! field {
            ($name:ident) => {
                if incoming.$name != baseline.$name {
                    self.$name.clone_from(&incoming.$name);
                }
            };
        }
        field!(theme);
        field!(close_to_tray);
        field!(notify_dpi);
        field!(notify_battery);
        field!(lcd_image);
        field!(lcd_angle);
        field!(eq_on);
        field!(eq_preset);
        field!(eq_custom);
        field!(eq_apps);
        field!(tray_rows);
        #[cfg(target_os = "linux")]
        field!(lights);
        // A second instance may be editing a different headset. Compare
        // values for the same model before deciding which fields changed.
        if incoming.headset_name == baseline.headset_name
            && incoming.other_headsets == baseline.other_headsets
            && incoming.sidetone == baseline.sidetone && incoming.idle_minutes == baseline.idle_minutes
        {
            return;
        }
        let mut before = baseline.clone();
        if let Some(name) = &incoming.headset_name {
            self.select_model(name);
            before.select_model(name);
        } else if self.headset_name.is_some() {
            // An unbound legacy edit cannot safely replace a named model.
            return;
        }
        if incoming.sidetone != before.sidetone {
            self.sidetone = incoming.sidetone;
        }
        if incoming.idle_minutes != before.idle_minutes {
            self.idle_minutes = incoming.idle_minutes;
        }
        for (name, values) in &incoming.other_headsets {
            if before.other_headsets.get(name) != Some(values) {
                self.other_headsets.insert(name.clone(), values.clone());
            }
        }
    }

    fn select_model(&mut self, name: &str) {
        if self.headset_name.as_deref() == Some(name) {
            return;
        }
        if let Some(previous) = self.headset_name.replace(name.to_owned()) {
            if self.sidetone.is_some() || self.idle_minutes.is_some() {
                self.other_headsets.insert(previous, HeadsetValues {
                    sidetone: self.sidetone,
                    idle_minutes: self.idle_minutes,
                });
            }
            let values = self.other_headsets.remove(name);
            self.sidetone = values.as_ref().and_then(|v| v.sidetone);
            self.idle_minutes = values.and_then(|v| v.idle_minutes);
        }
    }

    pub fn copy_headsets(&mut self, from: &Self) {
        self.headset_name.clone_from(&from.headset_name);
        self.other_headsets.clone_from(&from.other_headsets);
        self.sidetone = from.sidetone;
        self.idle_minutes = from.idle_minutes;
    }

    /// Values loaded from the file only fill the UI; only a user change is ever sent to
    /// the headset. An out-of-range sidetone/auto-off (hand edit, old scale) is dropped to
    /// "never set", not clamped to the maximum: these values also seed the confirmed
    /// values that `reapply` re-sends on a reconnect, so a clamped 500 would push the
    /// loudest sidetone onto the headset without the user touching anything.
    fn in_range(mut self) -> Self {
        for values in self.other_headsets.values_mut() {
            values.sidetone = values.sidetone.filter(|v| *v <= 128);
            values.idle_minutes = values.idle_minutes.filter(|v| *v <= 90);
        }
        self.sidetone = self.sidetone.filter(|v| *v <= 128);
        self.idle_minutes = self.idle_minutes.filter(|v| *v <= 90);
        for g in self.eq_custom.iter_mut().flat_map(|p| &mut p.gains) {
            *g = if g.is_finite() { g.clamp(-EQ_MAX, EQ_MAX) } else { 0.0 };
        }
        // up to alpha.7 there was a preset "Flat" that did nothing. The switch does that now
        if !self.eq_custom.iter().any(|p| p.name == "Flat") {
            self.eq_apps.values_mut().filter(|v| *v == "Flat").for_each(|v| *v = EQ_NONE.into());
            if self.eq_preset == "Flat" {
                let for_some = self.eq_for_some();
                self.eq_on &= for_some;
                self.eq_preset = if for_some { EQ_NONE } else { FIRST_PRESET }.into();
            }
        }
        self
    }

    /// A program on the list has a preset of its own.
    pub fn eq_for_some(&self) -> bool {
        self.eq_apps.values().any(|v| v != EQ_NONE)
    }

    /// True when the settings reached the disk. A full disk or a read-only config dir
    /// would otherwise fail silently forever; the UI shows a one-time notice on false.
    pub fn save(&self) -> bool {
        let Some(p) = settings_path() else { return false };
        // create_dir_all failing means the same thing as the write failing: false
        let _ = std::fs::create_dir_all(p.parent().unwrap());
        self.save_at(&p)
    }

    /// save() on an explicit path, so tests can use a temp dir. Atomic: a crash mid-write
    /// would otherwise leave a file `load` can't parse, and every setting would silently
    /// reset to its default. rename() would replace a symlinked settings.json (dotfiles)
    /// instead of its target, so the write goes to the resolved target: canonicalize when
    /// the target exists, otherwise read_link hops for a dangling link, which canonicalize
    /// fails on.
    fn save_at(&self, path: &Path) -> bool {
        let Some(p) = settings_target(path) else { return false };
        let Ok(body) = serde_json::to_string_pretty(self) else { return false };
        crate::write_atomic(&p, &body, true)
    }
}

/// The file a settings write actually replaces. Follows a symlinked
/// settings.json (dotfiles) to its target, including a dangling link.
/// None when the chain cycles or is too long: the caller must not replace a link.
fn settings_target(path: &Path) -> Option<PathBuf> {
    let mut p = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    for _ in 0..40 {
        if !p.is_symlink() {
            return Some(p);
        }
        let next = std::fs::read_link(&p).ok()?;
        p = if next.is_absolute() {
            next
        } else {
            p.parent().unwrap_or(Path::new(".")).join(next)
        };
    }
    None
}

/// A crash mid-write leaves a temp file next to the write target forever (that's
/// write_atomic's per-process temp name, main.rs `tmp_path`). On load, sweep the ones whose
/// pid isn't ours — ours may belong to a write happening right now. Another pid may be a
/// second instance saving right now too (no exclusive access), so only files untouched for
/// a minute go; a save takes milliseconds. Only that exact name pattern is touched: same
/// stem or full file name, `.tmp.`, a numeric pid, a regular file. write_atomic's temp
/// replaces the last extension (settings.json -> settings.tmp.<pid>), so a write of
/// settings.json.bad leaves settings.json.tmp.<pid>: both patterns are swept.
const STALE_TMP: Duration = Duration::from_secs(60);

fn clean_tmp(path: &Path) {
    let (Some(name), Some(stem)) = (path.file_name(), path.file_stem()) else { return };
    let prefixes = [format!("{}.tmp.", stem.to_string_lossy()), format!("{}.tmp.", name.to_string_lossy())];
    let me = std::process::id();
    let Ok(entries) = std::fs::read_dir(path.parent().unwrap_or(Path::new("."))) else { return };
    for e in entries.flatten() {
        let file_name = e.file_name();
        let fname = file_name.to_string_lossy();
        let Some(pid) = prefixes
            .iter()
            .find_map(|p| fname.strip_prefix(p))
            .and_then(|p| p.parse::<u32>().ok())
        else {
            continue;
        };
        if pid != me {
            // regular files only: never a directory or a symlink that happens to match
            let old = e.metadata().and_then(|m| m.modified()).is_ok_and(|t| t.elapsed().is_ok_and(|age| age > STALE_TMP));
            if old && e.file_type().is_ok_and(|t| t.is_file()) {
                let _ = std::fs::remove_file(e.path());
            }
        }
    }
}

/// An unparseable settings.json (half-written by a crash, hand-edit typo) falls back to
/// defaults, and the next save would overwrite the file — the user's settings would be gone
/// for good. Keep the first unreadable copy next to the file as settings.json.bad so it can
/// be recovered by hand; a later bad file never replaces it, because the first copy is the
/// user's own file and the later ones are ours. A symlinked settings.json (dotfiles) gets
/// its copy next to the link, not into the dotfiles target.
fn keep_bad_copy(path: &Path, bytes: &[u8]) {
    let Some(name) = path.file_name() else { return };
    let mut name = name.to_os_string();
    name.push(".bad");
    let bad = path.with_file_name(name);
    if bad.exists() {
        return;
    }
    let _ = crate::write_atomic(&bad, bytes, true);
}

// ------------------------------------------------------------------ state

#[derive(Default)]
pub enum Dev<T> {
    #[default]
    Loading,
    Missing(String),
    Ok(T),
}

impl<T> Dev<T> {
    pub fn ok(&self) -> Option<&T> {
        match self {
            Dev::Ok(t) => Some(t),
            _ => None,
        }
    }
}

pub struct Cooler {
    pub name: &'static str,
    /// None = lcd_info failed; the slider must not invent 100%
    pub brightness: Option<u8>,
}

pub struct Mic {
    pub card: String,
    pub monitor: Option<audio::Level>, // 'Mic' playback = hear yourself
    pub gain: Option<audio::Level>,    // 'Mic' capture, switch = not muted
    pub speaker: Option<audio::Level>, // headphone jack volume
}

pub struct Toast {
    pub text: String,
    pub error: bool,
    pub at: Instant,
    /// set by the UI once the toast has been rendered; an undisplayed error is never replaced
    pub shown: bool,
}

#[derive(Default)]
pub struct State {
    pub settings: Settings,
    pub cooler: Dev<Cooler>,
    /// from the kernel driver, so also there when the LCD can't be opened or the model has none (X53)
    pub liquid: Option<kraken::Status>,
    pub cpu_c: Option<f32>,
    #[cfg(target_os = "linux")]
    pub mouse: Dev<crate::mouse::Mouse>,
    #[cfg(target_os = "linux")]
    pub mouse_trial: Option<MouseTrial>,
    /// live DPI stage from the mouse itself (HID++), if readable
    pub dpi_stage: Option<u8>,
    /// the ratbag profile index a HID++ profile reading resolved to, if readable. ratbagd's
    /// IsActive doesn't follow the mouse's own profile button, so the DPI readouts pick the
    /// profile by this index and fall back to IsActive when it's None
    pub hid_profile: Option<u32>,
    /// plugged in now, then the ones seen since startup that are gone
    #[cfg(target_os = "linux")]
    pub keyboards: Dev<Vec<crate::keyboard::Keyboard>>,
    /// the XKB options KDE has switched on, remaps among them; Missing = can't change keys here
    #[cfg(target_os = "linux")]
    pub xkb: Dev<Vec<String>>,
    /// the Keychron keyboard with its settings. The UI edits `cfg` in place;
    /// the worker writes it on `Save` and then moves `saved` along. Missing("") = none there.
    #[cfg(target_os = "linux")]
    pub keychron: Dev<crate::via::Live>,
    /// when the UI last asked for the keys being pressed; the worker stops soon after
    #[cfg(target_os = "linux")]
    pub kc_watch: Option<Instant>,
    /// key presses since the UI last took them: (when, key, down)
    #[cfg(target_os = "linux")]
    pub kc_events: Vec<(Instant, usize, bool)>,
    /// None = no keyboard on the cable yet whose firmware could be looked up
    #[cfg(target_os = "linux")]
    pub kc_firmware: Option<KcFirmware>,
    #[cfg(target_os = "linux")]
    pub lights: crate::lights::Engine,
    pub headset: Dev<audio::Headset>,
    /// Manual HeadsetControl edits when direct G535 reads are unavailable.
    /// These never enter the saved settings or the reconnect queue.
    pub g535_fallback: HeadsetValues,
    /// connected earbuds that tell left, right and case apart, with their Bluetooth address
    #[cfg(target_os = "linux")]
    pub buds: Option<(String, audio::Buds)>,
    /// the headset as a sound device: volume, mic, codec
    #[cfg(target_os = "linux")]
    pub sound: Option<sound::Sound>,
    /// programs playing something right now, for the per-game equalizer
    #[cfg(target_os = "linux")]
    pub playing: Vec<String>,
    /// why the equalizer isn't running although it's switched on
    #[cfg(target_os = "linux")]
    pub eq_error: Option<String>,
    /// per-field counters of the newest stored slider edit: the UI bumps one on every save
    /// and the headset command carries it, so a rejected write reverts the stored value only
    /// while it is still the newest edit for that field (not merely when the value repeats)
    pub sidetone_seq: u64,
    pub idle_seq: u64,
    /// the last value the headset confirmed per field, seeded from Settings once at startup
    /// (State::new) and then owned by the headset worker, which updates them on every accepted
    /// write. Kept in State rather than a worker local so a crashed-and-restarted worker keeps
    /// them: Settings may hold a still-pending edit that the headset never confirmed.
    pub conf_sidetone: Option<u32>,
    pub conf_idle: Option<u32>,
    /// everything else with a battery, from UPower
    pub batteries: Vec<audio::PowerDevice>,
    pub mic: Dev<Mic>,
    /// Desired capture switch while a click is pending. The mixer owns gain.on.
    pub mic_mute_pending: Option<bool>,
    /// newest mute click; an older mic_done must not clear mic_mute_pending
    pub mic_mute_seq: u64,
    pub busy: Option<&'static str>,
    /// the mouse is being written; unlike `busy` an LCD upload can't overwrite it
    #[cfg(target_os = "linux")]
    pub mouse_saving: bool,
    /// an LCD image/rotation upload is queued or running. Set by the UI when it sends one,
    /// cleared by the cooler worker in the same update that stores the result, so rotation
    /// and image picking never read a stale `lcd_angle` (`busy` is shared with the mouse).
    pub lcd_pending: bool,
    /// the cooler worker has taken the pending upload off the channel and is running it. A
    /// worker crash clears `lcd_pending` only then; an upload still queued survives the
    /// restart and keeps the controls locked until it's done.
    pub lcd_running: bool,
    pub toast: Option<Toast>,
    /// newest release tag, when GitHub has one this build doesn't (checked at startup and once a day)
    pub update: Option<String>,
    pub update_check: UpdateCheck,
}

/// The Keychron's firmware version, and the newest one on Keychron's site.
#[cfg(target_os = "linux")]
#[derive(Clone, Debug, PartialEq)]
pub struct KcFirmware {
    pub have: [u16; 3],
    pub newest: Option<[u16; 3]>,
    pub check: UpdateCheck,
}

#[cfg(target_os = "linux")]
impl KcFirmware {
    /// The newer version, if there is one.
    pub fn newer(&self) -> Option<String> {
        self.newest.filter(|n| *n > self.have).map(|[a, b, c]| format!("{a}.{b}.{c}"))
    }
}

/// How the newest check for an update went.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub enum UpdateCheck {
    #[default]
    Running,
    Done,
    Failed,
}

pub type Shared = Arc<Mutex<State>>;

impl State {
    /// Legacy files have no model. Keep their existing reconnect behavior
    /// once, then remember the name reported by HeadsetControl.
    fn select_headset(&mut self, name: &str) -> bool {
        let settings = &mut self.settings;
        if settings.headset_name.as_deref() == Some(name) {
            return false;
        }
        if settings.headset_name.is_some() {
            settings.sidetone = self.conf_sidetone;
            settings.idle_minutes = self.conf_idle;
            self.sidetone_seq += 1;
            self.idle_seq += 1;
        }
        settings.select_model(name);
        self.conf_sidetone = settings.sidetone;
        self.conf_idle = settings.idle_minutes;
        true
    }

    /// The initial State: the confirmed headset values are seeded from the loaded Settings
    /// exactly once, here at startup. From then on the headset worker owns them (it updates
    /// them on every accepted write), so a worker restart re-reads the confirmed values —
    /// never the current Settings, which may hold a still-pending edit from before a crash.
    pub fn new(settings: Settings) -> Self {
        let conf_sidetone = settings.sidetone;
        let conf_idle = settings.idle_minutes;
        Self { settings, conf_sidetone, conf_idle, ..Default::default() }
    }
}

/// Repaints whichever window is open; on Linux closing to the tray destroys the window and reopening makes a new one.
#[derive(Clone, Default)]
pub struct Context(Arc<Mutex<egui::Context>>);

impl Context {
    pub fn set(&self, ctx: &egui::Context) {
        *self.0.lock().unwrap_or_else(|e| e.into_inner()) = ctx.clone();
    }

    pub fn request_repaint(&self) {
        self.0.lock().unwrap_or_else(|e| e.into_inner()).request_repaint();
    }
}

/// Lock the shared state, recovering from poisoning: a thread that panics while holding the
/// guard poisons the mutex, and `unwrap` would then panic every other worker and the UI on
/// their next lock — one panic would kill the whole app even though `go` restarts the
/// panicking worker. The data behind the guard is still usable (the panic happened after the
/// mutation), so take it instead of panicking again.
pub fn lock_state(st: &Shared) -> MutexGuard<'_, State> {
    st.lock().unwrap_or_else(|e| e.into_inner())
}

pub fn update(st: &Shared, ctx: &Context, f: impl FnOnce(&mut State)) {
    f(&mut lock_state(st));
    ctx.request_repaint();
}

/// A toast expires only once it has been displayed (`shown`, set on a visible paint) and only
/// while idle: while `busy` is set the toast renders below the spinner, so it must not expire
/// unseen (an upload error stays visible through a long upload or a tray-hidden window).
pub fn toast_expired(t: &Toast, busy: bool) -> bool {
    !busy && t.shown && t.at.elapsed() > Duration::from_secs(if t.error { 8 } else { 3 })
}

/// How long a displayed error stays up before a newer message may replace it.
const ERROR_READ: Duration = Duration::from_secs(3);

/// Set a toast. An error that has not been displayed yet is preserved: the new message is
/// folded into it and its timer refreshed, so neither the prior error nor the fresh result
/// is lost, and the error is still shown even if rendering was delayed past its lifetime
/// (modal picker dialog, hidden window, or the worker finishing before the next frame).
/// An error that has only just been displayed is kept the same way for ERROR_READ: the next
/// queued command can succeed a few frames later, and its "done" would wipe the failure.
/// Added text counts as not displayed until the next paint, so it can't be replaced unseen.
pub fn set_toast(s: &mut State, text: impl Into<String>, error: bool) {
    let text = text.into();
    match &mut s.toast {
        Some(t) if t.error && (!t.shown || t.at.elapsed() < ERROR_READ) => {
            // errors can pile up for hours while the window is hidden
            if t.text.len() < 2000 && !t.text.contains(&text) {
                t.text.push_str("; ");
                t.text.push_str(&text);
                t.shown = false;
            }
            t.at = Instant::now();
        }
        _ => s.toast = Some(Toast { text, error, at: Instant::now(), shown: false }),
    }
}

pub fn toast(st: &Shared, ctx: &Context, text: impl Into<String>, error: bool) {
    update(st, ctx, |s| set_toast(s, text, error));
}

/// Report the result of a user action as a toast.
fn report(st: &Shared, ctx: &Context, r: anyhow::Result<()>, ok: &str) {
    match r {
        Ok(()) => toast(st, ctx, ok, false),
        Err(e) => toast(st, ctx, format!("{e:#}"), true),
    }
}

/// Linux desktops read a notification's text as simple markup, so a name from a device must
/// not bring its own.
fn plain(name: &str) -> String {
    if cfg!(target_os = "linux") { name.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;") } else { name.to_string() }
}

pub fn notify(summary: &str, body: &str) {
    let _ = notify_rust::Notification::new()
        .appname("Rig Hub")
        .icon("rig-hub")
        .summary(summary)
        .body(body)
        .show();
}

// --------------------------------------------------------------- commands

pub enum CoolerCmd {
    Brightness(u8),
    Liquid,
    Show(PathBuf, f32),
}

#[cfg(target_os = "linux")]
pub enum MouseCmd {
    /// all edits in one write. true = a risky one: undone again unless `Keep` follows in time
    Save(String, crate::mouse::Edits, bool),
    Keep,
    Undo,
    Activate(String, zbus::OwnedObjectPath, &'static str),
    /// answered when everything sent before it is done
    Done(std::sync::mpsc::Sender<()>),
}

/// How long someone has to say that the mouse still works after a risky change.
#[cfg(target_os = "linux")]
const TRIAL: Duration = Duration::from_secs(15);

/// A risky change that is on the mouse, and how to take it back. It lives in State so that it
/// survives a crash of the worker.
#[cfg(target_os = "linux")]
#[derive(Clone)]
pub struct MouseTrial {
    model: String,
    undo: crate::mouse::Edits,
    /// what was saved, to send again when it is kept after a failed undo
    kept: crate::mouse::Edits,
    pub until: Instant,
    /// undoing failed this often
    fails: u32,
}

#[cfg(target_os = "linux")]
pub enum KeychronCmd {
    /// look for the keyboard, or read it again
    Load,
    /// show the edited lights on the keyboard; they are gone after unplugging
    Preview,
    /// write all edits and keep them
    Save,
    /// every key as Keychron ships it
    ResetKeys,
    /// `kc_watch` was just set
    Watch,
}

#[cfg(target_os = "linux")]
pub enum KeyboardCmd {
    /// (key, the XKB option with its new job; None = its normal one)
    Set(&'static crate::keyboard::Key, Option<&'static str>),
    /// every key back to normal
    Reset,
}

/// The new value. If the headset rejects it, the worker puts the last value the headset
/// confirmed back into settings.
pub enum HeadsetCmd {
    /// (model, edit seq, value): the seq is the field's counter in State at save time, so a rejected
    /// write reverts the stored value only when no newer edit superseded it
    Sidetone(String, u64, u32),
    Idle(String, u64, u32),
    /// for a headset that keeps its settings itself (G535): nothing is stored here
    #[cfg(target_os = "linux")]
    Live(g535::Knob, u8),
}

pub struct MicCmd {
    /// ALSA card selected when the user made the edit.
    pub card: String,
    pub control: &'static str,
    pub direction: &'static str,
    pub value: String,
    /// mute clicks only: the newest click's number, so an older command cannot clear a later pending mute
    pub seq: u64,
}

#[derive(Clone)]
pub struct Workers {
    pub cooler: Sender<CoolerCmd>,
    #[cfg(target_os = "linux")]
    pub mouse: Sender<MouseCmd>,
    #[cfg(target_os = "linux")]
    pub keyboard: Sender<KeyboardCmd>,
    #[cfg(target_os = "linux")]
    pub keychron: Sender<KeychronCmd>,
    #[cfg(target_os = "linux")]
    pub lights: Sender<crate::lights::Cmd>,
    pub headset: Sender<HeadsetCmd>,
    #[cfg(target_os = "linux")]
    /// (the sink the page showed, what to do): an edit never lands on another headset
    pub sound: Sender<(String, sound::Cmd)>,
    pub mic: Sender<MicCmd>,
}

// `busy` is one shared field; a crashed worker's reset clears only its own marker, so a
// headset panic can't re-enable the LCD controls mid-upload.
const LCD_BUSY: &str = "Uploading to the LCD…";
const MOUSE_BUSY: &str = "Saving to the mouse…";
#[cfg(target_os = "linux")]
const KEYCHRON_BUSY: &str = "Saving to the keyboard…";

#[cfg(target_os = "linux")]
fn finish_keychron_save(s: &mut State) {
    if s.busy == Some(KEYCHRON_BUSY) {
        s.busy = s.lcd_running.then_some(LCD_BUSY);
    }
}

/// One device worker thread. Only the worker ever moves its device out of `Loading`, so a
/// panic in it would leave that page on "Looking for the device…" forever: the run is
/// wrapped in `catch_unwind`, the device is marked Missing (like "not found") and the
/// worker starts from scratch. `f` borrows the receiver (a `Receiver` can't be cloned), so
/// it survives a panicking run and commands sent meanwhile queue up for the restart.
/// A worker only returns on its own when its channel is gone (app shutting down).
fn go<C: Send + 'static>(
    name: &str,
    st: &Shared,
    ctx: &Context,
    reset: fn(&mut State),
    f: fn(Shared, Context, &Receiver<C>),
) -> Sender<C> {
    let (tx, rx) = channel();
    let (st, ctx) = (st.clone(), ctx.clone());
    std::thread::Builder::new().name(name.into()).spawn(move || {
        while std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| f(st.clone(), ctx.clone(), &rx))).is_err() {
            update(&st, &ctx, reset);
            std::thread::sleep(Duration::from_secs(1));
        }
    })
    .unwrap();
    tx
}

/// A command the worker cannot run (no cooler) is dropped. A dropped upload is no longer
/// pending, and it must still be reported: a picker selection is never lost silently.
/// Other dropped commands leave a queued upload alone but still say the cooler is gone.
fn dropped(st: &Shared, ctx: &Context, cmd: &CoolerCmd) {
    if matches!(cmd, CoolerCmd::Show(..)) {
        update(st, ctx, |s| s.lcd_pending = false);
        toast(st, ctx, "Cooler is not connected; the image was not uploaded.", true);
    } else {
        not_connected(st, ctx, "Cooler");
    }
}

/// A command for a device that isn't there is dropped; say so instead of vanishing.
fn not_connected(st: &Shared, ctx: &Context, what: &str) {
    toast(st, ctx, format!("{what} is not connected; the command was dropped."), true);
}

fn cooler_reset(s: &mut State) {
    s.cooler = Dev::Missing("The cooler worker crashed; restarting it.".into());
    // the crashed upload is gone; one still queued runs after the restart and clears it then
    if std::mem::take(&mut s.lcd_running) {
        s.lcd_pending = false;
    }
    if s.busy == Some(LCD_BUSY) {
        s.busy = None;
    }
}

pub fn spawn(st: Shared, ctx: Context) -> Workers {
    let cooler = go(
        "cooler",
        &st,
        &ctx,
        cooler_reset,
        cooler,
    );
    #[cfg(target_os = "linux")]
    let mouse = go(
        "mouse",
        &st,
        &ctx,
        |s| {
            s.mouse = Dev::Missing("The mouse worker crashed; restarting it.".into());
            s.dpi_stage = None; // the next mouse may not report one
            s.hid_profile = None;
            s.mouse_saving = false;
            if s.busy == Some(MOUSE_BUSY) {
                s.busy = s.lcd_running.then_some(LCD_BUSY);
            }
        },
        mouse,
    );
    #[cfg(target_os = "linux")]
    let keyboard = go(
        "keyboard",
        &st,
        &ctx,
        |s| {
            s.keyboards = Dev::Missing("The keyboard worker crashed; restarting it.".into());
        },
        keyboard,
    );
    #[cfg(target_os = "linux")]
    let keychron = go(
        "keychron",
        &st,
        &ctx,
        |s| {
            s.keychron = Dev::Missing("The Keychron worker crashed.".into());
            finish_keychron_save(s);
        },
        keychron,
    );
    #[cfg(target_os = "linux")]
    let lights = go(
        "lights",
        &st,
        &ctx,
        |s| s.lights = crate::lights::Engine::Failed("The lights worker crashed; restarting it.".into()),
        crate::lights::worker,
    );
    let headset = go(
        "headset",
        &st,
        &ctx,
        |s| {
            s.headset = Dev::Missing("The headset worker crashed; restarting it.".into());
        },
        headset,
    );
    #[cfg(target_os = "linux")]
    let sound = go(
        "sound",
        &st,
        &ctx,
        |s| {
            s.sound = None;
            s.eq_error = Some("The sound worker crashed; restarting it.".into());
        },
        sound_worker,
    );
    let mic = go(
        "mic",
        &st,
        &ctx,
        |s| {
            s.mic = Dev::Missing("The microphone worker crashed; restarting it.".into());
            s.mic_mute_pending = None;
        },
        mic,
    );
    #[cfg(target_os = "linux")]
    let _: Sender<()> = go("earbuds", &st, &ctx, |s| s.buds = None, earbuds);
    #[cfg(target_os = "linux")]
    let _: Sender<()> = go(
        "sensors",
        &st,
        &ctx,
        |s| {
            s.cpu_c = None; // unknown, not the last reading forever
            s.liquid = None;
        },
        sensors,
    );
    // at startup and once a day, since the app can sit in the tray for weeks; a failure only
    // shows on the Settings page (curl missing, offline, odd output)
    {
        let (st, ctx) = (st.clone(), ctx.clone());
        let _ = std::thread::Builder::new().name("update".into()).spawn(move || {
            loop {
                check_update(&st, &ctx);
                #[cfg(target_os = "linux")]
                check_firmware(&st, &ctx);
                std::thread::sleep(Duration::from_secs(24 * 60 * 60));
            }
        });
    }
    Workers {
        cooler,
        #[cfg(target_os = "linux")]
        mouse,
        #[cfg(target_os = "linux")]
        keyboard,
        #[cfg(target_os = "linux")]
        keychron,
        #[cfg(target_os = "linux")]
        lights,
        headset,
        #[cfg(target_os = "linux")]
        sound,
        mic,
    }
}

/// Ask GitHub where /releases/latest redirects and compare that tag with this build. No HTTP
/// client here: curl ships with Linux and Windows 10+. Not the API — it allows 60 req/hour.
pub fn check_update(st: &Shared, ctx: &Context) {
    update(st, ctx, |s| s.update_check = UpdateCheck::Running);
    // audio::command also sets CREATE_NO_WINDOW on Windows, so no black window flashes
    let mut curl = audio::command("curl");
    curl.args(["-sSI", "--max-time", "10"]).arg(format!("{}/releases/latest", crate::REPO));
    let out = audio::output_with_timeout(curl, Duration::from_secs(15));
    let headers = out.map(|o| String::from_utf8_lossy(&o.stdout).into_owned()).unwrap_or_default();
    let (found, result) = update_result(&headers, env!("CARGO_PKG_VERSION"));
    update(st, ctx, |s| {
        s.update_check = result;
        // a failed check doesn't take back an update found earlier
        if found.is_some() {
            s.update = found;
        }
    });
}

/// Ask Keychron's site for the newest firmware of the keyboard on the cable. It learns which model
/// that is, nothing else.
#[cfg(target_os = "linux")]
pub fn check_firmware(st: &Shared, ctx: &Context) {
    let Some((board, have)) = crate::via::plugged() else { return };
    update(st, ctx, |s| {
        let newest = s.kc_firmware.take().and_then(|f| f.newest);
        s.kc_firmware = Some(KcFirmware { have, newest, check: UpdateCheck::Running });
    });
    let mut curl = audio::command("curl");
    curl.args(["-sSf", "--proto", "=https", "--max-time", "10", "--max-filesize", "1000000"]).arg(board.firmware_url());
    let found = audio::output_with_timeout(curl, Duration::from_secs(15)).ok().and_then(|o| board.newest_firmware(&o.stdout));
    update(st, ctx, |s| {
        if let Some(f) = &mut s.kc_firmware {
            // a failed check doesn't take back an update found earlier
            f.newest = found.or(f.newest);
            f.check = if found.is_some() { UpdateCheck::Done } else { UpdateCheck::Failed };
        }
    });
}

/// (the newer version, if any, how the check went)
fn update_result(headers: &str, current: &str) -> (Option<String>, UpdateCheck) {
    match crate::latest_tag(headers) {
        Some(tag) => (crate::is_newer(tag, current).then(|| tag.to_string()), UpdateCheck::Done),
        None => (None, UpdateCheck::Failed),
    }
}

// ---------------------------------------------------------------- sensors

/// Temperatures and fan speeds from the kernel, every 2 s. Not part of the cooler worker: that
/// one is busy for up to a minute while it converts and uploads a long GIF, and the frozen
/// numbers would still look live in the window, the tray and the widget. Takes no commands.
#[cfg(target_os = "linux")]
fn sensors(st: Shared, ctx: Context, _: &Receiver<()>) {
    loop {
        let status = kraken::status().ok();
        let cpu = crate::cpu_temp();
        update(&st, &ctx, |s| {
            s.cpu_c = cpu;
            s.liquid = status;
        });
        std::thread::sleep(Duration::from_secs(2));
    }
}

// ----------------------------------------------------------------- cooler

fn cooler(st: Shared, ctx: Context, rx: &Receiver<CoolerCmd>) {
    let mut api = hidapi::HidApi::new().ok();
    let mut kraken: Option<kraken::Kraken> = None;
    let mut lcd_retry_fails = 0u32;
    let mut lcd_retry_at: Option<Instant> = None;
    loop {
        if kraken.is_none() {
            let mut why = "No NZXT Kraken Z / Elite / Plus found.".to_string();
            if let Some(api) = api.as_mut() {
                let _ = api.refresh_devices();
                match kraken::Kraken::open(api) {
                    Ok(k) => kraken = k,
                    Err(e) => why = cant_open(&e),
                }
            }
            let brightness = kraken.as_ref().and_then(|k| k.lcd_info().ok().map(|i| i.0));
            if kraken.is_some() && brightness.is_none() {
                lcd_retry_fails = 1;
                lcd_retry_at = Some(Instant::now() + lcd_info_backoff(lcd_retry_fails));
            } else {
                lcd_retry_fails = 0;
                lcd_retry_at = None;
            }
            let dev = match &kraken {
                Some(k) => Dev::Ok(Cooler { name: k.name, brightness }),
                None => Dev::Missing(why),
            };
            update(&st, &ctx, |s| s.cooler = dev);
        }
        let cmd = match rx.recv_timeout(Duration::from_secs(2)) {
            Ok(cmd) => cmd,
            Err(RecvTimeoutError::Timeout) => {
                // an unplugged cooler must not stay "connected" until a command fails:
                // check the USB bus on every idle tick and drop the handle when it's gone
                let gone = match (api.as_mut(), kraken.as_ref()) {
                    (Some(api), Some(k)) => !k.present(api),
                    _ => false,
                };
                if gone {
                    kraken = None; // reopen (and mark Missing) on the next round
                    lcd_retry_fails = 0;
                    lcd_retry_at = None;
                } else if let Some(k) = &kraken
                    && matches!(&lock_state(&st).cooler, Dev::Ok(c) if c.brightness.is_none())
                    && lcd_retry_at.is_none_or(|t| Instant::now() >= t)
                {
                    // a transient lcd_info failure must not hide the slider until reopen.
                    // a hung read can take 12 s, so failed retries wait 30 s, then 60 s:
                    // otherwise uploads and unplug checks sit behind that wait every idle tick
                    match k.lcd_info() {
                        Ok((b, _)) => {
                            lcd_retry_fails = 0;
                            lcd_retry_at = None;
                            update(&st, &ctx, |s| {
                                if let Dev::Ok(c) = &mut s.cooler {
                                    c.brightness = Some(b);
                                }
                            });
                        }
                        Err(_) => {
                            lcd_retry_fails = lcd_retry_fails.saturating_add(1);
                            lcd_retry_at = Some(Instant::now() + lcd_info_backoff(lcd_retry_fails));
                        }
                    }
                }
                continue;
            }
            Err(RecvTimeoutError::Disconnected) => return,
        };
        let Some(k) = &kraken else {
            dropped(&st, &ctx, &cmd);
            continue;
        };
        let r = match cmd {
            CoolerCmd::Brightness(pct) => {
                let r = k.set_brightness(pct);
                update(&st, &ctx, |s| brightness_done(s, &r, pct));
                r.map(|()| "Brightness set")
            }
            CoolerCmd::Liquid => {
                let r = k.show_liquid();
                update(&st, &ctx, |s| lcd_done(s, &r, None, false));
                r.map(|()| "Showing liquid temperature")
            }
            CoolerCmd::Show(path, angle) => {
                update(&st, &ctx, |s| {
                    // Mouse and keyboard saves hand the spinner back when they finish.
                    if s.busy.is_none() || s.busy == Some(LCD_BUSY) {
                        s.busy = Some(LCD_BUSY);
                    }
                    s.lcd_running = true;
                });
                let up = if kraken::is_gif(&path) { k.show_gif(&path, angle) } else { k.show_image(&path, angle) };
                let wiped = up.wiped;
                let r = up.r;
                // one update, so the UI never sees the controls free with the old image/angle
                update(&st, &ctx, |s| {
                    lcd_done(s, &r, Some(path.clone()), wiped);
                    angle_done(s, &r, angle);
                    if s.busy == Some(LCD_BUSY) {
                        s.busy = None;
                    }
                    s.lcd_pending = false;
                    s.lcd_running = false;
                });
                r.map(|()| "LCD updated").map_err(|e| {
                    if wiped {
                        // the old image was deleted (liquid-mode wipe, or slot 0 freed when every
                        // slot was full); the error itself says which, and how far it got
                        anyhow::anyhow!("{e:#} — the previous image may no longer be shown on the LCD")
                    } else {
                        e
                    }
                })
            }
        };
        match r {
            Ok(msg) => toast(&st, &ctx, msg, false),
            Err(e) => {
                toast(&st, &ctx, format!("Cooler: {e:#}"), true);
                kraken = None; // reopen next round in case it was unplugged
                lcd_retry_fails = 0;
                lcd_retry_at = None;
            }
        }
    }
}

/// The slider moves to `pct` only when the device accepted it, so it never shows a
/// brightness the cooler refused.
fn brightness_done(st: &mut State, r: &anyhow::Result<()>, pct: u8) {
    if r.is_ok()
        && let Dev::Ok(c) = &mut st.cooler
    {
        c.brightness = Some(pct);
    }
}

/// `settings.lcd_image` moves to what the LCD now shows, but only when the device took the
/// content; on failure it keeps the old image, the thing the screen is still showing —
/// unless the upload wiped the LCD memory first (the screen then shows liquid and the old
/// image no longer exists on the device), in which case it is cleared. The UI saves
/// settings to disk when they drift from its last saved copy, so this persists.
fn lcd_done(st: &mut State, r: &anyhow::Result<()>, new: Option<PathBuf>, wiped: bool) {
    if r.is_ok() {
        st.settings.lcd_image = new;
    } else if wiped {
        st.settings.lcd_image = None;
    }
}

/// The rotation reaches settings only when the LCD accepted it, so a failed upload keeps
/// the angle the screen is still showing. The UI saves settings to disk when they drift
/// from its last saved copy, so this persists.
fn angle_done(st: &mut State, r: &anyhow::Result<()>, angle: f32) {
    if r.is_ok() {
        st.settings.lcd_angle = angle;
    }
}

/// A Kraken is plugged in but opening it failed; say why instead of "not found".
fn cant_open(e: &anyhow::Error) -> String {
    let hint = if cfg!(target_os = "linux") {
        " Normal users need a udev rule for NZXT devices: rerun install.sh, or install liquidctl's rules."
    } else {
        ""
    };
    format!("{e:#}.{hint}")
}

// ------------------------------------------------------------------ mouse

/// The D-Bus path of our mouse, if it is still the one the command was made for and `part`
/// (the profile or stage to activate) is still there. Releases State before I/O or a toast.
#[cfg(target_os = "linux")]
fn mouse_cmd_device(st: &Shared, model: &str, part: Option<&zbus::OwnedObjectPath>) -> anyhow::Result<zbus::OwnedObjectPath> {
    let s = lock_state(st);
    let m = s
        .mouse
        .ok()
        .ok_or_else(|| anyhow::anyhow!("Mouse is not connected; the command was dropped."))?;
    if m.model != model {
        anyhow::bail!("That mouse is no longer connected; the command was dropped.");
    }
    if let Some(path) = part
        && !m.profiles.iter().any(|p| &p.path == path || p.resolutions.iter().any(|r| &r.path == path))
    {
        anyhow::bail!("That mouse profile or DPI stage is no longer available.");
    }
    Ok(m.path.clone())
}

/// Write all edits and commit once. Returns what was there before. If that fails, the old values
/// are put back, so a later commit can't carry half a change onto the mouse. Not for an Undo: the
/// old values are the risky ones then, and the worker tries again.
#[cfg(target_os = "linux")]
fn save_mouse(
    st: &Shared,
    rb: &crate::mouse::Ratbag,
    device: &zbus::OwnedObjectPath,
    edits: &crate::mouse::Edits,
    cmd: &MouseCmd,
) -> anyhow::Result<crate::mouse::Edits> {
    use anyhow::Context as _;
    let undoing = matches!(cmd, MouseCmd::Undo);
    let mut m = lock_state(st).mouse.ok().cloned().context("Mouse is not connected; the command was dropped.")?;
    let mut before = crate::mouse::Edits::default();
    for p in m.profiles.iter_mut().filter(|p| edits.buttons.keys().any(|k| k.0 == p.index)) {
        p.buttons = rb.profile_buttons(&p.path)?;
        before.buttons.extend(crate::mouse::before_save(p.index, &p.buttons, edits)?);
    }
    unasked_risk(&m, edits, cmd)?;
    for &(p, r) in edits.dpi.keys() {
        before.dpi.insert((p, r), m.stage(p, r).context("That DPI stage is no longer available.")?.dpi);
    }
    anyhow::ensure!(before.len() == edits.len(), "That mouse button is no longer available.");
    // every one, even after a failure: putting the rest back matters more. Returns the first error
    let set = |e: &crate::mouse::Edits| -> anyhow::Result<()> {
        let mut done = Ok(());
        for (&(p, b), action) in &e.buttons {
            let button = m.button(p, b).context("That mouse button is no longer available.");
            done = done.and(button.and_then(|b| rb.set_action(&b.path, action)));
        }
        for (&(p, r), dpi) in &e.dpi {
            let stage = m.stage(p, r).context("That DPI stage is no longer available.");
            done = done.and(stage.and_then(|r| rb.set_dpi(r, *dpi)));
        }
        done
    };
    let (hid, stage) = {
        let s = lock_state(st);
        (s.hid_profile, s.dpi_stage)
    };
    // the commit also puts the mouse on the stage ratbagd knows. Not worth failing the save for
    if let Some((profile, stage)) = m.stage_to_tell(hid, stage)
        && let Err(e) = rb.use_stage(profile, stage)
    {
        eprintln!("mouse: ratbagd doesn't know the DPI stage in use: {e:#}");
    }
    let was_set = set(edits);
    let committed = was_set.is_ok();
    match was_set.and_then(|()| rb.commit(device)) {
        // better to take it back twice than not at all
        Ok(false) if undoing => anyhow::bail!("ratbagd didn't say whether the mouse took the old buttons back."),
        Ok(_) => Ok(before),
        Err(e) if undoing => Err(e),
        Err(e) => {
            // ratbagd drops a DPI it doesn't list without a word, and would write the new one
            let moved = before.settle_dpi(&m);
            let back = set(&before).and_then(|()| if committed { rb.commit(device).map(|_| ()) } else { Ok(()) });
            let e = moved.iter().fold(e, |e, (old, near)| anyhow::anyhow!("{e:#} {old} DPI can't be set again, so it may be {near} now."));
            Err(if back.is_ok() { e } else { anyhow::anyhow!("{e:#} Putting the old settings back failed too: unplug the mouse and plug it in again.") })
        }
    }
}

/// The page asks before a risky save, but it asks about the buttons it knows. `m` has the ones
/// ratbagd has right now: if Piper changed them and this is risky after all, nobody was asked.
#[cfg(target_os = "linux")]
fn unasked_risk(m: &crate::mouse::Mouse, edits: &crate::mouse::Edits, cmd: &MouseCmd) -> anyhow::Result<()> {
    let unasked = matches!(cmd, MouseCmd::Save(_, _, false)) && !edits.warnings(m).is_empty();
    anyhow::ensure!(!unasked, "The mouse's buttons were changed somewhere else meanwhile. Nothing was saved: look again and save once more.");
    Ok(())
}

/// Time to take a risky change back? Then the command that does it.
#[cfg(target_os = "linux")]
fn trial_over(st: &Shared, now: Instant) -> Option<MouseCmd> {
    let s = lock_state(st);
    // unplugged: wait until it is back, however long that takes
    let model = &s.mouse.ok()?.model;
    s.mouse_trial.as_ref().is_some_and(|t| t.model == *model && now >= t.until).then_some(MouseCmd::Undo)
}

/// A try to take a risky change back failed: again in 3 s, after about a minute once a minute.
/// It never gives up by itself; "keep it" ends it.
#[cfg(target_os = "linux")]
fn undo_failed(st: &mut State) {
    if let Some(t) = &mut st.mouse_trial {
        t.fails += 1;
        t.until = Instant::now() + Duration::from_secs(if t.fails < 20 { 3 } else { 60 });
    }
}

#[cfg(target_os = "linux")]
fn mouse(st: Shared, ctx: Context, rx: &Receiver<MouseCmd>) {
    use crate::mouse::{HidppDpi, Ratbag};

    // Mark the mouse missing without touching the calibration pair (the load-Err branch goes
    // through on_reload_failed, which keeps it too): it is device-scoped and invalidated only
    // when a reload succeeds with a different device path or model.
    let missing = |msg: String| update(&st, &ctx, |s| {
        s.mouse = Dev::Missing(msg);
        s.dpi_stage = None; // the next mouse may not report one
    });
    let rb = loop {
        match Ratbag::connect() {
            Ok(rb) => break rb,
            Err(e) => missing(format!("Can't reach the system D-Bus: {e}")),
        }
        std::thread::sleep(Duration::from_secs(10));
    };
    let mut api = hidapi::HidApi::new().ok();
    let mut hidpp: Option<HidppDpi> = None;
    // the HID++ calibration pair (sample, device, resolved profile); resolved is mirrored
    // into State.hid_profile on every change for the UI
    let mut calib = HidCalib { resolved: lock_state(&st).hid_profile, ..Default::default() };
    let mut osd = Osd::default();
    let mut popup: Option<notify_rust::NotificationHandle> = None;
    let mut reload = true;
    // look again now and then while missing (ratbagd started later, mouse plugged in or back from an unplug)
    // or without HID++, whose failing reads are otherwise the only sign of an unplug
    let mut retry_at: Option<Instant> = None;
    // consecutive HID++ read failures, for the backoff below
    let mut hidpp_read_fails = 0u32;
    // a second reload a few seconds after a commit, see below
    let mut recheck_at: Option<Instant> = None;

    loop {
        if reload || [retry_at, recheck_at].iter().flatten().any(|t| Instant::now() >= *t) {
            reload = false;
            retry_at = None;
            recheck_at = recheck_at.filter(|t| Instant::now() < *t);
            match rb.load() {
                Ok(m) => {
                    // a different mouse invalidates the (sample, resolved profile) pair
                    if on_reload_ok(&st, &ctx, &mut calib, &m.path, &m.model) {
                        hidpp = None;
                        hidpp_read_fails = 0;
                    }
                    // not while the mouse may still be writing, see below
                    if hidpp.is_none() && recheck_at.is_none() {
                        // the device list is a snapshot: a mouse plugged in since isn't on it
                        hidpp = api.as_mut().and_then(|api| {
                            let _ = api.refresh_devices();
                            HidppDpi::open(api, &m.model).ok()
                        });
                    }
                    if hidpp.is_none() {
                        retry_at = Some(Instant::now() + Duration::from_secs(30));
                    }
                    update(&st, &ctx, |s| s.mouse = Dev::Ok(m));
                }
                Err(e) => {
                    // a transient reload failure keeps the calibration pair; a reload that
                    // later succeeds with a different device path invalidates it above
                    on_reload_failed(&st, &ctx, &mut calib, format!("{e:#}"));
                    hidpp = None; // ratbagd may pick a different mouse next time
                    retry_at = Some(Instant::now() + Duration::from_secs(5));
                }
            }
            // a command is over only now that State has what the mouse has: the page compares its
            // edits with that. Only our own marker: an LCD upload may have set it meanwhile
            update(&st, &ctx, |s| {
                s.mouse_saving = false;
                if s.busy == Some(MOUSE_BUSY) {
                    s.busy = s.lcd_running.then_some(LCD_BUSY);
                }
            });
        }

        // Commit() answers before the flash is written, and a read in between can make that
        // write fail (seen on a G502 HERO): leave the mouse alone until the second reload
        let live = hidpp.as_ref().filter(|_| recheck_at.is_none());
        let next = match trial_over(&st, Instant::now()) {
            Some(undo) => Ok(undo),
            None => next_mouse_cmd(rx, live),
        };
        match next {
            // through ratbagd this would write the flash first, and take seconds
            Ok(ref cmd) if switch_stage(&st, live, calib.sample.map(|s| s.0), cmd) => {}
            Ok(cmd) => {
                let trial = lock_state(&st).mouse_trial.clone();
                let (model, part) = match (&cmd, &trial) {
                    // after a failed undo ratbagd has the old buttons and would write them with the next save
                    (MouseCmd::Keep, Some(t)) if t.fails > 0 => (t.model.clone(), None),
                    (MouseCmd::Keep, _) => {
                        update(&st, &ctx, |s| s.mouse_trial = None);
                        continue;
                    }
                    (MouseCmd::Done(tx), _) => {
                        let _ = tx.send(());
                        continue;
                    }
                    (MouseCmd::Undo, None) => continue,
                    (MouseCmd::Undo, Some(t)) => (t.model.clone(), None),
                    (MouseCmd::Save(model, ..), _) => (model.clone(), None),
                    (MouseCmd::Activate(model, path, _), _) => (model.clone(), Some(path)),
                };
                let undoing = matches!(cmd, MouseCmd::Undo);
                let device = match mouse_cmd_device(&st, &model, part) {
                    Ok(path) => path,
                    Err(e) => {
                        toast(&st, &ctx, e.to_string(), true);
                        if matches!(cmd, MouseCmd::Keep) {
                            update(&st, &ctx, |s| s.mouse_trial = None);
                        }
                        continue;
                    }
                };
                match rb.current_device() {
                    Ok((path, now)) if path == device && now == model => {}
                    r => {
                        let why = r.err().map_or("That mouse is no longer connected; the command was dropped.".into(), |e| format!("{e:#}"));
                        toast(&st, &ctx, why, true);
                        match cmd {
                            MouseCmd::Undo => update(&st, &ctx, undo_failed),
                            MouseCmd::Keep => update(&st, &ctx, |s| s.mouse_trial = None),
                            _ => {}
                        }
                        reload = true;
                        continue;
                    }
                }
                update(&st, &ctx, |s| (s.busy, s.mouse_saving) = (Some(MOUSE_BUSY), true));
                let mut edits = match (&cmd, trial) {
                    (MouseCmd::Save(_, edits, _), _) => Some(edits.clone()),
                    (MouseCmd::Undo, Some(t)) => Some(t.undo),
                    (MouseCmd::Keep, Some(t)) => Some(t.kept),
                    _ => None,
                };
                let moved = edits.as_mut().and_then(|e| Some(e.settle_dpi(lock_state(&st).mouse.ok()?))).unwrap_or_default();
                let r = match (&edits, &cmd) {
                    (Some(edits), _) => save_mouse(&st, &rb, &device, edits, &cmd),
                    (None, MouseCmd::Activate(_, path, iface)) => {
                        let owner = lock_state(&st).mouse.ok().and_then(|m| {
                            m.profiles.iter().find(|p| p.resolutions.iter().any(|r| r.path == *path)).map(|p| p.path.clone())
                        });
                        match owner {
                            Some(profile) => rb.use_stage(&profile, path),
                            None => rb.set_active(path, iface),
                        }
                        .and_then(|()| rb.commit(&device))
                        .map(|_| Default::default())
                    }
                    _ => continue, // Keep, Done and a pointless Undo were handled above
                };
                let ok = r.is_ok();
                update(&st, &ctx, |s| mouse_done(s, r.as_ref().ok(), &cmd, edits.as_ref()));
                // "sent", not "saved": ratbagd may not have said how the write went (see
                // Ratbag::commit). The state is read once more after a few seconds
                let mut sent = if undoing { "Sent the old buttons and DPI back to the mouse" } else { "Sent to the mouse" }.to_string();
                for (old, near) in moved {
                    sent += &format!(". {old} DPI can't be set again, so it is {near} now");
                }
                report(&st, &ctx, r.map(|_| ()), &sent);
                reload = true;
                recheck_at = Some(Instant::now() + Duration::from_secs(3));
                if rebaseline_after_command(&cmd, ok) {
                    // the activated ratbag index pairs the first post-activation HID++ reading
                    let activated = match &cmd {
                        MouseCmd::Activate(_, path, _) => lock_state(&st)
                            .mouse
                            .ok()
                            .and_then(|m| m.profiles.iter().find(|p| &p.path == path).map(|p| p.index)),
                        _ => None,
                    };
                    on_rebaselined(&st, &ctx, &mut calib, activated);
                }
            }
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => return,
        }

        // live DPI tracking: catches the mouse's own DPI buttons
        let Some(h) = hidpp.as_ref().filter(|_| recheck_at.is_none()) else { continue };
        let now = match (h.profile(), h.stage()) {
            (Ok(p), Ok(s)) => {
                hidpp_read_fails = 0;
                (p, s)
            }
            _ => {
                // A failed read is usually transient (device asleep): reopen on the next
                // reload. The branch keeps the pair — clearing it here would make the first
                // recovered reading a fresh baseline, and the next hardware switch would
                // anchor at ratbagd's stale IsActive and resolve to the wrong profile.
                // Back off instead of reloading at once: a mouse whose reads keep failing
                // would otherwise be reopened about twice a second forever — double the
                // wait after each failure, up to 30 s.
                hidpp = None;
                hidpp_read_fails = hidpp_read_fails.saturating_add(1);
                retry_at = Some(Instant::now() + hidpp_backoff(hidpp_read_fails));
                on_read_failed(&st, &ctx, &mut calib);
                continue;
            }
        };
        // ratbagd doesn't follow the mouse's profile button either: its IsActive stays on
        // the old profile, so a changed HID++ reading is resolved to a profile index here
        // and the UI picks that profile for the DPI readouts. Each delta is anchored at the
        // previously RESOLVED index (not ratbagd's stale active one), so a second hardware
        // switch moves from the first switch's result, not from the same stale profile again.
        // the first reading only finds out what the mouse is on
        let first = calib.sample.is_none();
        let (profile_changed, stage_changed) = on_reading(&st, &ctx, &mut calib, now);
        reload |= profile_changed;
        if first || !(stage_changed || profile_changed) || !lock_state(&st).settings.notify_dpi {
            continue;
        }
        let dpi = {
            let s = lock_state(&st);
            s.mouse.ok().and_then(|m| {
                let prof = m.profile_for(s.hid_profile)?;
                let res = &prof.resolutions;
                let n = res.iter().position(|r| r.index == now.1 as u32)?;
                Some(format!("{} DPI  ·  stage {} of {}", res[n].dpi, n + 1, res.len()))
            })
        };
        let body = dpi.unwrap_or_else(|| format!("Stage {}", now.1 + 1));
        if osd.show("input-mouse", &body) {
            continue;
        }
        // reuse one notification so fast clicking doesn't stack a pile of them
        match &mut popup {
            Some(n) => {
                n.body(&body);
                let _ = n.update();
            }
            None => {
                popup = notify_rust::Notification::new()
                    .appname("Rig Hub")
                    .icon("input-mouse")
                    .summary("Mouse DPI")
                    .body(&body)
                    .hint(notify_rust::Hint::Transient(true))
                    .timeout(1500)
                    .show()
                    .ok();
            }
        }
    }
}

/// The next command, or Timeout when it is time to look at the mouse: at once when it says that
/// something changed, and every 300 ms for mice that say nothing.
#[cfg(target_os = "linux")]
fn next_mouse_cmd(rx: &Receiver<MouseCmd>, mouse: Option<&crate::mouse::HidppDpi>) -> Result<MouseCmd, RecvTimeoutError> {
    let Some(mouse) = mouse else { return rx.recv_timeout(Duration::from_millis(400)) };
    for _ in 0..3 {
        match rx.try_recv() {
            Ok(cmd) => return Ok(cmd),
            Err(std::sync::mpsc::TryRecvError::Disconnected) => return Err(RecvTimeoutError::Disconnected),
            Err(std::sync::mpsc::TryRecvError::Empty) => {}
        }
        if mouse.changed(Duration::from_millis(100)) {
            break;
        }
    }
    Err(RecvTimeoutError::Timeout)
}

/// "Use now" on a stage of the profile in use, straight to the mouse. false: ratbagd has to do it.
#[cfg(target_os = "linux")]
/// `profile` is the one `State` was read on.
fn switch_stage(st: &Shared, mouse: Option<&crate::mouse::HidppDpi>, profile: Option<u16>, cmd: &MouseCmd) -> bool {
    let (Some(mouse), MouseCmd::Activate(model, stage, "Resolution")) = (mouse, cmd) else { return false };
    let index = {
        let s = lock_state(st);
        s.mouse.ok().filter(|m| m.model == *model).and_then(|m| m.stage_index(s.hid_profile, stage))
    };
    // the mouse only takes a number, which means another DPI if its profile button was just pressed
    index.is_some_and(|n| profile.is_some() && mouse.profile().ok() == profile && mouse.set_stage(n).is_ok())
}

/// KDE's own big message in the middle of the screen, the one for the volume. It also shows over
/// games, replaces the one before and goes away by itself.
#[cfg(target_os = "linux")]
#[derive(Default)]
struct Osd(Option<zbus::Connection>);

#[cfg(target_os = "linux")]
impl Osd {
    /// false: not on KDE, or Plasma didn't take it.
    fn show(&mut self, icon: &str, text: &str) -> bool {
        if !std::env::var("XDG_CURRENT_DESKTOP").unwrap_or_default().contains("KDE") {
            return false;
        }
        let old = self.0.take();
        let shown = crate::mouse::zbus_timeout(
            Duration::from_secs(1),
            async {
                let bus = match old {
                    Some(bus) => bus,
                    None => zbus::Connection::session().await?,
                };
                bus.call_method(Some("org.kde.plasmashell"), "/org/kde/osdService", Some("org.kde.osdService"), "showText", &(icon, text)).await?;
                Ok(bus)
            },
            "KDE on-screen message",
        );
        self.0 = shown.ok();
        self.0.is_some()
    }
}

/// After a device command, should the calibration pair be dropped (`on_rebaselined`)? Only a
/// successful UI profile activation: ratbagd's IsActive is the truth then and mouse_done
/// cleared `hid_profile`, so re-baseline. Every other command — including failed ones —
/// keeps the previous HID++ sample paired with the resolved profile, so a hardware profile
/// switch that happened during the command is still detected and the next delta anchors at
/// the still-correct `hid_profile` instead of skipping the change.
#[cfg(target_os = "linux")]
fn rebaseline_after_command(cmd: &MouseCmd, ok: bool) -> bool {
    ok && matches!(cmd, MouseCmd::Activate(_, _, "Profile"))
}

/// Resolve a changed HID++ profile reading to a ratbag profile index, anchored at the
/// previously RESOLVED index (`hid_profile`) when there is one — ratbagd's IsActive stays
/// stale across hardware switches, so re-anchoring on it would apply every delta to the
/// same old profile. Only with no resolved anchor yet does it fall back to IsActive.
/// `old` is the previous HID++ sample the calibration is paired with (kept across transient
/// read failures, invalidated when the device identity changes).
#[cfg(target_os = "linux")]
fn resolve_hid_reading(m: &crate::mouse::Mouse, hid_profile: Option<u32>, old: Option<(u16, u8)>, now: (u16, u8)) -> Option<u32> {
    let anchor = hid_profile.or_else(|| m.active().map(|p| p.index));
    crate::mouse::resolve_profile_change(&m.profiles, anchor, old?.0, now.0)
}

/// One calibration event from the mouse worker loop. The worker feeds every branch through
/// `HidCalib::apply`, so tests can drive these exact transitions.
#[cfg(target_os = "linux")]
#[derive(Debug)]
enum HidEvent {
    /// a HID++ read failed (device asleep or unplugged)
    ReadFailed,
    /// a ratbagd reload failed
    ReloadFailed,
    /// ratbagd reloaded, reporting this device path and model
    Reloaded(zbus::OwnedObjectPath, String),
    /// a successful UI profile activation (ratbagd's IsActive is the truth again), carrying
    /// the activated ratbag profile index when known
    Rebaselined(Option<u32>),
    /// a HID++ reading (profile, stage)
    Reading((u16, u8)),
}

/// What the worker should mirror into State after an event.
#[cfg(target_os = "linux")]
#[derive(Debug)]
enum CalibAction {
    None,
    ClearHidProfile,
    SetHidProfile(Option<u32>),
}

/// The HID++ calibration: the last (profile, stage) sample the mouse reported, the device
/// it belongs to, and the ratbag profile index the sample resolved to (mirrored into
/// State.hid_profile for the UI). Transient failures — a failed HID++ read, a failed
/// ratbagd reload — keep the pair; only a reload that succeeds with a different device
/// path or model, or a successful UI profile activation, invalidates it. Keeping the pair means the
/// first recovered reading is still compared against the old sample, so a hardware switch
/// that happened while the device was unreadable resolves as a delta anchored at the
/// previously resolved index — not as a fresh baseline anchored at ratbagd's stale IsActive.
#[cfg(target_os = "linux")]
#[derive(Default)]
struct HidCalib {
    sample: Option<(u16, u8)>,
    device: Option<(zbus::OwnedObjectPath, String)>,
    resolved: Option<u32>,
    /// the learned HID++ numbering base (hid reading minus resolved index), kept across UI
    /// activations so the first reading after a re-baseline can be paired without ratbagd's
    /// (possibly stale) IsActive
    base: Option<i64>,
    /// set by a re-baseline: the next reading is the new baseline and must be paired
    awaiting_pair: bool,
    /// the index activated in the UI, for pairing the first post-activation reading when no
    /// base is known yet (raw-number matching alone can't tell 0- from 1-based numbering)
    pending_activated: Option<u32>,
}

#[cfg(target_os = "linux")]
impl HidCalib {
    /// Apply one worker event — the complete state transition for that branch.
    fn apply(&mut self, m: Option<&crate::mouse::Mouse>, ev: HidEvent) -> CalibAction {
        match ev {
            // transient failures: the complete transition is "keep the pair, no action"
            HidEvent::ReadFailed | HidEvent::ReloadFailed => CalibAction::None,
            HidEvent::Reloaded(path, model) => {
                // a different device invalidates the whole calibration — even with no sample
                // yet (e.g. right after a re-baseline), so a replacement mouse can't inherit
                // the old device's numbering base
                let device = (path, model);
                let discard = self.device.as_ref().map_or(self.resolved.is_some(), |old| old != &device);
                if discard {
                    self.sample = None;
                    self.resolved = None;
                    self.base = None;
                    self.awaiting_pair = false;
                    self.pending_activated = None;
                }
                self.device = Some(device);
                if discard { CalibAction::ClearHidProfile } else { CalibAction::None }
            }
            HidEvent::Rebaselined(activated) => {
                // ratbagd's IsActive is the truth at the activation itself, but a hardware
                // switch inside the activation window would make it wrong for the next
                // reading — so only the sample is dropped; the base stays to pair it, and
                // the activated index pairs it when no base is known yet
                self.sample = None;
                self.resolved = None;
                self.awaiting_pair = true;
                self.pending_activated = activated;
                CalibAction::ClearHidProfile
            }
            HidEvent::Reading(now) => {
                if self.sample == Some(now) {
                    return CalibAction::None; // unchanged reading (e.g. first after a failure)
                }
                let old = self.sample.replace(now);
                match (old, m) {
                    (Some(o), Some(m)) if o.0 != now.0 => {
                        let r = resolve_hid_reading(m, self.resolved, old, now);
                        if let Some(r) = r {
                            self.base = Some(i64::from(now.0) - i64::from(r));
                        }
                        self.resolved = r;
                        CalibAction::SetHidProfile(r)
                    }
                    // a mouse whose numbering we know needs no pairing: its own reading beats
                    // ratbagd, which may be one off
                    (None, Some(m)) if self.awaiting_pair || crate::mouse::counts_from_one(&m.model) => {
                        if crate::mouse::counts_from_one(&m.model) {
                            self.base = Some(1);
                        }
                        // first reading after a UI activation: pair the baseline with a known
                        // index via the learned numbering base (handles a hardware switch in
                        // the activation window), else with the activated index — never
                        // IsActive, and never a bare raw-number match (which can't tell 0-
                        // from 1-based numbering). A base is stored only from a pairing.
                        self.awaiting_pair = false;
                        let r = self.pair_baseline(m, now.0);
                        if let Some(r) = r {
                            self.base = Some(i64::from(now.0) - i64::from(r));
                        }
                        self.resolved = r;
                        self.pending_activated = None;
                        CalibAction::SetHidProfile(r)
                    }
                    _ => CalibAction::None,
                }
            }
        }
    }

    /// Pair a baseline HID++ reading with a profile index: via the learned numbering base
    /// when there is one (a hardware switch inside the activation window stays correct),
    /// otherwise with the index the UI activated. No raw-number fallback.
    fn pair_baseline(&self, m: &crate::mouse::Mouse, hid: u16) -> Option<u32> {
        if let Some(b) = self.base {
            let cand = i64::from(hid) - b;
            if cand >= 0 && m.profiles.iter().any(|p| i64::from(p.index) == cand) {
                return Some(cand as u32);
            }
        }
        self.pending_activated
    }
}

/// Mirror a calibration action into State.hid_profile — the only place the mouse worker
/// writes it (mouse_done's Activate arm aside, which is the same clear).
#[cfg(target_os = "linux")]
fn mirror_calib_action(st: &Shared, ctx: &Context, action: CalibAction) {
    match action {
        CalibAction::None => {}
        CalibAction::ClearHidProfile => update(st, ctx, |s| s.hid_profile = None),
        CalibAction::SetHidProfile(r) => update(st, ctx, |s| s.hid_profile = r),
    }
}

// The mouse worker's calibration branches, extracted so tests can drive the exact branch —
// calibration pair AND the State updates — through failure and recovery.

/// A live handle can still answer for the old mouse after ratbagd
/// switches devices. Return true when the worker must reopen HID++.
#[cfg(target_os = "linux")]
fn on_reload_ok(st: &Shared, ctx: &Context, calib: &mut HidCalib, path: &zbus::OwnedObjectPath, model: &str) -> bool {
    let action = calib.apply(None, HidEvent::Reloaded(path.clone(), model.to_owned()));
    if matches!(action, CalibAction::ClearHidProfile) {
        update(st, ctx, |s| {
            s.hid_profile = None;
            s.dpi_stage = None;
        });
        return true;
    }
    false
}

/// The ratbagd-reload-Err branch: mark the mouse missing, but keep the calibration pair and
/// State.hid_profile (a transient failure must not discard them).
#[cfg(target_os = "linux")]
fn on_reload_failed(st: &Shared, ctx: &Context, calib: &mut HidCalib, msg: String) {
    update(st, ctx, |s| {
        s.mouse = Dev::Missing(msg);
        s.dpi_stage = None;
    });
    mirror_calib_action(st, ctx, calib.apply(None, HidEvent::ReloadFailed));
}

/// The HID++ read-failure branch: keep the pair and State.hid_profile, clear the live stage.
#[cfg(target_os = "linux")]
fn on_read_failed(st: &Shared, ctx: &Context, calib: &mut HidCalib) {
    mirror_calib_action(st, ctx, calib.apply(None, HidEvent::ReadFailed));
    update(st, ctx, |s| s.dpi_stage = None);
}

/// The command-rebaseline branch (successful UI profile activation): drop the pair and clear
/// State.hid_profile — ratbagd's IsActive is the truth again. `activated` is the ratbag
/// profile index the UI activated, used to pair the first post-activation reading when no
/// numbering base is known yet.
#[cfg(target_os = "linux")]
fn on_rebaselined(st: &Shared, ctx: &Context, calib: &mut HidCalib, activated: Option<u32>) {
    mirror_calib_action(st, ctx, calib.apply(None, HidEvent::Rebaselined(activated)));
}

/// The HID++ reading branch: store the sample, resolve a profile change against the pair and
/// mirror it into State.hid_profile. Returns (profile_changed, stage_changed).
#[cfg(target_os = "linux")]
fn on_reading(st: &Shared, ctx: &Context, calib: &mut HidCalib, now: (u16, u8)) -> (bool, bool) {
    if calib.sample == Some(now) {
        // same reading as before (e.g. the first one after a transient failure)
        update(st, ctx, |s| s.dpi_stage = Some(now.1));
        return (false, false);
    }
    let stage_changed = calib.sample.as_ref().is_some_and(|l| l.1 != now.1);
    let action = {
        let s = lock_state(st);
        calib.apply(s.mouse.ok(), HidEvent::Reading(now))
    };
    let profile_changed = matches!(action, CalibAction::SetHidProfile(_));
    mirror_calib_action(st, ctx, action);
    update(st, ctx, |s| s.dpi_stage = Some(now.1));
    (profile_changed, stage_changed)
}

#[cfg(target_os = "linux")]
/// Wait before reopening HID++ after `fails` read failures in a row: 2, 4, 8, 16, then 30 s.
fn hidpp_backoff(fails: u32) -> Duration {
    Duration::from_secs((1u64 << fails.clamp(1, 5)).min(30))
}

/// Wait after `fails` failed background `lcd_info` reads: 30 s, then 60 s.
fn lcd_info_backoff(fails: u32) -> Duration {
    Duration::from_secs(if fails <= 1 { 30 } else { 60 })
}

/// The mouse keeps a change only when ratbagd took it (`before` is what was there then); the UI
/// reads `State`, so it never shows a button or DPI the mouse refused.
#[cfg(target_os = "linux")]
fn mouse_done(st: &mut State, before: Option<&crate::mouse::Edits>, cmd: &MouseCmd, edits: Option<&crate::mouse::Edits>) {
    let Some(before) = before else {
        match cmd {
            MouseCmd::Undo => undo_failed(st),
            // the question is answered, even when the kept buttons couldn't be sent again
            MouseCmd::Keep => st.mouse_trial = None,
            _ => {}
        }
        return;
    };
    if let (Dev::Ok(m), Some(edits)) = (&mut st.mouse, edits) {
        edits.apply(m);
    }
    // the stage read before the switch is old now, and the next save must not go back to it
    if matches!(cmd, MouseCmd::Activate(..)) {
        st.dpi_stage = None;
    }
    match cmd {
        MouseCmd::Save(model, _, true) => {
            let (mut undo, mut kept) = (before.clone(), edits.cloned().unwrap_or_default());
            // a second risky save before the first was kept: go back to before the first
            if let Some(t) = st.mouse_trial.take().filter(|t| t.model == *model) {
                undo.buttons.extend(t.undo.buttons);
                undo.dpi.extend(t.undo.dpi);
                kept = crate::mouse::Edits { buttons: t.kept.buttons.into_iter().chain(kept.buttons).collect(), dpi: t.kept.dpi.into_iter().chain(kept.dpi).collect() };
            }
            st.mouse_trial = Some(MouseTrial { model: model.clone(), undo, kept, until: Instant::now() + TRIAL, fails: 0 });
        }
        MouseCmd::Undo | MouseCmd::Keep => st.mouse_trial = None,
        // ratbagd follows a UI activation, so its IsActive is the new profile now; drop
        // the HID++ override until the next HID++ reading, because it still points at
        // the profile we just left
        MouseCmd::Activate(_, _, "Profile") => st.hid_profile = None,
        // a resolution activation doesn't change the profile
        MouseCmd::Activate(..) | MouseCmd::Save(..) | MouseCmd::Done(_) => {}
    }
}

// ---------------------------------------------------------------- headset

/// Poll cadence for the headset worker: one headsetcontrol sample every HEADSET_POLL,
/// measured as a fixed deadline (the receive timeout waits only for the remaining slice),
/// so device I/O doesn't stretch the gap. The deadline is preserved across command wakeups
/// (`recv_tick` returns early for a command without moving it), so queued commands can
/// never trigger a poll — and with it a reapply/retry round — early. Short on purpose: a
/// power cycle that starts and ends between two polls leaves no trace in the snapshots
/// (`came_back` can only see a poll that catches the headset Missing or Off), so the blind
/// window is one poll gap. 5 s here is the same order as the mic worker's 3 s amixer poll.
/// HeadsetControl is there, only no headset: the page then doesn't tell people to install it.
pub const NO_HEADSET: &str = "No headset is connected. Plug in its receiver or cable, or connect it over Bluetooth, and switch it on.";

const HEADSET_POLL: Duration = Duration::from_secs(5);

/// Which battery warnings are out: at 15% and again at 5%.
#[derive(Clone, Copy, Debug, Default, PartialEq, PartialOrd)]
enum Warned {
    #[default]
    No,
    Low,
    Critical,
}

/// The battery warning to show now, if any, and what has been warned about after it. Each
/// one comes once, and they re-arm above 20% or while charging. Everything else changes nothing.
fn battery_warn(b: &audio::Battery, warned: Warned) -> (Option<Warned>, Warned) {
    let level = match b {
        audio::Battery::Level(p) if *p <= 5 => Warned::Critical,
        audio::Battery::Level(p) if *p <= 15 => Warned::Low,
        audio::Battery::Level(p) if *p <= 20 => return (None, warned),
        audio::Battery::Level(_) | audio::Battery::Charging(_) => return (None, Warned::No),
        _ => return (None, warned),
    };
    if level > warned { (Some(level), level) } else { (None, warned) }
}

/// A reconnect retries an already confirmed value. A timed-out edit still
/// needs confirmation and must yield to any newer edit, even the same value.
#[derive(Debug, PartialEq)]
struct Resend {
    field: HField,
    value: u32,
    edit: Option<u64>,
    attempts: u8,
}

/// Retry a failed re-send at most this many times after the initial attempt.
const RESEND_RETRIES: u8 = 3;

/// Bounded retry bookkeeping for one failed re-send: None when the write succeeded (or the
/// cap is reached and the field is given up), otherwise the next attempt count.
fn retry_decision(attempts: u8, r: &anyhow::Result<()>) -> Option<u8> {
    match r {
        Ok(()) => None,
        Err(_) if attempts < RESEND_RETRIES => Some(attempts + 1),
        Err(_) => None,
    }
}

/// One retry round over the failed re-sends (run on a later poll, never the one that just
/// detected the reconnect): attempt each, keep the still-failing ones with their attempt
/// count bumped, drop the ones that recovered or hit the cap. Returns what is still pending.
fn retry_round(
    st: &Shared,
    ctx: &Context,
    resend: Vec<Resend>,
    set: &impl Fn(&str, u32) -> anyhow::Result<()>,
) -> Vec<Resend> {
    let mut still = Vec::new();
    for Resend { field, value, edit, attempts } in resend {
        if let Some(seq) = edit && *field.seq(&mut lock_state(st)) != seq {
            continue;
        }
        let name = field.name();
        let r = set(field.flag(), value);
        if r.is_ok() && let Some(seq) = edit {
            update(st, ctx, |s| {
                *field.conf(s) = Some(value);
                if *field.seq(s) == seq {
                    *field.value(s) = Some(value);
                }
            });
        }
        match retry_decision(attempts, &r) {
            Some(next) => {
                if let Err(e) = &r {
                    toast(st, ctx, format!("Headset: couldn't re-apply {name} (try {next}): {e:#}"), true);
                }
                still.push(Resend { field, value, edit, attempts: next });
            }
            None => {
                if let Err(e) = &r {
                    toast(st, ctx, format!("Headset: gave up re-applying {name} after {attempts} tries: {e:#}"), true);
                }
            }
        }
    }
    still
}

/// What one wait of the headset worker's receive came back with.
enum Tick {
    /// A queued command arrived before the poll deadline. Handling it must not count as a
    /// poll: the deadline is preserved across command wakeups, so a burst of commands can't
    /// fire re-sends before a scheduled poll.
    Command(HeadsetCmd),
    /// The poll deadline passed: a scheduled poll (and with it the reapply/retry round) is due.
    Poll,
    /// The UI side is gone; the worker exits.
    Disconnected,
}

/// Waits for a command or the scheduled poll deadline, whichever comes first. Only the
/// timeout means a poll is due — a command wakeup returns early and leaves `next_poll`
/// untouched, so the fixed cadence survives queued commands.
fn recv_tick(rx: &Receiver<HeadsetCmd>, next_poll: Instant, now: Instant) -> Tick {
    match rx.recv_timeout(next_poll.saturating_duration_since(now)) {
        Ok(cmd) => Tick::Command(cmd),
        Err(RecvTimeoutError::Timeout) => Tick::Poll,
        Err(RecvTimeoutError::Disconnected) => Tick::Disconnected,
    }
}

enum HeadsetFailure {
    Check(anyhow::Error),
    Write(anyhow::Error),
}

fn write_headset(
    expected: &str, live: anyhow::Result<Option<audio::Headset>>, flag: &str, value: u32,
    set: impl Fn(Option<&str>, &str, u32) -> anyhow::Result<()>,
) -> Result<(), HeadsetFailure> {
    let live = live.map_err(|e| HeadsetFailure::Check(e.context("Could not check the headset")))?;
    let Some(h) = live.filter(|h| h.id() == expected && h.battery != audio::Battery::Off && h.live.is_none() && !h.bluetooth) else {
        return Err(HeadsetFailure::Check(anyhow::anyhow!("The selected headset is no longer connected.")));
    };
    set(h.selector().as_deref(), flag, value).map_err(HeadsetFailure::Write)
}

/// Only HeadsetControl models without their own persistent settings
/// participate in saved values, reconnects and retries.
fn uses_saved_settings(h: &audio::Headset) -> bool {
    !h.is_g535() && h.live.is_none() && !h.bluetooth
}

fn select_usb_headset(s: &mut State, h: &audio::Headset, id: &str) {
    if uses_saved_settings(h) {
        s.select_headset(id);
    }
    // Keep Bluetooth visible during the fallback lookup, but switch USB
    // controls in the same update as the settings they edit.
    if h.battery != audio::Battery::Off || s.headset.ok().is_some_and(|now| !now.bluetooth) {
        s.headset = Dev::Ok(h.clone());
    }
}

fn headset(st: Shared, ctx: Context, rx: &Receiver<HeadsetCmd>) {
    let mut warned = (String::new(), Warned::No); // (headset, state)
    let mut was_ok = false;
    let mut was_off = false;
    let mut was_id = String::new();
    let mut resend: Vec<Resend> = Vec::new();
    // the confirmed values live in State (conf_sidetone/conf_idle), seeded from Settings at
    // startup, so a crashed-and-restarted worker (go) keeps them: a rejected command reverts
    // to them, and reapply re-sends them on a reconnect — never a still-pending edit in
    // Settings, whose own queued command re-sends (and confirms or reverts) it when it runs.
    // Fixed poll cadence: the receive waits only for the remaining slice of HEADSET_POLL,
    // so the device I/O (headsetcontrol, upower) doesn't stretch the gap between polls and
    // with it the blind window for a between-polls power cycle. A command wakeup returns
    // early WITHOUT moving the deadline, so a queued command can never trigger a poll (and
    // with it a reapply/retry round) before the scheduled deadline. next_poll starts at now
    // so the first poll happens immediately at startup.
    let mut next_poll = Instant::now();
    loop {
        match recv_tick(rx, next_poll, Instant::now()) {
            Tick::Command(cmd) => {
                let (name, field, seq, value) = match cmd {
                    #[cfg(target_os = "linux")]
                    HeadsetCmd::Live(knob, v) => {
                        let r = g535::set(knob, v);
                        if r.is_ok() {
                            update(&st, &ctx, |s| {
                                if let Dev::Ok(audio::Headset { live: Some(live), .. }) = &mut s.headset {
                                    match knob {
                                        g535::Knob::Sidetone => live.sidetone = Some(v),
                                        g535::Knob::Timer => live.idle = Some(v),
                                    }
                                }
                            });
                        }
                        let ok = if knob == g535::Knob::Sidetone { "Sidetone set" } else { "Auto-off set" };
                        report(&st, &ctx, r, ok);
                        // for about 200 ms it still reads back the old value; don't let a poll show that
                        std::thread::sleep(Duration::from_millis(300));
                        continue;
                    }
                    HeadsetCmd::Sidetone(name, seq, v) => (name, HField::Sidetone, seq, v),
                    HeadsetCmd::Idle(name, seq, v) => (name, HField::Idle, seq, v),
                };
                let fallback = lock_state(&st).headset.ok().is_some_and(|h| h.is_g535() && h.id() == name && h.live.is_none());
                if fallback {
                    let result = write_headset(&name, find_headset(), field.flag(), value, audio::headset_set)
                        .map_err(|e| match e { HeadsetFailure::Check(e) | HeadsetFailure::Write(e) => e });
                    if result.is_ok() {
                        update(&st, &ctx, |s| match field {
                            HField::Sidetone => s.g535_fallback.sidetone = Some(value),
                            HField::Idle => s.g535_fallback.idle_minutes = Some(value),
                        });
                    }
                    report(&st, &ctx, result, field.ok());
                    continue;
                }
                if lock_state(&st).settings.headset_name.as_deref() != Some(name.as_str()) {
                    not_connected(&st, &ctx, "Headset");
                    continue;
                }
                set_or_revert(&st, &ctx, field, seq, value, &mut resend, |flag, v| {
                    // The last poll can be five seconds old. A failed identity
                    // check is a refusal, never a timed-out write to retry.
                    write_headset(&name, find_headset(), flag, v, audio::headset_set)
                });
            }
            Tick::Disconnected => return,
            Tick::Poll => {
                let dev = match find_headset() {
                    Ok(Some(mut h)) => {
                        // HeadsetControl reports the percent and always says
                        // "available" for this receiver. Charge (0x10) and boom
                        // mute (0xa6) are two GETs on one open. A miss leaves
                        // the percent as it was and the mute indicator hidden.
                        if audio::is_hs80_max(&h.name)
                            && let Some(flags) = audio::read_hs80_flags()
                        {
                            h.battery = audio::apply_hs80_charge(h.battery, flags.charging);
                            h.mic_muted = flags.mic_muted;
                        }
                        Dev::Ok(h)
                    }
                    Ok(None) => Dev::Missing(NO_HEADSET.into()),
                    Err(e) if e.downcast_ref::<std::io::Error>().is_some_and(|e| e.kind() == std::io::ErrorKind::NotFound) => {
                        Dev::Missing("Needs HeadsetControl (github.com/Sapd/HeadsetControl).".into())
                    }
                    Err(e) => Dev::Missing(format!("{e:#}")),
                };
                // headsetcontrol can't read sidetone/auto-off back and many headsets go back to their
                // firmware default on power-cycle, so when the headset (re)appears, re-send the values
                // it last confirmed (None = never confirmed, push nothing)
                // retries are deferred to later polls: the poll that just detected the (re)connect
                // must not fire them again immediately — the headset may not take writes yet
                let id = dev.ok().map(|h| h.id()).unwrap_or_default();
                let came = came_back(was_ok && id == was_id, was_off, &dev);
                let device = dev.ok().and_then(|h| h.selector());
                let set = |f: &str, v| audio::headset_set(device.as_deref(), f, v);
                if let Dev::Ok(h) = &dev {
                    update(&st, &ctx, |s| select_usb_headset(s, h, &id));
                    if !uses_saved_settings(h) {
                        resend.clear();
                    } else if came {
                        resend = reapply_with(&st, &ctx, set, (h.sidetone, h.inactive_time));
                    }
                }
                was_id = id;
                // bounded retry of failed re-sends on later live polls while the headset stays
                // connected; a later detected reconnect restarts the count via came above
                if !came && usable(&dev) && !resend.is_empty() {
                    resend = retry_round(&st, &ctx, std::mem::take(&mut resend), &set);
                }
                was_ok = matches!(&dev, Dev::Ok(_));
                was_off = matches!(&dev, Dev::Ok(h) if h.battery == audio::Battery::Off);
                #[allow(unused_mut)]
                let mut batteries = audio::batteries();
                // settings are only ever sent to the headset found above; a Bluetooth one just
                // takes its place on the page
                #[cfg(target_os = "linux")]
                let dev = if usable(&dev) { dev } else { bluetooth_headset(&st, &mut batteries).map_or(dev, Dev::Ok) };
                if let Dev::Ok(h) = &dev {
                    if warned.0 != h.name {
                        warned = (h.name.clone(), Warned::No);
                    }
                    // Turning warnings off must not consume the next low battery alert.
                    if lock_state(&st).settings.notify_battery {
                        let (now, after) = battery_warn(&h.battery, warned.1);
                        warned.1 = after;
                        if let (Some(now), audio::Battery::Level(p)) = (now, &h.battery) {
                            let title = if now == Warned::Critical { "Headset battery critical" } else { "Headset battery low" };
                            let text = match h.buds {
                                Some(b) => format!("{}: {}", plain(&h.name), b.text()),
                                None => format!("{} is at {p}%", plain(&h.name)),
                            };
                            notify(title, &text);
                        }
                    } else {
                        warned.1 = Warned::No;
                    }
                }
                update(&st, &ctx, |s| {
                    s.headset = dev;
                    s.batteries = batteries;
                });

                next_poll = (next_poll + HEADSET_POLL).max(Instant::now());
            }
        }
    }
}

/// True on a (re)connect: the previous poll saw no usable headset and this one does. A
/// headset that answers but reports its battery "off" counts as absent, so a power cycle
/// that any poll catches — empty device list (Missing) or listed-but-off — is detected even
/// when the polls before and after both saw an Ok headset. (A cycle that starts and ends
/// entirely inside one HEADSET_POLL gap, with a live battery reading at both samples,
/// still leaves no trace in headsetcontrol's output; the 5 s poll keeps that window small.)
/// Startup with a headset counts: was_ok starts false. Startup with the receiver plugged in
/// but the headset off does not; it counts once the headset is switched on.
fn came_back(was_ok: bool, was_off: bool, dev: &Dev<audio::Headset>) -> bool {
    usable(dev) && (!was_ok || was_off)
}

/// A headset that can take a setting right now. One that is listed but off can't: only its
/// receiver answers, every write fails, and the few retries would be used up for nothing.
fn usable(dev: &Dev<audio::Headset>) -> bool {
    matches!(dev, Dev::Ok(h) if h.battery != audio::Battery::Off)
}

/// The G535 is asked directly; every other headset goes through headsetcontrol. A G535 that
/// is switched off doesn't hide another headset that is on.
fn find_headset() -> anyhow::Result<Option<audio::Headset>> {
    #[cfg(target_os = "linux")]
    if let Some(g) = g535::read().or_else(|e| audio::headset().ok().flatten().map(Some).ok_or(e))? {
        if g.live.is_none() || g.battery != audio::Battery::Off {
            return Ok(Some(g));
        }
        let other = audio::headset().ok().flatten();
        let other = other.filter(|h| h.usb != g.usb && !matches!(h.battery, audio::Battery::Off));
        return Ok(Some(other.unwrap_or(g)));
    }
    audio::headset()
}

/// A connected Bluetooth headset, with the battery UPower has for it. That battery is taken
/// out of the list, or it would show twice.
#[cfg(target_os = "linux")]
fn bluetooth_headset(st: &Shared, batteries: &mut Vec<audio::PowerDevice>) -> Option<audio::Headset> {
    let s = sound::snapshot(None).ok()?.sound?;
    let buds = lock_state(st).buds.clone().filter(|(a, _)| Some(a) == s.address.as_ref()).map(|(_, b)| b);
    let battery = batteries.iter().position(|b| Some(&b.serial) == s.address.as_ref()).map(|i| batteries.remove(i));
    Some(bluetooth_entry(s.name, battery, buds))
}

#[cfg(target_os = "linux")]
fn bluetooth_entry(name: String, battery: Option<audio::PowerDevice>, buds: Option<audio::Buds>) -> audio::Headset {
    let battery = battery.map_or(audio::Battery::Absent, |b| {
        let level = b.level.strip_suffix('%').and_then(|l| l.parse().ok());
        match level {
            _ if b.charging => audio::Battery::Charging(level),
            Some(n) => audio::Battery::Level(n),
            None => audio::Battery::Unknown,
        }
    });
    let battery = buds.and_then(|b| b.battery()).unwrap_or(battery);
    audio::Headset { name, battery, buds, bluetooth: true, ..Default::default() }
}

/// Show it now, not at the headset worker's next poll.
#[cfg(target_os = "linux")]
fn buds_said(s: &mut State, address: &str, b: audio::Buds) {
    s.buds = Some((address.to_string(), b));
    let shown = s.sound.as_ref().and_then(|x| x.address.as_deref()) == Some(address);
    if let Dev::Ok(h) = &mut s.headset
        && h.bluetooth
        && shown
    {
        h.battery = b.battery().unwrap_or(h.battery.clone());
        h.buds = Some(b);
    }
}

/// Keeps a connection to earbuds that tell their batteries apart. Without it the page shows the
/// one number Bluetooth has, so a failure is only written to the log.
#[cfg(target_os = "linux")]
fn earbuds(st: Shared, ctx: Context, _: &Receiver<()>) {
    let mut said = String::new();
    let mut before: Option<(String, audio::Buds)> = None;
    loop {
        let r = crate::buds::follow(|address, b| {
            let b = b.after(before.as_ref().filter(|(a, _)| a == address).map(|(_, b)| *b));
            before = Some((address.to_string(), b));
            update(&st, &ctx, |s| buds_said(s, address, b));
        });
        if lock_state(&st).buds.is_some() {
            update(&st, &ctx, |s| s.buds = None);
        }
        if let Err(e) = &r {
            let why = format!("earbuds: {e:#}");
            if why != said {
                eprintln!("{why}");
                said = why;
            }
        }
        // another program or a phone may hold the channel: don't keep knocking
        // (not a wait on the channel: nobody keeps its sender, so that would end the worker)
        std::thread::sleep(Duration::from_secs(if r.is_ok() { 10 } else { 30 }));
    }
}

// ------------------------------------------------------------------ sound

/// The preset for right now: the one of the first listed program that is playing, else the
/// chosen one. A preset that no longer exists is flat.
#[cfg(target_os = "linux")]
pub fn active_preset<'a>(s: &'a Settings, playing: &[String]) -> &'a str {
    s.eq_apps.iter().find(|(app, _)| playing.contains(app)).map_or(&s.eq_preset, |(_, preset)| preset)
}

#[cfg(target_os = "linux")]
pub fn preset_gains(s: &Settings, name: &str) -> sound::Gains {
    let custom = s.eq_custom.iter().find(|p| p.name == name).map(|p| p.gains);
    custom.or_else(|| sound::PRESETS.iter().find(|(n, _)| *n == name).map(|(_, g)| *g)).unwrap_or_default()
}

/// A program's choice in `eq_apps` that isn't a preset: no equalizer while it plays.
pub const EQ_NONE: &str = "Off";
pub const FIRST_PRESET: &str = "FPS";

/// A name no preset has yet: "Custom", "Custom 2", …
#[cfg(target_os = "linux")]
pub fn free_preset_name(s: &Settings, wanted: &str) -> String {
    let taken = |n: &str| n == EQ_NONE || sound::PRESETS.iter().any(|(p, _)| *p == n) || s.eq_custom.iter().any(|p| p.name == n);
    let base = if wanted.trim().is_empty() { "Custom" } else { wanted.trim() };
    if !taken(base) {
        return base.to_string();
    }
    (2..).map(|i| format!("{base} {i}")).find(|n| !taken(n)).unwrap()
}

/// Changing the user's own preset edits it; changing a built-in one starts a copy.
#[cfg(target_os = "linux")]
pub fn edit_preset(s: &mut Settings, gains: sound::Gains) {
    match s.eq_custom.iter_mut().find(|p| p.name == s.eq_preset) {
        Some(p) => p.gains = gains,
        None => {
            let name = free_preset_name(s, "Custom");
            s.eq_custom.push(Preset { name: name.clone(), gains });
            s.eq_preset = name;
        }
    }
}

#[cfg(target_os = "linux")]
fn sound_worker(st: Shared, ctx: Context, rx: &Receiver<(String, sound::Cmd)>) {
    let mut equalizer = sound::Equalizer::default();
    let problem = sound::eq_problem();
    let mut preview = None;
    loop {
        let (settings, usb) = {
            let s = lock_state(&st);
            let on = s.headset.ok().filter(|h| h.battery != audio::Battery::Off);
            (s.settings.clone(), on.or(s.headset.ok()).and_then(|h| h.usb))
        };
        // no pactl, or PipeWire is restarting: no sound controls, and nothing to equalize
        let snap = sound::snapshot(usb).unwrap_or_default();
        let gains = preview.unwrap_or_else(|| preset_gains(&settings, active_preset(&settings, &snap.playing)));
        let want = snap.sound.as_ref().filter(|_| settings.eq_on && problem.is_none()).map(|s| (s.out.id.as_str(), s.name.as_str(), gains));
        let eq_error = match equalizer.apply(want, snap.eq_loaded) {
            Err(e) => Some(format!("{e:#}")),
            Ok(()) => problem.clone().filter(|_| settings.eq_on),
        };
        let changed = {
            let mut s = lock_state(&st);
            let changed = s.sound != snap.sound || s.playing != snap.playing || s.eq_error != eq_error;
            s.sound = snap.sound.clone();
            s.playing = snap.playing;
            s.eq_error = eq_error;
            changed
        };
        if changed {
            ctx.request_repaint();
        }

        let first = match rx.recv_timeout(Duration::from_secs(2)) {
            Ok(cmd) => cmd,
            Err(RecvTimeoutError::Timeout) => continue,
            Err(RecvTimeoutError::Disconnected) => return,
        };
        // a dragged equalizer slider sends many; only the last one matters
        for (target, cmd) in std::iter::once(first).chain(rx.try_iter()) {
            match cmd {
                sound::Cmd::Preview(g) => preview = Some(g),
                sound::Cmd::Refresh => preview = None,
                cmd => match &snap.sound {
                    Some(s) if cmd.target(s) != Some(target.as_str()) => {
                        toast(&st, &ctx, "The headset just changed, so nothing was set. Try again.", true);
                    }
                    Some(s) => {
                        if let Err(e) = sound::run(&cmd, s) {
                            toast(&st, &ctx, format!("Headset sound: {e:#}"), true);
                        }
                    }
                    None => not_connected(&st, &ctx, "Headset"),
                },
            }
        }
    }
}

/// The (field, value) commands to re-send to a headset that just came back: only values
/// the headset last confirmed (State.conf_*, Some), so a fresh install pushes nothing onto
/// the headset, and a still-pending edit in Settings is not pushed here — its own queued
/// command re-sends it.
fn reapply_list(s: &State) -> Vec<(HField, u32)> {
    let mut v = Vec::new();
    if let Some(x) = s.conf_sidetone {
        v.push((HField::Sidetone, x));
    }
    if let Some(x) = s.conf_idle {
        v.push((HField::Idle, x));
    }
    v
}

/// The todo list is computed under the lock and the lock released before any device I/O:
/// holding it across the loop would stall the UI during each write and deadlock the worker
/// on the first failed re-send, when `toast` locks the same mutex. Returns the failed entries.
/// `caps` comes from the headset that just became usable.
fn reapply_with(
    st: &Shared,
    ctx: &Context,
    set: impl Fn(&str, u32) -> anyhow::Result<()>,
    caps: (bool, bool),
) -> Vec<Resend> {
    let todo = reapply_list(&lock_state(st));
    let (sidetone, idle) = caps;
    let mut failed = Vec::new();
    for (field, value) in todo {
        // a headset that cannot do sidetone or auto-off must not get the previous one's values
        if (field == HField::Sidetone && !sidetone) || (field == HField::Idle && !idle) {
            continue;
        }
        if let Err(e) = set(field.flag(), value) {
            let name = field.name();
            toast(st, ctx, format!("Headset: couldn't re-apply {name}: {e:#}"), true);
            failed.push(Resend { field, value, edit: None, attempts: 1 });
        }
    }
    failed
}

/// One writable headset setting: how to reach its stored value, confirmed value and edit
/// counter in State.
#[derive(Clone, Copy, Debug, PartialEq)]
enum HField {
    Sidetone,
    Idle,
}

impl HField {
    fn flag(self) -> &'static str {
        match self {
            Self::Sidetone => "-s",
            Self::Idle => "-i",
        }
    }
    fn ok(self) -> &'static str {
        match self {
            Self::Sidetone => "Sidetone set",
            Self::Idle => "Auto-off set",
        }
    }
    fn name(self) -> &'static str {
        match self {
            Self::Sidetone => "sidetone",
            Self::Idle => "auto-off",
        }
    }
    fn value(self, s: &mut State) -> &mut Option<u32> {
        match self {
            Self::Sidetone => &mut s.settings.sidetone,
            Self::Idle => &mut s.settings.idle_minutes,
        }
    }
    fn conf(self, s: &mut State) -> &mut Option<u32> {
        match self {
            Self::Sidetone => &mut s.conf_sidetone,
            Self::Idle => &mut s.conf_idle,
        }
    }
    fn seq(self, s: &mut State) -> &mut u64 {
        match self {
            Self::Sidetone => &mut s.sidetone_seq,
            Self::Idle => &mut s.idle_seq,
        }
    }
}

/// The slider already saved `v` as edit `seq`; if the headset took it, remember it as the new
/// confirmed value, otherwise put the last confirmed value back — but only while this
/// command is still the newest edit for the field, so an older failed command whose value
/// merely repeats the newest one can't revert the stored value out from under the newer edit.
fn set_or_revert(
    st: &Shared,
    ctx: &Context,
    f: HField,
    seq: u64,
    v: u32,
    resend: &mut Vec<Resend>,
    set: impl Fn(&str, u32) -> Result<(), HeadsetFailure>,
) {
    let (r, timed_out) = match set(f.flag(), v) {
        Ok(()) => (Ok(()), false),
        Err(HeadsetFailure::Check(e)) => (Err(e), false),
        Err(HeadsetFailure::Write(e)) => {
            let timeout = e.downcast_ref::<std::io::Error>().is_some_and(|e| e.kind() == std::io::ErrorKind::TimedOut);
            (Err(e), timeout)
        }
    };
    if r.is_ok() || timed_out {
        // a newer write, even one that timed out, must not leave an older retry queued:
        // that retry would put the previous value back on the headset
        resend.retain(|retry| retry.field != f);
        if timed_out {
            resend.push(Resend { field: f, value: v, edit: Some(seq), attempts: 1 });
        }
    }
    update(st, ctx, |s| {
        if r.is_ok() {
            *f.conf(s) = Some(v);
        } else {
            // A timeout can still succeed on retry. Until then keep the last
            // accepted value on the slider, on disk and in the reconnect list.
            let c = *f.conf(s);
            revert_if_latest(s, f, seq, v, c);
        }
    });
    report(st, ctx, r, f.ok());
}

/// Revert the stored field when `seq` is still the newest edit stored for it; a newer edit
/// owns the field now and its own command will revert (or confirm) it.
fn revert_if_latest(s: &mut State, f: HField, seq: u64, v: u32, confirmed: Option<u32>) {
    if *f.seq(s) == seq {
        revert_to_confirmed(f.value(s), v, confirmed);
    }
}

/// Put the last confirmed value back when the stored one is still the value that failed.
fn revert_to_confirmed(f: &mut Option<u32>, v: u32, confirmed: Option<u32>) {
    if *f == Some(v) {
        *f = confirmed;
    }
}

// --------------------------------------------------------------- keyboard

#[cfg(target_os = "linux")]
fn keyboard(st: Shared, ctx: Context, rx: &Receiver<KeyboardCmd>) {
    use crate::keyboard;
    let dir = dirs::config_dir().filter(|_| keyboard::can_remap());
    let mut read_at = None;
    loop {
        let before = lock_state(&st).keyboards.ok().cloned().unwrap_or_default();
        let boards = match keyboard::list(&before) {
            Ok(k) if k.is_empty() => Dev::Missing("No keyboard is plugged in.".into()),
            Ok(k) => Dev::Ok(k),
            Err(e) => Dev::Missing(format!("{e:#}")),
        };
        // KDE's own settings page edits the same list, so read it again whenever the file changed
        let changed_at = dir.as_ref().and_then(|d| d.join("kxkbrc").metadata().ok()?.modified().ok());
        let options = (read_at != Some(changed_at)).then(|| match &dir {
            Some(d) => keyboard::options(d).map_or_else(|e| Dev::Missing(format!("{e:#}")), Dev::Ok),
            None => Dev::Missing("Changing keys needs KDE Plasma 6 on Wayland.".into()),
        });
        // a failed read is tried again: installing a missing tool does not change the file
        if !matches!(options, Some(Dev::Missing(_))) {
            read_at = Some(changed_at);
        }
        update(&st, &ctx, |s| {
            s.keyboards = boards;
            if let Some(o) = options {
                s.xkb = o;
            }
        });

        let cmd = match rx.recv_timeout(Duration::from_secs(3)) {
            Ok(cmd) => cmd,
            Err(RecvTimeoutError::Timeout) => continue,
            Err(RecvTimeoutError::Disconnected) => return,
        };
        let Some(dir) = &dir else { continue };
        let (r, done) = match cmd {
            KeyboardCmd::Set(key, to) => {
                let r = if to.is_some() && key.name == "Caps Lock" && keyboard::caps_lock_on() {
                    Err(anyhow::anyhow!("Caps Lock is on. Switch it off first, or you'd be stuck in capitals."))
                } else {
                    key.set(dir, to)
                };
                (r, format!("{}: {}", key.name, key.label(to)))
            }
            KeyboardCmd::Reset => (keyboard::reset(dir), "The key changes are undone.".into()),
        };
        report(&st, &ctx, r.and_then(|()| keyboard::tell_kwin()), &done);
        read_at = None; // show what KDE has now, also after a failure
    }
}

// --------------------------------------------------------------- keychron

/// The keyboard as it was before Rig Hub changed anything, for "put it back".
#[cfg(target_os = "linux")]
pub fn keychron_backup(pid: u16) -> Option<PathBuf> {
    Some(dirs::config_dir()?.join("rig-hub").join(format!("keychron-{pid:04x}-before.json")))
}

#[cfg(target_os = "linux")]
fn keychron_read(c: &crate::via::Conn) -> anyhow::Result<crate::via::Live> {
    let live = crate::via::read(&c.dev, c.board)?;
    let path = keychron_backup(c.board.pid).ok_or_else(|| anyhow::anyhow!("There is no config folder for the keyboard's backup."))?;
    if !path.exists() {
        // no backup, no editing: it is the only way back to what the user had
        let _ = path.parent().map(std::fs::create_dir_all);
        if !crate::write_atomic(&path, serde_json::to_vec_pretty(&live.cfg)?, true) {
            anyhow::bail!("Couldn't save a backup of the keyboard to {}.", path.display());
        }
    }
    Ok(live)
}

/// A write failed and the keyboard was read again: the edits wait on, and lights that were only
/// a preview don't count as saved.
#[cfg(target_os = "linux")]
fn keep_edits(old: crate::via::Live, new: &mut crate::via::Live) {
    if old.cfg.fits(&new.cfg, new.macro_space).is_ok() {
        new.saved = new.cfg.with_lights(&old.saved);
        new.cfg = old.cfg;
    }
}

#[cfg(target_os = "linux")]
fn keychron(st: Shared, ctx: Context, rx: &Receiver<KeychronCmd>) {
    use crate::via;

    // nobody asks the keyboard anything until the Keyboard page opens
    let mut wanted = false;
    // the connection, and what the keyboard has for sure
    let mut conn: Option<(via::Conn, via::Live)> = None;
    let mut unsaved = via::Unsaved::default();
    let mut down: Vec<bool> = Vec::new();
    loop {
        let watching = conn.is_some() && lock_state(&st).kc_watch.is_some_and(|t| t.elapsed() < Duration::from_secs(1));
        if !watching {
            down.clear();
        }
        let got = if !wanted {
            rx.recv().map_err(|_| RecvTimeoutError::Disconnected)
        } else {
            rx.recv_timeout(if watching { Duration::from_millis(8) } else { Duration::from_secs(2) })
        };
        let mut cmd = match got {
            Ok(cmd) => Some(cmd),
            Err(RecvTimeoutError::Timeout) => None,
            Err(RecvTimeoutError::Disconnected) => return,
        };
        wanted = true;

        if conn.as_ref().is_some_and(|(c, _)| c.gone()) {
            conn = None;
            unsaved = Default::default();
            update(&st, &ctx, |s| s.keychron = Dev::Missing(String::new()));
        }
        if conn.is_none() && matches!(cmd, Some(KeychronCmd::Preview | KeychronCmd::Save | KeychronCmd::ResetKeys)) {
            not_connected(&st, &ctx, "The keyboard");
            cmd = None;
        }

        let mut reread = conn.is_none() || matches!(cmd, Some(KeychronCmd::Load | KeychronCmd::ResetKeys));
        // after an error the edits stay, so the user can try again
        let mut failed = false;
        if let Some((c, live)) = &mut conn {
            let edits = lock_state(&st).keychron.ok().cloned();
            let mut put = |live: &mut via::Live, want: via::Config| {
                via::write(&c.dev, &live.cfg, &want, live.macro_space, &mut unsaved).map(|()| live.cfg = want)
            };
            let r = match (&cmd, edits) {
                (Some(KeychronCmd::Preview), Some(e)) => {
                    let want = live.cfg.with_lights(&e.cfg);
                    put(live, want)
                }
                (Some(KeychronCmd::Save), Some(e)) => {
                    update(&st, &ctx, |s| s.busy = Some(KEYCHRON_BUSY));
                    let r = put(live, e.cfg.clone()).and_then(|()| via::save(&c.dev, &live.cfg, live.macro_space, &mut unsaved));
                    update(&st, &ctx, |s| {
                        finish_keychron_save(s);
                        if let (Ok(()), Dev::Ok(now)) = (&r, &mut s.keychron) {
                            now.saved = e.cfg;
                            now.macros_off = false;
                            set_toast(s, "Saved on the keyboard", false);
                        }
                    });
                    r
                }
                // what is read next must be what the keyboard keeps, not a preview
                (Some(KeychronCmd::Load | KeychronCmd::ResetKeys), Some(e)) => {
                    let want = live.cfg.with_lights(&e.saved);
                    let r = put(live, want);
                    match cmd {
                        Some(KeychronCmd::ResetKeys) => r.and_then(|()| via::reset_keys(&c.dev)),
                        _ => r,
                    }
                }
                _ => Ok(()),
            };
            let r = r.and_then(|()| {
                // the Mac/Windows switch can move while the page is open
                if matches!(cmd, Some(KeychronCmd::Watch)) && !reread {
                    let base = via::base(&c.dev)?;
                    if base != live.base {
                        live.base = base;
                        update(&st, &ctx, |s| {
                            if let Dev::Ok(now) = &mut s.keychron {
                                now.base = base;
                            }
                        });
                    }
                }
                if !watching || reread {
                    return Ok(());
                }
                let now = via::held(&c.dev, c.board)?;
                down.resize(now.len(), false);
                let new: Vec<_> = (0..now.len()).filter(|i| now[*i] != down[*i]).map(|i| (Instant::now(), i, now[i])).collect();
                down = now;
                if !new.is_empty() {
                    update(&st, &ctx, |s| {
                        // the page may have stopped looking during this read
                        if s.kc_watch.is_some() {
                            s.kc_events.extend(new);
                        }
                    });
                }
                Ok(())
            });
            if let Err(e) = r {
                toast(&st, &ctx, format!("{e:#}"), true);
                reread = true;
                failed = true;
            }
        }
        if !reread {
            continue;
        }

        let opened = match conn.take() {
            Some((c, _)) => Ok(Some(c)),
            None => via::open(),
        };
        let found = opened.and_then(|c| match c {
            Some(c) => keychron_read(&c).map(|live| Some((c, live))),
            None => Ok(None),
        });
        let dev = match &found {
            Ok(Some((_, live))) => Dev::Ok(live.clone()),
            Ok(None) => Dev::Missing(String::new()),
            Err(e) => Dev::Missing(format!("{e:#}")),
        };
        conn = found.ok().flatten();
        update(&st, &ctx, |s| {
            let old = std::mem::replace(&mut s.keychron, dev);
            if let (true, Dev::Ok(old), Dev::Ok(new)) = (failed, old, &mut s.keychron) {
                keep_edits(old, new);
            }
        });
        if !failed {
            unsaved = Default::default();
        }
    }
}

// -------------------------------------------------------------------- mic

fn mic(st: Shared, ctx: Context, rx: &Receiver<MicCmd>) {
    mic_with(st, ctx, rx, || {
        let card = audio::find_card("Yeti").or_else(|| audio::find_card("Blue Microphones"))?;
        let (monitor, gain) = audio::mixer_get(&card, "Mic");
        let (speaker, _) = audio::mixer_get(&card, "Speaker");
        Some(Mic { card, monitor, gain, speaker })
    }, |card, cmd| audio::mixer_set(card, cmd.control, cmd.direction, &cmd.value));
}

fn mic_with(
    st: Shared, ctx: Context, rx: &Receiver<MicCmd>,
    poll: impl Fn() -> Option<Mic>,
    set: impl Fn(&str, &MicCmd) -> anyhow::Result<()>,
) {
    loop {
        let dev = match poll() {
            Some(m) => Dev::Ok(m),
            None => Dev::Missing("No Blue Yeti found.".into()),
        };
        let card = dev.ok().map(|m| m.card.clone());
        update(&st, &ctx, |s| {
            if s.mic.ok().map(|m| &m.card) != card.as_ref() {
                s.mic_mute_pending = None;
            }
            s.mic = dev;
        });

        // short poll: the mute button on the mic flips the capture switch
        match rx.recv_timeout(Duration::from_secs(3)) {
            Ok(cmd) => {
                match card {
                    Some(card) if card == cmd.card => {
                        let r = set(&card, &cmd);
                        update(&st, &ctx, |s| mic_done(s, &r, &cmd));
                        if let Err(e) = r {
                            toast(&st, &ctx, format!("Mic: {e:#}"), true);
                        }
                    }
                    _ => {
                        update(&st, &ctx, |s| finish_mic_cmd(s, &cmd));
                        not_connected(&st, &ctx, "Mic");
                    }
                }
            }
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => return,
        }
    }
}

/// A dropped or completed click must not clear a newer request.
fn finish_mic_cmd(st: &mut State, cmd: &MicCmd) {
    let mute = matches!((cmd.control, cmd.direction, cmd.value.as_str()), ("Mic", "capture", "cap" | "nocap"));
    if mute && cmd.seq == st.mic_mute_seq {
        st.mic_mute_pending = None;
    }
}

fn helper_timed_out(e: &anyhow::Error) -> bool {
    e.chain().any(|c| c.downcast_ref::<std::io::Error>().is_some_and(|e| e.kind() == std::io::ErrorKind::TimedOut))
        || format!("{e:#}").contains("timed out")
}

fn mic_done(st: &mut State, r: &anyhow::Result<()>, cmd: &MicCmd) {
    // Clear only the matching request. Even an older successful command
    // updates the confirmed switch in case the next request fails.
    finish_mic_cmd(st, cmd);
    if let Err(e) = r {
        if cmd.seq != 0 && helper_timed_out(e)
            && let Dev::Ok(m) = &mut st.mic
        {
            // The switch may have changed. Hide it until the immediate repoll.
            m.gain = None;
        }
        return;
    }
    let Dev::Ok(m) = &mut st.mic else { return };
    match (cmd.control, cmd.direction, cmd.value.as_str()) {
        ("Mic", "capture", "cap") => {
            if let Some(g) = &mut m.gain {
                g.on = true;
            }
        }
        ("Mic", "capture", "nocap") => {
            if let Some(g) = &mut m.gain {
                g.on = false;
            }
        }
        ("Mic", "capture", v) => {
            if let (Some(g), Ok(v)) = (&mut m.gain, v.parse()) {
                g.value = v;
            }
        }
        ("Mic", "playback", v) => {
            if let (Some(l), Ok(v)) = (&mut m.monitor, v.parse()) {
                l.value = v;
            }
        }
        ("Speaker", "playback", v) => {
            if let (Some(l), Ok(v)) = (&mut m.speaker, v.parse()) {
                l.value = v;
            }
        }
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn settings_save_preserves_another_instances_changes() {
        let dir = std::env::temp_dir().join(format!("rig-hub-test-merge-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let p = dir.join("settings.json");
        assert!(Settings::default().save_at(&p));
        let mut a = Settings::load_from(&p);
        let mut b = Settings::load_from(&p);
        let mut saved = b.clone();
        a.theme = "Nord".into();
        assert!(a.save_at(&p));
        b.notify_battery = false;
        let st = Arc::new(Mutex::new(State { settings: b, ..Default::default() }));
        crate::save_settings_if_changed(&st, &mut saved, &mut false, &|s| s.save_at(&p), &|| Settings::load_quiet(&p));
        let actual = Settings::load_from(&p);
        assert_eq!(actual.theme, "Nord");
        assert!(!actual.notify_battery);
        assert_eq!(saved, actual);
        assert_eq!(lock_state(&st).settings, actual);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn settings_merge_takes_only_changed_fields_even_on_conflict() {
        let baseline = Settings::default();
        let mut pending = Settings { theme: "Light".into(), notify_dpi: false, ..baseline.clone() };
        let disk = Settings { theme: "Nord".into(), ..baseline.clone() };
        pending.apply_changes(&baseline, &disk);
        assert_eq!(pending, Settings { notify_dpi: false, ..disk });
    }

    #[test]
    fn a_locally_confirmed_value_wins_over_a_conflicting_disk_edit() {
        // baseline angle 0; disk hand-edited to 90; the worker just stored the
        // device-confirmed 180 — the save must keep 180, not the stale disk 90
        let dir = std::env::temp_dir().join(format!("rig-hub-test-conflict-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let p = dir.join("settings.json");
        let baseline = Settings::default();
        assert!(baseline.save_at(&p));
        let mut disk = Settings::load_from(&p);
        disk.lcd_angle = 90.0;
        assert!(disk.save_at(&p));
        let mut saved = baseline.clone();
        let pending = Settings { lcd_angle: 180.0, ..Default::default() };
        let st = Arc::new(Mutex::new(State { settings: pending, ..Default::default() }));
        crate::save_settings_if_changed(&st, &mut saved, &mut false, &|s| s.save_at(&p), &|| Settings::load_quiet(&p));
        assert_eq!(Settings::load_from(&p).lcd_angle, 180.0, "the locally confirmed value must win the conflict");
        assert_eq!(lock_state(&st).settings.lcd_angle, 180.0);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn an_external_headset_edit_stays_on_disk_but_is_not_shown_as_applied() {
        // confirmed sidetone 64; disk hand-edited to 80; a local theme change triggers a
        // save: the 80 must be preserved on disk, but live settings keep the confirmed 64
        // (conf_sidetone owns what the headset has; reapply re-sends it on reconnect)
        let dir = std::env::temp_dir().join(format!("rig-hub-test-devfield-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let p = dir.join("settings.json");
        let base = Settings { sidetone: Some(64), ..Default::default() };
        assert!(base.save_at(&p));
        let mut disk = Settings::load_from(&p);
        disk.sidetone = Some(80);
        assert!(disk.save_at(&p));
        let mut saved = base.clone();
        let st = Arc::new(Mutex::new(State::new(base.clone())));
        lock_state(&st).settings.theme = "Nord".into(); // the local change that triggers the save
        crate::save_settings_if_changed(&st, &mut saved, &mut false, &|s| s.save_at(&p), &|| Settings::load_quiet(&p));
        let on_disk = Settings::load_from(&p);
        assert_eq!(on_disk.sidetone, Some(80), "the external edit is preserved on disk");
        assert_eq!(on_disk.theme, "Nord");
        let s = lock_state(&st);
        assert_eq!(s.settings.sidetone, Some(64), "live settings keep the confirmed value; the import must not show as applied");
        assert_eq!(s.conf_sidetone, Some(64));
        assert_eq!(saved.sidetone, Some(64), "the baseline tracks live state, not the unconfirmed disk value");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn unchanged_or_unreadable_disk_keeps_pending_settings() {
        let dir = std::env::temp_dir().join(format!("rig-hub-test-quiet-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let p = dir.join("settings.json");
        let mut saved = Settings::default();
        assert!(saved.save_at(&p));
        let st = Arc::new(Mutex::new(State::default()));
        for angle in [90.0, 180.0] {
            if angle == 180.0 {
                std::fs::write(&p, b"garbage").unwrap();
                assert_eq!(Settings::load_quiet(&p), None);
            }
            let pending = Settings { lcd_angle: angle, theme: "Nord".into(), ..Default::default() };
            lock_state(&st).settings = pending.clone();
            crate::save_settings_if_changed(&st, &mut saved, &mut false, &|s| s.save_at(&p), &|| Settings::load_quiet(&p));
            assert_eq!(Settings::load_quiet(&p), Some(pending));
        }
        std::fs::write(&p, br#"{"theme":"Nord","notify_dpi":42,"sidetone":500}"#).unwrap();
        assert_eq!(Settings::load_quiet(&p), Some(Settings { theme: "Nord".into(), ..Default::default() }));
        assert!(!dir.join("settings.json.bad").exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn keychron_save_hands_the_spinner_back_to_a_running_upload() {
        let mut s = State { busy: Some(KEYCHRON_BUSY), lcd_running: true, ..Default::default() };
        finish_keychron_save(&mut s);
        assert_eq!(s.busy, Some(LCD_BUSY));
        s.busy = Some(MOUSE_BUSY);
        finish_keychron_save(&mut s);
        assert_eq!(s.busy, Some(MOUSE_BUSY));
        s.busy = Some(KEYCHRON_BUSY);
        s.lcd_running = false;
        finish_keychron_save(&mut s);
        assert_eq!(s.busy, None);
    }

    #[test]
    fn cooler_crash_keeps_a_queued_upload_pending() {
        // crash while the upload runs: it's gone, so the controls unlock
        let mut s = State { lcd_pending: true, lcd_running: true, busy: Some(LCD_BUSY), ..Default::default() };
        cooler_reset(&mut s);
        assert!(!s.lcd_pending && !s.lcd_running && s.busy.is_none());
        // crash before the worker took it: it still runs after the restart, so stay locked
        let mut s = State { lcd_pending: true, busy: Some(MOUSE_BUSY), ..Default::default() };
        cooler_reset(&mut s);
        assert!(s.lcd_pending, "a queued upload must keep the controls locked across a restart");
        assert_eq!(s.busy, Some(MOUSE_BUSY), "the mouse's marker is not ours to clear");
    }

    #[test]
    fn a_dropped_upload_without_cooler_is_reported() {
        let ctx = Context(Arc::new(Mutex::new(egui::Context::default())));
        // a Show dropped because the cooler is gone clears pending and raises an error toast
        let st: Shared = Arc::new(Mutex::new(State { lcd_pending: true, ..Default::default() }));
        dropped(&st, &ctx, &CoolerCmd::Show("img.png".into(), 90.0));
        let s = lock_state(&st);
        assert!(!s.lcd_pending);
        let t = s.toast.as_ref().expect("a dropped upload must be reported");
        assert!(t.error && t.text.contains("not uploaded"));
        // other dropped commands leave a queued upload alone, but still say the cooler is gone
        let st: Shared = Arc::new(Mutex::new(State { lcd_pending: true, ..Default::default() }));
        dropped(&st, &ctx, &CoolerCmd::Brightness(50));
        let s = lock_state(&st);
        assert!(s.lcd_pending);
        let t = s.toast.as_ref().expect("a dropped command must not vanish silently");
        assert!(t.error && t.text.contains("Cooler is not connected"), "{}", t.text);
    }

    #[test]
    fn a_dropped_command_for_a_missing_device_says_so() {
        let ctx = Context(Arc::new(Mutex::new(egui::Context::default())));
        let st: Shared = Arc::new(Mutex::new(State::default()));
        not_connected(&st, &ctx, "Mic");
        let s = lock_state(&st);
        let t = s.toast.as_ref().unwrap();
        assert!(t.error && t.text.contains("Mic is not connected"), "{}", t.text);
    }

    #[test]
    fn unseen_errors_stop_piling_up() {
        let mut s = State::default();
        (0..10_000).for_each(|i| set_toast(&mut s, format!("error {i}"), true));
        let text = s.toast.unwrap().text;
        assert!(text.starts_with("error 0; error 1;") && text.len() < 2100);
    }

    #[test]
    fn an_unseen_error_toast_is_preserved_even_when_stale() {
        let st: Shared = Arc::new(Mutex::new(State::default()));
        let ctx = Context(Arc::new(Mutex::new(egui::Context::default())));
        toast(&st, &ctx, "first failure", true);
        // the worker can finish before the UI renders: both messages must survive
        toast(&st, &ctx, "second failure", true);
        {
            let s = lock_state(&st);
            let t = s.toast.as_ref().unwrap();
            assert!(t.error && !t.shown);
            assert_eq!(t.text, "first failure; second failure");
        }
        // once the UI has shown it long enough to read, a new toast replaces it normally
        {
            let mut s = lock_state(&st);
            let t = s.toast.as_mut().unwrap();
            t.shown = true;
            t.at = Instant::now() - Duration::from_secs(4);
        }
        toast(&st, &ctx, "fresh result", false);
        assert_eq!(lock_state(&st).toast.as_ref().unwrap().text, "fresh result");
        // a stale unseen error (e.g. the dialog stayed open past its lifetime) still folds
        // in a late worker result and gets a fresh timer, so it is displayed, not lost
        let mut s = State {
            toast: Some(Toast {
                text: "stale error".into(),
                error: true,
                at: Instant::now() - Duration::from_secs(60),
                shown: false,
            }),
            ..Default::default()
        };
        set_toast(&mut s, "late result", true);
        let t = s.toast.as_ref().unwrap();
        assert_eq!(t.text, "stale error; late result");
        assert!(!toast_expired(t, false), "the folded toast must not expire before it is shown");
    }

    /// writes a temp file that looks left behind by a crash: older than `STALE_TMP`
    fn write_stale(p: &Path) {
        std::fs::write(p, "stale").unwrap();
        let old = std::time::SystemTime::now() - STALE_TMP * 2;
        std::fs::File::options().write(true).open(p).unwrap().set_modified(old).unwrap();
    }

    #[test]
    fn battery_warn_notifies_once_at_15_and_rearms_above_20_or_on_charging() {
        use audio::Battery::*;
        use Warned::*;
        // at or below 15% and not warned yet: notify and remember
        assert_eq!(battery_warn(&Level(10), No), (Some(Low), Low));
        assert_eq!(battery_warn(&Level(15), No), (Some(Low), Low));
        // already warned: no repeat notification
        assert_eq!(battery_warn(&Level(10), Low), (None, Low));
        // 16-20% is the hysteresis band: no notify, no re-arm
        assert_eq!(battery_warn(&Level(17), Low), (None, Low));
        assert_eq!(battery_warn(&Level(20), Low), (None, Low));
        // above 20% re-arms the warning
        assert_eq!(battery_warn(&Level(21), Critical), (None, No));
        // charging re-arms too
        assert_eq!(battery_warn(&Charging(None), Low), (None, No));
        assert_eq!(battery_warn(&Charging(Some(80)), No), (None, No));
        // anything else leaves the flag alone
        assert_eq!(battery_warn(&Off, Low), (None, Low));
        // an unknown level never notifies, but a real 0% still warns
        assert_eq!(battery_warn(&Unknown, No), (None, No));
        assert_eq!(battery_warn(&Level(0), No), (Some(Critical), Critical));
        assert_eq!(battery_warn(&Off, No), (None, No));
        // the second warning at 5%, once, and going back up a little doesn't repeat the first
        assert_eq!(battery_warn(&Level(5), Low), (Some(Critical), Critical));
        assert_eq!(battery_warn(&Level(4), Critical), (None, Critical));
        assert_eq!(battery_warn(&Level(9), Critical), (None, Critical));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn only_a_higher_firmware_is_an_update() {
        let newer = |have, newest| KcFirmware { have, newest, check: UpdateCheck::Done }.newer();
        assert_eq!(newer([1, 1, 2], Some([1, 1, 10])).as_deref(), Some("1.1.10"));
        assert_eq!([newer([1, 1, 2], Some([1, 1, 2])), newer([1, 1, 2], Some([1, 0, 9])), newer([1, 1, 2], None)], [None, None, None]);
    }

    #[test]
    fn an_update_check_tells_newest_from_failed() {
        let at = |v: &str| format!("HTTP/2 302\r\nlocation: https://github.com/x/y/releases/tag/v{v}\r\n");
        assert_eq!(update_result(&at("0.1.0-alpha.9"), "0.1.0-alpha.7"), (Some("0.1.0-alpha.9".into()), UpdateCheck::Done));
        assert_eq!(update_result(&at("0.1.0-alpha.7"), "0.1.0-alpha.7"), (None, UpdateCheck::Done));
        // offline is not "you have the newest"
        assert_eq!(update_result("", "0.1.0-alpha.7"), (None, UpdateCheck::Failed));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_device_name_cannot_put_markup_in_a_notification() {
        assert_eq!(plain("A & B <a>"), "A &amp; B &lt;a&gt;");
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_playing_game_picks_its_preset() {
        let mut s = Settings { eq_preset: "FPS".into(), ..Default::default() };
        s.eq_apps.insert("java".into(), "MOBA".into());
        assert_eq!(active_preset(&s, &["Vivaldi".into()]), "FPS");
        assert_eq!(active_preset(&s, &["Vivaldi".into(), "java".into()]), "MOBA");
        // a deleted preset is flat, not a crash
        assert_eq!(preset_gains(&s, "gone"), [0.0; 10]);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn built_in_presets_are_copied_and_own_ones_edited() {
        let mut s = Settings { eq_preset: "FPS".into(), ..Default::default() };
        edit_preset(&mut s, [1.0; 10]);
        edit_preset(&mut s, [2.0; 10]);
        assert_eq!((s.eq_preset.as_str(), s.eq_custom.len()), ("Custom", 1));
        assert_eq!(preset_gains(&s, "Custom"), [2.0; 10]);
        // starting from a built-in again doesn't overwrite the first copy
        s.eq_preset = "MOBA".into();
        edit_preset(&mut s, [3.0; 10]);
        assert_eq!(s.eq_preset, "Custom 2");
        assert_eq!(preset_gains(&s, "Custom"), [2.0; 10]);
        assert_eq!(free_preset_name(&s, " FPS "), "FPS 2");
        assert_eq!(free_preset_name(&s, EQ_NONE), "Off 2");
        assert_eq!((sound::PRESETS[0].0, preset_gains(&s, EQ_NONE)), (FIRST_PRESET, [0.0; 10]));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn migrating_flat_preserves_lights_headsets_and_custom_equalizer_settings() {
        let path = std::env::temp_dir().join(format!("rig-hub-flat-{}.json", std::process::id()));
        let old = serde_json::json!({
            "lights": { "on": true },
            "headset_name": "A", "sidetone": 31, "idle_minutes": 10,
            "other_headsets": { "B": { "sidetone": 42, "idle_minutes": 15 } },
            "eq_on": true, "eq_preset": "Flat", "eq_apps": { "game": "Mine", "player": "Flat" },
            "eq_custom": [{ "name": "Mine", "gains": [1,0,0,0,0,0,0,0,0,-2] }]
        });
        std::fs::write(&path, old.to_string()).unwrap();
        let s = Settings::load_from(&path);
        assert!(s.lights.on && s.eq_on);
        assert_eq!((s.headset_name.as_deref(), s.sidetone, s.idle_minutes), (Some("A"), Some(31), Some(10)));
        assert_eq!(s.other_headsets["B"], HeadsetValues { sidetone: Some(42), idle_minutes: Some(15) });
        assert_eq!((s.eq_preset.as_str(), s.eq_apps["player"].as_str(), s.eq_apps["game"].as_str()), (EQ_NONE, EQ_NONE, "Mine"));
        assert_eq!(preset_gains(&s, "Mine"), [1.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, -2.0]);
        assert!(s.save_at(&path));
        assert_eq!(Settings::load_from(&path), s);
        std::fs::remove_file(path).unwrap();
    }

    /// "Flat" was a preset that did nothing, next to a switch that did the same.
    #[test]
    fn flat_from_older_versions_becomes_off() {
        let load = |v: serde_json::Value| {
            let serde_json::Value::Object(map) = v else { panic!() };
            Settings::parse_fields(map).0
        };
        let s = load(serde_json::json!({ "eq_on": true, "eq_preset": "Flat", "eq_apps": { "game": "Flat" } }));
        assert_eq!((s.eq_on, s.eq_preset.as_str(), s.eq_apps["game"].as_str()), (false, FIRST_PRESET, EQ_NONE));
        // only for one game: that one keeps its preset, the rest still sounds the same
        let s = load(serde_json::json!({ "eq_on": true, "eq_preset": "Flat", "eq_apps": { "game": "MOBA" } }));
        assert_eq!((s.eq_on, s.eq_preset.as_str(), s.eq_apps["game"].as_str()), (true, EQ_NONE, "MOBA"));
        // switched off: turning it on later doesn't add a preset nobody chose
        let s = load(serde_json::json!({ "eq_on": false, "eq_preset": "Flat", "eq_apps": { "game": "MOBA" } }));
        assert_eq!((s.eq_on, s.eq_preset.as_str(), s.eq_apps["game"].as_str()), (false, EQ_NONE, "MOBA"));
        // the user's own preset may be called that now
        let own = serde_json::json!({ "eq_on": true, "eq_preset": "Flat", "eq_custom": [{ "name": "Flat", "gains": [1,0,0,0,0,0,0,0,0,0] }] });
        let s = load(own);
        assert_eq!((s.eq_on, s.eq_preset.as_str()), (true, "Flat"));
    }

    #[test]
    fn equalizer_settings_survive_a_round_trip_and_odd_gains_are_tamed() {
        let p = Preset { name: "Mine".into(), gains: [99.0, -99.0, 1.5, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0] };
        let s = Settings { eq_on: true, eq_custom: vec![p], ..Default::default() };
        let serde_json::Value::Object(map) = serde_json::to_value(&s).unwrap() else { panic!() };
        let (back, dropped) = Settings::parse_fields(map);
        assert!(back.eq_on && !dropped);
        assert_eq!(back.eq_custom[0].gains[..3], [12.0, -12.0, 1.5]);
    }

    #[test]
    fn usb_sliders_and_settings_switch_together_even_when_the_new_headset_is_off() {
        let first = audio::Headset {
            name: "First".into(), battery: audio::Battery::Level(75), sidetone: true,
            ..Default::default()
        };
        let second = audio::Headset { name: "Second".into(), battery: audio::Battery::Off, ..first.clone() };
        let mut s = State::new(Settings { sidetone: Some(64), ..Default::default() });
        select_usb_headset(&mut s, &first, &first.id());
        select_usb_headset(&mut s, &second, &second.id());

        // The UI can draw here while the worker is still checking Bluetooth.
        assert_eq!(s.headset.ok(), Some(&second));
        assert_eq!(s.settings.headset_name, Some(second.id()));
        assert_eq!(s.settings.sidetone, None);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn an_off_usb_receiver_does_not_displace_bluetooth_mid_poll() {
        let buds = bluetooth_entry("Buds".into(), None, None);
        let mut s = State { headset: Dev::Ok(buds.clone()), ..Default::default() };
        let mut usb = audio::Headset {
            name: "HS80 MAX".into(), usb: Some((0x1b1c, 0x0a97)), battery: audio::Battery::Off,
            ..Default::default()
        };
        select_usb_headset(&mut s, &usb, &usb.id());
        assert_eq!(s.headset.ok(), Some(&buds));
        assert_eq!(s.settings.headset_name, Some(usb.id()));

        usb.battery = audio::Battery::Level(75);
        select_usb_headset(&mut s, &usb, &usb.id());
        assert_eq!(s.headset.ok(), Some(&usb));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_bluetooth_headset_shows_the_battery_upower_has() {
        let b = |level: &str, charging| audio::PowerDevice { name: "x".into(), level: level.into(), charging, serial: "AA".into() };
        let got = |b| bluetooth_entry("Buds".into(), b, None).battery;
        assert_eq!(got(Some(b("70%", false))), audio::Battery::Level(70));
        assert_eq!(got(Some(b("70%", true))), audio::Battery::Charging(Some(70)));
        assert_eq!(got(Some(b("low", false))), audio::Battery::Unknown);
        assert_eq!(got(None), audio::Battery::Absent);
        // what the earbuds say themselves is better, but only when they say something
        let bud = |percent, charging| Some(audio::BudLevel { percent, charging });
        let with = |left, right| bluetooth_entry("Buds".into(), Some(b("70%", false)), Some(audio::Buds { left, right, ..Default::default() })).battery;
        assert_eq!(with(bud(40, false), bud(10, false)), audio::Battery::Level(10));
        assert_eq!(with(bud(40, false), bud(10, true)), audio::Battery::Level(40), "the one in the case is not in use");
        assert_eq!(with(bud(40, true), bud(10, true)), audio::Battery::Charging(Some(10)));
        assert_eq!(with(None, bud(30, false)), audio::Battery::Level(30));
        assert_eq!(with(None, None), audio::Battery::Level(70));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn earbuds_show_at_once_but_only_on_their_own_page() {
        let level = |id: &str| sound::Level { id: id.into(), percent: 50, muted: false };
        let mut s = State {
            headset: Dev::Ok(bluetooth_entry("Buds".into(), None, None)),
            sound: Some(sound::Sound { name: "Buds".into(), out: level("x"), mic: None, address: Some("AA".into()), usb: None, card: None }),
            ..Default::default()
        };
        let b = audio::Buds { left: Some(audio::BudLevel { percent: 40, charging: false }), ..Default::default() };
        buds_said(&mut s, "BB", b);
        assert_eq!(s.headset.ok().unwrap().buds, None);
        buds_said(&mut s, "AA", b);
        let h = s.headset.ok().unwrap();
        assert_eq!((h.buds, &h.battery), (Some(b), &audio::Battery::Level(40)));
    }

    #[test]
    fn a_headset_coming_back_reapplies_only_what_was_confirmed() {
        // fresh install (nothing ever confirmed): re-apply nothing
        assert!(reapply_list(&State::default()).is_empty());
        // confirmed values are re-sent, in a stable order
        let s = State::new(Settings { sidetone: Some(64), idle_minutes: Some(30), ..Default::default() });
        assert_eq!(reapply_list(&s), vec![(HField::Sidetone, 64), (HField::Idle, 30)]);
        // only one of them confirmed
        let s = State::new(Settings { idle_minutes: Some(0), ..Default::default() });
        assert_eq!(reapply_list(&s), vec![(HField::Idle, 0)]);
    }

    #[test]
    fn switching_headsets_keeps_confirmed_values_with_their_model() {
        let mut s = State::new(Settings { sidetone: Some(64), idle_minutes: Some(30), ..Default::default() });
        s.select_headset("A");
        s.settings.sidetone = Some(120); // queued, never acknowledged
        assert!(s.select_headset("B"));
        assert!(reapply_list(&s).is_empty());
        assert_eq!((s.settings.sidetone, s.settings.idle_minutes), (None, None));
        s.conf_idle = Some(10);
        s.settings.idle_minutes = Some(10);
        let mut restarted = State::new(serde_json::from_str(&serde_json::to_string(&s.settings).unwrap()).unwrap());
        restarted.select_headset("A");
        assert_eq!(reapply_list(&restarted), vec![(HField::Sidetone, 64), (HField::Idle, 30)]);
        restarted.select_headset("B");
        assert_eq!(reapply_list(&restarted), vec![(HField::Idle, 10)]);
    }

    #[test]
    fn saving_one_headset_preserves_another_instances_model() {
        let baseline = Settings { headset_name: Some("A".into()), sidetone: Some(12), ..Default::default() };
        let mut disk = baseline.clone();
        disk.headset_name = Some("B".into());
        disk.sidetone = Some(42);
        let incoming = Settings { sidetone: Some(24), ..baseline.clone() };
        disk.apply_changes(&baseline, &incoming);
        assert_eq!(disk.headset_name.as_deref(), Some("A"));
        assert_eq!(disk.sidetone, Some(24));
        assert_eq!(disk.other_headsets.get("B").and_then(|v| v.sidetone), Some(42));
    }

    #[test]
    fn a_saved_second_headset_cannot_replay_out_of_range_values() {
        let map = serde_json::from_str(r#"{"headset_name":"A","other_headsets":{"B":{"sidetone":500,"idle_minutes":91}}}"#).unwrap();
        let mut s = State::new(Settings::parse_fields(map).0);
        s.select_headset("B");
        assert!(reapply_list(&s).is_empty());
    }

    #[test]
    fn a_queued_headset_write_checks_the_live_model() {
        let live = audio::parse_headset(r#"{"devices":[{"product":"B","capabilities":["CAP_SIDETONE"]}]}"#).unwrap();
        let calls = std::cell::Cell::new(0);
        let set = |_: Option<&str>, _: &str, _: u32| { calls.set(calls.get() + 1); Ok(()) };
        assert!(write_headset("A", Ok(live.clone()), "-s", 120, set).is_err());
        assert_eq!(calls.get(), 0);
        assert!(write_headset("B", Ok(live), "-s", 32, set).is_ok());
        assert_eq!(calls.get(), 1);
    }

    #[test]
    fn neither_g535_path_nor_bluetooth_inherits_saved_settings() {
        let mut h = audio::Headset { usb: Some((0x046d, 0x0ac4)), ..Default::default() };
        assert!(!uses_saved_settings(&h));
        h.live = Some(Default::default());
        assert!(!uses_saved_settings(&h));
        assert!(!uses_saved_settings(&audio::Headset { bluetooth: true, ..Default::default() }));
        assert!(uses_saved_settings(&audio::Headset { usb: Some((0x1b1c, 0x0a97)), ..Default::default() }));
    }

    #[test]
    fn queued_edits_use_the_fresh_usb_selector_and_reject_a_swapped_receiver() {
        let h = audio::Headset {
            name: "USB headset".into(), usb: Some((0x1b1c, 0x0a97)), one_of_many: true,
            battery: audio::Battery::Level(75), ..Default::default()
        };
        assert!(write_headset(&h.id(), Ok(Some(h.clone())), "-s", 32, |selector, _, _| {
            assert_eq!(selector, Some("0x1b1c:0x0a97"));
            Ok(())
        }).is_ok());
        let replacement = audio::Headset { usb: Some((0x046d, 0x0ac4)), ..h.clone() };
        assert!(write_headset(&h.id(), Ok(Some(replacement)), "-s", 32, |_, _, _| panic!("wrong receiver")).is_err());
    }

    #[test]
    fn a_timed_out_identity_check_never_queues_a_headset_write() {
        let mut state = State::new(Settings { sidetone: Some(12), ..Default::default() });
        state.sidetone_seq = 1;
        state.settings.sidetone = Some(64);
        let st = Arc::new(Mutex::new(state));
        let mut resend = Vec::new();
        set_or_revert(&st, &Context::default(), HField::Sidetone, 1, 64, &mut resend, |flag, value| {
            let check = Err(std::io::Error::new(std::io::ErrorKind::TimedOut, "identity timed out").into());
            write_headset("A", check, flag, value, |_, _, _| panic!("unexpected write"))
        });
        assert!(resend.is_empty());
        assert_eq!(lock_state(&st).settings.sidetone, Some(12));
    }

    #[test]
    fn a_restart_during_a_headset_edit_replays_only_accepted_values() {
        let dir = std::env::temp_dir().join(format!("rig-hub-test-pending-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("settings.json");
        let mut saved = Settings { sidetone: Some(64), ..Default::default() };
        let st = Arc::new(Mutex::new(State::new(saved.clone())));
        {
            let mut s = lock_state(&st);
            s.settings.sidetone = Some(100);
            s.settings.idle_minutes = Some(5);
            s.settings.theme = "Nord".into();
        }
        crate::save_settings_if_changed(&st, &mut saved, &mut false, &|s| s.save_at(&path), &|| None);
        let restarted = State::new(Settings::load_from(&path));
        std::fs::remove_dir_all(dir).unwrap();
        assert_eq!(restarted.settings.theme, "Nord");
        assert_eq!(reapply_list(&restarted), vec![(HField::Sidetone, 64)]);
        assert_eq!(lock_state(&st).settings.sidetone, Some(100));
    }

    #[test]
    fn only_a_current_successful_retry_can_confirm_a_timed_out_edit() {
        let st = Arc::new(Mutex::new(State::new(Settings { sidetone: Some(12), ..Default::default() })));
        let ctx = Context::default();
        let retry = || vec![Resend { field: HField::Sidetone, value: 64, edit: Some(1), attempts: 1 }];
        lock_state(&st).sidetone_seq = 2;
        assert!(retry_round(&st, &ctx, retry(), &|_, _| panic!("stale write")).is_empty());
        assert_eq!(lock_state(&st).conf_sidetone, Some(12));
        lock_state(&st).sidetone_seq = 1;
        assert!(retry_round(&st, &ctx, retry(), &|_, _| Ok(())).is_empty());
        let s = lock_state(&st);
        assert_eq!((s.conf_sidetone, s.settings.sidetone), (Some(64), Some(64)));
    }

    #[test]
    fn a_timeout_followed_by_refused_retries_does_not_confirm_the_edit() {
        let mut state = State::new(Settings { idle_minutes: Some(30), ..Default::default() });
        state.settings.idle_minutes = Some(5);
        state.idle_seq = 1;
        let st = Arc::new(Mutex::new(state));
        let ctx = Context::default();
        let mut pending = Vec::new();
        set_or_revert(&st, &ctx, HField::Idle, 1, 5, &mut pending, |_, _| {
            Err(HeadsetFailure::Write(std::io::Error::from(std::io::ErrorKind::TimedOut).into()))
        });
        for _ in 0..RESEND_RETRIES {
            pending = retry_round(&st, &ctx, pending, &|_, _| anyhow::bail!("refused"));
        }
        let s = lock_state(&st);
        assert!(pending.is_empty());
        assert_eq!(s.settings.idle_minutes, Some(30));
        assert_eq!(reapply_list(&s), vec![(HField::Idle, 30)]);
    }

    #[test]
    fn reapply_sends_confirmed_values_not_a_pending_edit() {
        // Settings can hold a pending edit whose command hasn't run yet; the headset last
        // confirmed 64, so a reconnect must re-send 64, not the pending 100 — the queued
        // command for 100 runs right after reapply and confirms (or reverts) it itself. (If
        // reapply pushed the pending 100 and that command then failed, the rollback would
        // leave the stored value different from what the headset actually has.)
        let mut s = State::new(Settings { sidetone: Some(64), ..Default::default() });
        s.settings.sidetone = Some(100); // pending edit, not confirmed
        assert_eq!(reapply_list(&s), vec![(HField::Sidetone, 64)]);
        // never confirmed: push nothing even though a pending edit exists
        let mut s = State::default();
        s.settings.sidetone = Some(100);
        assert!(reapply_list(&s).is_empty());
    }

    #[test]
    fn a_failed_reapply_toasts_and_never_holds_the_lock_across_device_io() {
        let mut state = State::new(Settings {
            sidetone: Some(64),
            idle_minutes: Some(30),
            ..Default::default()
        });
        state.headset = Dev::Ok(audio::Headset {
            name: "HS80".into(),
            battery: audio::Battery::Level(80),
            sidetone: true,
            inactive_time: true,
            mic_muted: None,
            ..Default::default()
        });
        let st: Shared = Arc::new(Mutex::new(state));
        let ctx = Context::default();
        // run reapply on a thread with a timeout: if the todo list were computed in the for
        // head, the guard would live across the loop and the first failed re-send would
        // deadlock in toast's lock on the same mutex — this would time out instead
        let (done_tx, done_rx) = channel();
        let (st2, ctx2) = (st.clone(), ctx.clone());
        let failed = std::thread::spawn(move || {
            let failed = reapply_with(&st2, &ctx2, |_, _| Err(anyhow::anyhow!("headset gone")), (true, true));
            let _ = done_tx.send(());
            failed
        });
        assert!(done_rx.recv_timeout(Duration::from_secs(10)).is_ok(), "reapply deadlocked on the state lock");
        let failed = failed.join().unwrap();
        // startup: State.headset is still Loading, but the freshly polled headset can take both
        let loading: Shared = Arc::new(Mutex::new(State::new(Settings {
            sidetone: Some(64),
            idle_minutes: Some(30),
            ..Default::default()
        })));
        let sent = std::cell::RefCell::new(Vec::new());
        let none_failed = reapply_with(&loading, &Context::default(), |flag, _| {
            sent.borrow_mut().push(flag.to_string());
            Ok(())
        }, (true, true));
        assert!(none_failed.is_empty());
        assert_eq!(*sent.borrow(), vec!["-s".to_string(), "-i".to_string()]);
        let s = lock_state(&st);
        let t = s.toast.as_ref().expect("a failed re-send must raise an error toast");
        assert!(t.error);
        assert!(t.text.contains("couldn't re-apply"), "{}", t.text);
        // both confirmed values were attempted; the folded toast names both
        assert!(t.text.contains("sidetone") && t.text.contains("auto-off"), "{}", t.text);
        // ... and both are returned for the bounded retry on later polls
        assert_eq!(failed.len(), 2);
        assert!(failed.iter().any(|r| r.field == HField::Sidetone));
        assert!(failed.iter().any(|r| r.field == HField::Idle));
    }

    #[test]
    fn a_failed_resend_is_retried_only_a_bounded_number_of_times() {
        assert_eq!(retry_decision(1, &Ok(())), None, "a success stops the retry");
        assert_eq!(retry_decision(1, &Err(anyhow::anyhow!("x"))), Some(2));
        assert_eq!(retry_decision(RESEND_RETRIES - 1, &Err(anyhow::anyhow!("x"))), Some(RESEND_RETRIES));
        assert_eq!(retry_decision(RESEND_RETRIES, &Err(anyhow::anyhow!("x"))), None, "at the cap: give up");
    }

    #[test]
    fn failed_resends_retry_on_later_polls_until_they_recover_and_a_newer_write_cancels() {
        let st: Shared = Arc::new(Mutex::new(State::new(Settings {
            sidetone: Some(64),
            idle_minutes: Some(30),
            ..Default::default()
        })));
        let ctx = Context::default();
        // initial reapply failed both (attempts = 1); on later polls -s recovers from the
        // 3rd call on, -i only from the 5th — so the rounds interleave
        let calls = std::cell::Cell::new(0u32);
        let set = |flag: &str, _v: u32| {
            let k = calls.get() + 1;
            calls.set(k);
            // sidetone recovers on the first retry; auto-off only on the second
            if flag == "-s" || (flag == "-i" && k >= 3) { Ok(()) } else { Err(anyhow::anyhow!("not ready")) }
        };
        let pending = vec![Resend { field: HField::Sidetone, value: 64, edit: None, attempts: 1 }, Resend { field: HField::Idle, value: 30, edit: None, attempts: 1 }];
        // later poll 1: sidetone recovers, auto-off still fails and keeps its attempt count
        let still = retry_round(&st, &ctx, pending, &set);
        assert_eq!(still, vec![Resend { field: HField::Idle, value: 30, edit: None, attempts: 2 }]);
        // an intervening successful command for sidetone cancels its (already gone) retry
        // and confirms the new value
        let mut resend: Vec<Resend> = vec![Resend { field: HField::Sidetone, value: 64, edit: None, attempts: 2 }];
        set_or_revert(&st, &ctx, HField::Sidetone, 1, 100, &mut resend, |_, _| Ok(()));
        assert!(resend.is_empty(), "a newer successful write cancels the field's retry");
        assert_eq!(lock_state(&st).conf_sidetone, Some(100));
        // a timed-out newer edit must replace the old retry, or the next poll would send 64
        let mut resend: Vec<Resend> = vec![Resend { field: HField::Sidetone, value: 64, edit: None, attempts: 2 }];
        let timeout = |_: &str, _: u32| Err(HeadsetFailure::Write(std::io::Error::from(std::io::ErrorKind::TimedOut).into()));
        set_or_revert(&st, &ctx, HField::Sidetone, 2, 100, &mut resend, timeout);
        assert_eq!(resend, vec![Resend { field: HField::Sidetone, value: 100, edit: Some(2), attempts: 1 }], "a timed-out edit replaces the old retry");
        assert_eq!(lock_state(&st).conf_sidetone, Some(100));
        // later poll 2: auto-off recovers, nothing left pending
        let still = retry_round(&st, &ctx, still, &set);
        assert!(still.is_empty(), "auto-off recovers on a later poll");
        // if everything keeps failing, the cap ends the retries
        let never = |_: &str, _: u32| Err(anyhow::anyhow!("nope"));
        let mut pend = vec![Resend { field: HField::Sidetone, value: 64, edit: None, attempts: 1 }];
        for _ in 0..RESEND_RETRIES {
            pend = retry_round(&st, &ctx, std::mem::take(&mut pend), &never);
        }
        assert!(pend.is_empty(), "gives up at the cap");
    }

    #[test]
    fn command_wakeups_do_not_trigger_polls_only_the_deadline_do() {
        let (tx, rx) = std::sync::mpsc::channel::<HeadsetCmd>();
        let start = Instant::now();
        let next_poll = start + Duration::from_millis(300);
        // a queued command wakes the receive immediately, long before the deadline: it is
        // handled as a command, not as a poll
        tx.send(HeadsetCmd::Sidetone("HS80".into(), 7, 42)).unwrap();
        let t = Instant::now();
        match recv_tick(&rx, next_poll, t) {
            Tick::Command(HeadsetCmd::Sidetone(_, seq, v)) => assert_eq!((seq, v), (7, 42)),
            Tick::Command(_) => panic!("wrong command variant"),
            Tick::Poll => panic!("a queued command must not trigger a poll"),
            Tick::Disconnected => panic!("the sender is alive"),
        }
        assert!(t.elapsed() < Duration::from_millis(200), "the command must not wait for the deadline (took {:?})", t.elapsed());
        // with nothing queued, the same (unchanged) deadline still gates the poll: the
        // receive waits out the remaining slice and only then reports Poll
        let t = Instant::now();
        assert!(matches!(recv_tick(&rx, next_poll, t), Tick::Poll), "only the timeout means a poll is due");
        assert!(t.elapsed() >= Duration::from_millis(200), "the poll fired before the deadline (after {:?})", t.elapsed());
        // a deadline already in the past polls immediately (the startup first poll)
        assert!(matches!(recv_tick(&rx, start, Instant::now()), Tick::Poll));
        drop(tx);
        assert!(matches!(recv_tick(&rx, Instant::now(), Instant::now()), Tick::Disconnected));
    }

    #[test]
    fn a_restarted_headset_worker_keeps_confirmed_values_not_a_pending_edit() {
        // startup seeds the confirmed values from Settings exactly once (State::new)
        let mut s = State::new(Settings { sidetone: Some(64), idle_minutes: Some(30), ..Default::default() });
        assert_eq!((s.conf_sidetone, s.conf_idle), (Some(64), Some(30)));
        // the user queues a new sidetone edit, then the worker panics before running it;
        // `go` restarts the worker with the queue intact — the restart must read the
        // confirmed values from State, not the pending edit now sitting in Settings
        s.settings.sidetone = Some(100);
        s.sidetone_seq += 1;
        // the startup reapply of the restarted worker sends the confirmed 64, not 100
        assert_eq!(reapply_list(&s), vec![(HField::Sidetone, 64), (HField::Idle, 30)]);
        // the queued command for 100 then fails: it is the newest edit, so the stored value
        // reverts to the confirmed 64 — not to itself, which would make every later
        // reconnect retry a value the headset rejected
        let (seq, c) = (s.sidetone_seq, s.conf_sidetone);
        revert_if_latest(&mut s, HField::Sidetone, seq, 100, c);
        assert_eq!(s.settings.sidetone, Some(64), "a rejected value must not survive as confirmed");
        assert_eq!(reapply_list(&s), vec![(HField::Sidetone, 64), (HField::Idle, 30)]);
    }

    #[test]
    fn a_rejected_write_reverts_only_while_it_is_still_the_newest_edit() {
        // the user queued 64, 100, then 64 (edits 1, 2, 3) and the UI already stored the last
        let mut s = State { sidetone_seq: 3, ..Default::default() };
        s.settings.sidetone = Some(64);
        // cmd1 (64, seq 1) fails, but edit 3 superseded it: no revert, even though the value
        // in the field matches cmd1's value
        revert_if_latest(&mut s, HField::Sidetone, 1, 64, None);
        assert_eq!(s.settings.sidetone, Some(64), "a newer edit must survive an older command's failure");
        // cmd2 (100, seq 2) then succeeded, so the worker's confirmed value is now 100 ...
        // cmd3 (64, seq 3) fails and is still the newest edit: revert to the confirmed 100
        revert_if_latest(&mut s, HField::Sidetone, 3, 64, Some(100));
        assert_eq!(s.settings.sidetone, Some(100), "the headset holds 100, so that is what stays stored");
        // a command that is not the newest edit never touches the field, whatever the values
        let mut s = State { sidetone_seq: 5, ..Default::default() };
        s.settings.sidetone = Some(90);
        revert_if_latest(&mut s, HField::Sidetone, 4, 90, Some(100));
        assert_eq!(s.settings.sidetone, Some(90));
        // the newest edit failing does revert, to the confirmed value (or to never-set)
        let mut s = State { idle_seq: 2, ..Default::default() };
        s.settings.idle_minutes = Some(45);
        revert_if_latest(&mut s, HField::Idle, 2, 45, None);
        assert_eq!(s.settings.idle_minutes, None);
    }

    #[test]
    fn came_back_fires_on_a_reconnect_even_between_ok_polls() {
        let on = audio::Headset {
            name: "HS80".into(),
            battery: audio::Battery::Level(80),
            sidetone: true,
            inactive_time: true,
            ..Default::default()
        };
        let off = audio::Headset { battery: audio::Battery::Off, ..on.clone() };
        // startup with a headset counts as coming back
        assert!(came_back(false, false, &Dev::Ok(on.clone())));
        // still connected and on: no re-apply
        assert!(!came_back(true, false, &Dev::Ok(on.clone())));
        // still missing: nothing
        assert!(!came_back(false, false, &Dev::Missing("off".into())));
        assert!(!came_back(true, false, &Dev::Missing("gone".into())));
        // Missing → Ok: a power cycle caught by a poll while off
        assert!(came_back(false, false, &Dev::Ok(on.clone())));
        // Ok but listed as off → Ok with a level: also a power cycle, seen between Ok samples
        assert!(came_back(true, true, &Dev::Ok(on.clone())), "off-but-listed → on is a reconnect");
        // off and still off: nothing
        assert!(!came_back(true, true, &Dev::Ok(off.clone())));
        // the receiver is plugged in but the headset is off at startup: every write would fail,
        // so wait until it is switched on
        assert!(!came_back(false, false, &Dev::Ok(off.clone())));
        assert!(came_back(true, true, &Dev::Ok(on.clone())));
        // ... and a pending retry must not use up its few tries while the headset is off
        assert!(usable(&Dev::Ok(on)) && !usable(&Dev::Ok(off)));
    }

    #[test]
    fn a_wired_headset_still_gets_the_startup_reapply() {
        let json = r#"{"devices":[{"product":"Wired","capabilities":["CAP_SIDETONE"]}]}"#;
        let wired = Dev::Ok(audio::parse_headset(json).unwrap().unwrap());
        assert!(came_back(false, false, &wired));
        assert!(!came_back(true, false, &wired));
        assert!(usable(&wired));
    }

    #[test]
    fn a_fresh_error_is_not_wiped_by_the_next_command_s_success() {
        // an upload fails, and the brightness change queued behind it succeeds a moment later:
        // the error was painted for a few frames only
        let mut s = State::default();
        set_toast(&mut s, "Cooler: upload failed", true);
        s.toast.as_mut().unwrap().shown = true;
        set_toast(&mut s, "Brightness set", false);
        let t = s.toast.as_ref().unwrap();
        assert!(t.error && t.text.contains("upload failed") && t.text.contains("Brightness set"), "{}", t.text);
        // the added text has not been painted yet (the picker dialog can block painting): it
        // must survive a later message too, however late that one comes
        assert!(!t.shown);
        s.toast.as_mut().unwrap().at = Instant::now() - Duration::from_secs(4);
        set_toast(&mut s, "Rotation failed", true);
        assert_eq!(s.toast.as_ref().unwrap().text, "Cooler: upload failed; Brightness set; Rotation failed");
        // once there was time to read it, the next message takes its place
        s.toast.as_mut().unwrap().shown = true;
        s.toast.as_mut().unwrap().at = Instant::now() - Duration::from_secs(4);
        set_toast(&mut s, "Brightness set", false);
        let t = s.toast.as_ref().unwrap();
        assert!(!t.error && t.text == "Brightness set");
    }

    #[test]
    fn a_rejected_headset_value_reverts_to_the_last_confirmed_one() {
        // two quick slider changes, both rejected by the headset: the stored value must go
        // back to the last value the headset CONFIRMED, not to the UI's intermediate value
        let mut f = Some(100); // the UI already stored the second change
        let confirmed = Some(0); // what the headset actually has
        revert_to_confirmed(&mut f, 64, confirmed); // cmd1 (64): the field moved on, no revert
        assert_eq!(f, Some(100));
        revert_to_confirmed(&mut f, 100, confirmed); // cmd2 (100) failed: revert
        assert_eq!(f, Some(0), "the headset never got 64 or 100, so neither may stay stored");
        // starting from None (never set), two rejected writes must not leave a rejected value
        let mut f = Some(100);
        revert_to_confirmed(&mut f, 64, None);
        revert_to_confirmed(&mut f, 100, None);
        assert_eq!(f, None, "reapply must not push a value the headset rejected");
        // a single rejected change reverts too
        let mut f = Some(64);
        revert_to_confirmed(&mut f, 64, Some(0));
        assert_eq!(f, Some(0));
    }

    #[test]
    #[cfg(target_os = "linux")]
    fn hidpp_backoff_doubles_up_to_30_s() {
        let secs: Vec<u64> = (1..=7).map(|n| hidpp_backoff(n).as_secs()).collect();
        assert_eq!(secs, [2, 4, 8, 16, 30, 30, 30]);
        assert_eq!(hidpp_backoff(u32::MAX).as_secs(), 30);
    }

    #[test]
    fn lcd_info_backoff_waits_30s_then_60s() {
        assert_eq!(lcd_info_backoff(1).as_secs(), 30);
        assert_eq!(lcd_info_backoff(2).as_secs(), 60);
        assert_eq!(lcd_info_backoff(9).as_secs(), 60);
    }

    #[test]
    fn old_settings_files_with_plain_sidetone_values_load_as_set() {
        let dir = std::env::temp_dir().join(format!("rig-hub-test-hs-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let p = dir.join("settings.json");
        // alpha.6 and older stored plain numbers: those count as "the user set this"
        std::fs::write(&p, r#"{"sidetone": 64, "idle_minutes": 30}"#).unwrap();
        let s = Settings::load_from(&p);
        assert_eq!(s.sidetone, Some(64));
        assert_eq!(s.idle_minutes, Some(30));
        assert!(!dir.join("settings.json.bad").exists(), "nothing was dropped");
        // null / missing: never set, and nothing is dropped either
        std::fs::write(&p, r#"{"sidetone": null, "idle_minutes": 0}"#).unwrap();
        let s = Settings::load_from(&p);
        assert_eq!(s.sidetone, None);
        assert_eq!(s.idle_minutes, Some(0));
        assert!(!dir.join("settings.json.bad").exists());
        // a wrong-typed value falls back to "never set" and is kept as .bad
        std::fs::write(&p, r#"{"sidetone": -1}"#).unwrap();
        let s = Settings::load_from(&p);
        assert_eq!(s.sidetone, None);
        assert!(dir.join("settings.json.bad").exists());
        // out of the UI range (hand edit): "never set", not clamped to the loudest value,
        // because these seed the confirmed values reapply re-sends on a reconnect
        std::fs::write(&p, r#"{"sidetone": 500, "idle_minutes": 91}"#).unwrap();
        let s = Settings::load_from(&p);
        assert_eq!((s.sidetone, s.idle_minutes), (None, None));
        std::fs::write(&p, r#"{"sidetone": 128, "idle_minutes": 90}"#).unwrap();
        let s = Settings::load_from(&p);
        assert_eq!((s.sidetone, s.idle_minutes), (Some(128), Some(90)));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn settings_roundtrip() {
        let s = Settings { theme: "Nord".into(), lcd_angle: -90.0, ..Default::default() };
        let json = serde_json::to_string(&s).unwrap();
        assert!(serde_json::from_str::<Settings>(&json).unwrap() == s);
        // missing fields fall back to their defaults, one by one
        let partial: Settings = serde_json::from_str(r#"{"theme":"Dracula"}"#).unwrap();
        assert!(partial.theme == "Dracula");
        assert!(partial.close_to_tray);
        assert!(partial.idle_minutes.is_none(), "never set: no re-apply on reconnect");
        // unknown fields are ignored (a future version may add some)
        let extra: Settings = serde_json::from_str(r#"{"theme":"Nord","nonsense":1}"#).unwrap();
        assert!(extra.theme == "Nord");
        // garbage resets everything instead of failing the app
        assert!(Settings::default() == serde_json::from_str::<Settings>("banana").unwrap_or_default());
    }

    #[test]
    fn write_atomic_replaces_and_leaves_no_tmp() {
        let dir = std::env::temp_dir().join(format!("rig-hub-test-write-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let p = dir.join("f.json");
        assert!(crate::write_atomic(&p, "one", false));
        assert_eq!(std::fs::read_to_string(&p).unwrap(), "one");
        assert!(crate::write_atomic(&p, "two", true)); // the durable settings path
        assert_eq!(std::fs::read_to_string(&p).unwrap(), "two");
        assert!(!dir.join("f.tmp").exists());
        // no directory to write into: false, not a panic
        assert!(!crate::write_atomic(&dir.join("no/such/dir/f"), "x", false));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn write_atomic_temp_name_is_per_process() {
        // the single-instance guard isn't guaranteed (AGENTS.md): two instances writing the
        // same file must not race on one shared temp name and publish interleaved bytes
        let p = std::env::temp_dir().join("rig-hub-test-name.json");
        let tmp = crate::tmp_path(&p);
        assert!(
            tmp.to_string_lossy().ends_with(&format!(".tmp.{}", std::process::id())),
            "the temp name must carry our pid so a second instance can't collide with it"
        );
    }

    #[test]
    fn write_atomic_leaves_no_tmp_behind_when_rename_fails() {
        let dir = std::env::temp_dir().join(format!("rig-hub-test-rename-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        // the target is a directory, so the final rename can never succeed
        let target = dir.join("target");
        std::fs::create_dir_all(&target).unwrap();
        assert!(!crate::write_atomic(&target, "x", false), "renaming onto a directory fails");
        let leftovers: Vec<String> = std::fs::read_dir(&dir).unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .filter(|n| n != "target")
            .collect();
        assert!(leftovers.is_empty(), "failed write left temp litter: {leftovers:?}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[test]
    fn write_atomic_files_are_owner_only() {
        use std::os::unix::fs::PermissionsExt;
        let dir = std::env::temp_dir().join(format!("rig-hub-test-mode-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let p = dir.join("f.json");
        assert!(crate::write_atomic(&p, "one", false));
        let mode = std::fs::metadata(&p).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600, "settings and status files must be private to the user");
        // also when overwriting an existing file
        assert!(crate::write_atomic(&p, "two", true));
        let mode = std::fs::metadata(&p).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn brightness_sticks_only_when_the_device_takes_it() {
        let mut st = State { cooler: Dev::Ok(Cooler { name: "Kraken Elite", brightness: Some(30) }), ..Default::default() };
        // refused: the slider keeps the value the cooler still runs at
        brightness_done(&mut st, &Err(anyhow::anyhow!("unplugged")), 80);
        assert!(st.cooler.ok().unwrap().brightness == Some(30), "a refused brightness must not move the slider");
        // accepted: now it moves
        brightness_done(&mut st, &Ok(()), 80);
        assert!(st.cooler.ok().unwrap().brightness == Some(80));
    }

    #[test]
    fn rotation_sticks_only_when_the_device_takes_it() {
        let mut st = State { settings: Settings { lcd_angle: 0.0, ..Default::default() }, ..Default::default() };
        // refused rotation: settings keep the angle the LCD is still showing
        angle_done(&mut st, &Err(anyhow::anyhow!("unplugged")), 90.0);
        assert!(st.settings.lcd_angle == 0.0, "a refused rotation must not move the stored angle");
        // accepted rotation: now it moves
        angle_done(&mut st, &Ok(()), 90.0);
        assert!(st.settings.lcd_angle == 90.0);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_switch_forgets_the_stage_read_before_it() {
        let none = crate::mouse::Edits::default();
        let activate = MouseCmd::Activate("m".into(), zbus::OwnedObjectPath::try_from("/r").unwrap(), "Resolution");
        let mut st = State { dpi_stage: Some(3), ..Default::default() };
        mouse_done(&mut st, None, &activate, None);
        assert_eq!(st.dpi_stage, Some(3), "it was refused");
        mouse_done(&mut st, Some(&none), &activate, None);
        assert_eq!(st.dpi_stage, None);
    }

    /// Writes to the mouse that is plugged in: its last button and a DPI stage, then both back.
    /// Quit Rig Hub first: its HID++ reads can make the flash write fail.
    #[cfg(target_os = "linux")]
    #[test]
    #[ignore = "writes to a real mouse"]
    fn on_a_real_mouse() {
        use crate::mouse::{Action, Edits, Ratbag};
        let rb = Ratbag::connect().unwrap();
        let m = rb.load().unwrap();
        let p = m.active().unwrap();
        let (b, r) = (p.buttons.last().unwrap(), &p.resolutions[0]);
        assert!(b.action != Action::Macro && b.action != Action::None);
        let dpi = *r.allowed.iter().find(|d| **d != r.dpi).unwrap();
        let edits = Edits { buttons: [((p.index, b.index), Action::None)].into(), dpi: [((p.index, r.index), dpi)].into() };
        // on a stage ratbagd doesn't know about, as after the mouse's own DPI buttons
        let live = crate::mouse::HidppDpi::open(&hidapi::HidApi::new().unwrap(), &m.model).unwrap();
        let was = live.stage().unwrap();
        let other = p.resolutions.iter().find(|r| !r.active).unwrap().index as u8;
        live.set_stage(other).unwrap();
        let st = Arc::new(Mutex::new(State { mouse: Dev::Ok(m.clone()), dpi_stage: Some(other), ..Default::default() }));
        // no unwrap between the two saves: whatever happens, the old settings go back
        let undo = Edits { buttons: [((p.index, b.index), b.action.clone())].into(), dpi: [((p.index, r.index), r.dpi)].into() };
        let differs = |e: &Edits| rb.load().map(|m| { let mut e = e.clone(); e.prune(&m); e });
        println!("before, in case this dies half way: {undo:?}");
        let first = save_mouse(&st, &rb, &m.path, &edits, &MouseCmd::Save(m.model.clone(), edits.clone(), false));
        let saved = differs(&edits);
        if let (Dev::Ok(m), Ok(_)) = (&mut lock_state(&st).mouse, &first) {
            edits.apply(m);
        }
        let back = save_mouse(&st, &rb, &m.path, &undo, &MouseCmd::Undo);
        let restored = differs(&undo);
        std::thread::sleep(Duration::from_secs(3));
        let stage = live.stage();
        let _ = live.set_stage(was);
        println!("{first:?}\n{saved:?}\n{back:?}\n{restored:?}\nstage {other}, after saving {stage:?}");
        assert!(restored.unwrap().is_empty(), "the mouse has its old settings again");
        assert!(saved.unwrap().is_empty(), "the mouse had the edits");
        assert_eq!((first.unwrap(), back.unwrap()), (undo, edits));
        assert_eq!(stage.unwrap(), other, "saving leaves the DPI stage alone");
    }

    /// The whole worker on the real mouse: a "risky" save nobody confirms is gone after 15 s.
    #[cfg(target_os = "linux")]
    #[test]
    #[ignore = "writes to a real mouse"]
    fn on_a_real_mouse_an_unconfirmed_change_goes_back() {
        use crate::mouse::{Action, Edits, Ratbag};
        let m = Ratbag::connect().unwrap().load().unwrap();
        let p = m.active().unwrap();
        let b = p.buttons.last().unwrap();
        assert!(b.action != Action::Macro && b.action != Action::None);
        let edits = Edits { buttons: [((p.index, b.index), Action::None)].into(), ..Default::default() };
        let st: Shared = Default::default();
        let (tx, rx) = std::sync::mpsc::channel();
        let worker = st.clone();
        std::thread::spawn(move || mouse(worker, Context::default(), &rx));
        let now = || lock_state(&st).mouse.ok().and_then(|m| m.button(p.index, b.index).map(|b| b.action.clone()));
        let wait = |secs, what: &Action| {
            let end = Instant::now() + Duration::from_secs(secs);
            while now().as_ref() != Some(what) && Instant::now() < end {
                std::thread::sleep(Duration::from_millis(100));
            }
            now().as_ref() == Some(what)
        };
        assert!(wait(10, &b.action));
        assert_eq!(lock_state(&st).hid_profile.unwrap_or(p.index), p.index);
        tx.send(MouseCmd::Save(m.model.clone(), edits, true)).unwrap();
        assert!(wait(10, &Action::None), "saved");
        std::thread::sleep(Duration::from_secs(8));
        assert_eq!(now(), Some(Action::None), "still there while the countdown runs");
        assert!(wait(20, &b.action), "back again");
        std::thread::sleep(Duration::from_secs(4)); // the recheck reads it from ratbagd
        assert_eq!(now(), Some(b.action.clone()));
        assert!(lock_state(&st).mouse_trial.is_none());
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_mouse_that_counts_from_one_shows_the_profile_it_really_uses() {
        use crate::mouse::{Mouse, Profile};
        let prof = |index, active| Profile { path: format!("/p{index}").try_into().unwrap(), index, active, resolutions: vec![], buttons: vec![] };
        // two profiles on; libratbag 0.18 says the second one is in use when the mouse runs the first
        let m = Mouse { path: "/d".try_into().unwrap(), name: "G502".into(), model: "usb:046d:c08b:0".into(), profiles: vec![prof(0, false), prof(1, true)] };
        let mut calib = HidCalib::default();
        assert!(matches!(calib.apply(Some(&m), HidEvent::Reading((1, 3))), CalibAction::SetHidProfile(Some(0))));
        assert!(matches!(calib.apply(Some(&m), HidEvent::Reading((2, 3))), CalibAction::SetHidProfile(Some(1))));
        // another model: no guess from one reading
        let other = Mouse { model: "usb:046d:c07f:0".into(), ..m };
        assert!(matches!(HidCalib::default().apply(Some(&other), HidEvent::Reading((1, 3))), CalibAction::None));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_risky_save_is_taken_back_unless_someone_keeps_it() {
        use crate::mouse::{Action, Button, Edits, Mouse, Profile};
        let button = |index, n| Button { path: format!("/p0/b{index}").try_into().unwrap(), index, action: Action::Button(n), types: vec![] };
        let profile = Profile { path: "/p0".try_into().unwrap(), index: 0, active: true, resolutions: vec![], buttons: vec![button(0, 1), button(1, 2)] };
        let mouse = Mouse { path: "/d0".try_into().unwrap(), name: "G502".into(), model: "g502".into(), profiles: vec![profile] };
        let edits = |a, b| Edits { buttons: [((0, 0), Action::Button(a)), ((0, 1), Action::Button(b))].into(), ..Default::default() };
        let st = Arc::new(Mutex::new(State { mouse: Dev::Ok(mouse.clone()), ..Default::default() }));
        let action = |st: &Shared, b| lock_state(st).mouse.ok().unwrap().button(0, b).unwrap().action.clone();
        let save = |risky| MouseCmd::Save("g502".into(), edits(2, 1), risky);

        // risky, but the page didn't know and nobody was asked
        assert!(unasked_risk(&mouse, &edits(2, 1), &save(false)).is_err());
        assert!(unasked_risk(&mouse, &edits(2, 1), &save(true)).is_ok());
        assert!(unasked_risk(&mouse, &edits(2, 1), &MouseCmd::Undo).is_ok());
        assert!(unasked_risk(&mouse, &edits(1, 2), &save(false)).is_ok());
        // refused: nothing changes and nothing has to be taken back
        mouse_done(&mut lock_state(&st), None, &save(true), Some(&edits(2, 1)));
        assert_eq!(action(&st, 0), Action::Button(1));
        assert!(lock_state(&st).mouse_trial.is_none());
        // harmless: no countdown
        mouse_done(&mut lock_state(&st), Some(&edits(1, 2)), &save(false), Some(&edits(2, 1)));
        assert_eq!(action(&st, 0), Action::Button(2));
        assert!(lock_state(&st).mouse_trial.is_none());
        // risky
        mouse_done(&mut lock_state(&st), Some(&edits(1, 2)), &save(true), Some(&edits(2, 1)));
        // once more before it was kept: still back to the start, not to the risky state
        mouse_done(&mut lock_state(&st), Some(&edits(2, 1)), &save(true), Some(&edits(2, 1)));
        let until = lock_state(&st).mouse_trial.as_ref().unwrap().until;
        assert!(lock_state(&st).mouse_trial.as_ref().unwrap().undo == edits(1, 2));
        assert!(lock_state(&st).mouse_trial.as_ref().unwrap().kept == edits(2, 1));
        assert!(trial_over(&st, until - Duration::from_secs(1)).is_none());
        assert!(matches!(trial_over(&st, until), Some(MouseCmd::Undo)));
        // unplugged: wait for it
        lock_state(&st).mouse = Dev::Missing("gone".into());
        assert!(trial_over(&st, until + Duration::from_secs(600)).is_none());
        lock_state(&st).mouse = Dev::Ok(mouse);
        // a failed try comes again later, however often it fails
        mouse_done(&mut lock_state(&st), None, &MouseCmd::Undo, Some(&edits(1, 2)));
        assert!(trial_over(&st, Instant::now()).is_none());
        assert!(trial_over(&st, Instant::now() + Duration::from_secs(4)).is_some());
        for _ in 0..30 {
            mouse_done(&mut lock_state(&st), None, &MouseCmd::Undo, Some(&edits(1, 2)));
        }
        assert!(trial_over(&st, Instant::now() + Duration::from_secs(50)).is_none());
        assert!(trial_over(&st, Instant::now() + Duration::from_secs(61)).is_some());
        // "keep it" ends it, even if the mouse refuses that too
        let trial = lock_state(&st).mouse_trial.clone();
        mouse_done(&mut lock_state(&st), None, &MouseCmd::Keep, Some(&edits(2, 1)));
        assert!(lock_state(&st).mouse_trial.is_none());
        lock_state(&st).mouse_trial = trial;
        mouse_done(&mut lock_state(&st), Some(&edits(2, 1)), &MouseCmd::Undo, Some(&edits(1, 2)));
        assert_eq!(action(&st, 0), Action::Button(1));
        assert!(lock_state(&st).mouse_trial.is_none());
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn queued_commands_from_an_unplugged_mouse_are_rejected() {
        use crate::mouse::{Mouse, Profile, Resolution};
        let dev0: zbus::OwnedObjectPath = "/org/ratbag/device0".try_into().unwrap();
        let prof0: zbus::OwnedObjectPath = "/org/ratbag/device0/p0".try_into().unwrap();
        let res0: zbus::OwnedObjectPath = "/org/ratbag/device0/p0/r0".try_into().unwrap();
        let old_prof: zbus::OwnedObjectPath = "/org/ratbag/device9/p0".try_into().unwrap();
        let old_res = Resolution {
            path: "/org/ratbag/device9/p0/r0".try_into().unwrap(),
            index: 0, dpi: 800, pair: false, allowed: vec![800, 1600], active: true, default: true,
        };
        let cur_res = Resolution { path: res0, ..old_res.clone() };
        let profile = Profile { path: prof0.clone(), index: 0, active: true, resolutions: vec![cur_res], buttons: vec![] };
        let mouse = Mouse { path: dev0, name: "G502".into(), model: "g502".into(), profiles: vec![profile] };
        let st = Arc::new(Mutex::new(State { mouse: Dev::Ok(mouse), ..Default::default() }));
        assert!(mouse_cmd_device(&st, "g502", Some(&old_res.path)).is_err());
        assert!(mouse_cmd_device(&st, "g502", Some(&old_prof)).is_err());
        assert!(mouse_cmd_device(&st, "g502", Some(&prof0)).is_ok());
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_queued_command_is_refused_when_another_mouse_reused_the_same_paths() {
        use crate::mouse::{Mouse, Profile, Resolution};
        let path: zbus::OwnedObjectPath = "/org/freedesktop/ratbag1/device/hidraw0".try_into().unwrap();
        let prof: zbus::OwnedObjectPath = "/org/freedesktop/ratbag1/device/hidraw0/p0".try_into().unwrap();
        let res = Resolution {
            path: "/org/freedesktop/ratbag1/device/hidraw0/p0/r0".try_into().unwrap(),
            index: 0, dpi: 800, pair: false, allowed: vec![800, 1600], active: true, default: true,
        };
        let profile = Profile { path: prof, index: 0, active: true, resolutions: vec![res.clone()], buttons: vec![] };
        let mouse_b = Mouse { path, name: "Other".into(), model: "usb:1234:0001:0".into(), profiles: vec![profile] };
        let st = Arc::new(Mutex::new(State { mouse: Dev::Ok(mouse_b), ..Default::default() }));
        assert!(mouse_cmd_device(&st, "usb:046d:c08b:0", Some(&res.path)).is_err());
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn extracting_the_mouse_command_device_never_holds_the_state_lock() {
        use crate::mouse::Mouse;
        // with a mouse: the command's commit path; without: None and the caller drops the
        // command with a toast — which re-locks State, so the guard must already be gone
        let dev0: zbus::OwnedObjectPath = "/org/ratbag/device0".try_into().unwrap();
        let prof0: zbus::OwnedObjectPath = "/org/ratbag/device0/p0".try_into().unwrap();
        let m = Mouse {
            path: dev0.clone(),
            name: "G502".into(),
            model: "g502".into(),
            profiles: vec![crate::mouse::Profile {
                path: prof0.clone(), index: 0, active: true, resolutions: vec![], buttons: vec![],
            }],
        };
        let st: Shared = Arc::new(Mutex::new(State::default()));
        st.lock().unwrap().mouse = Dev::Ok(m);
        assert_eq!(mouse_cmd_device(&st, "g502", Some(&prof0)).unwrap(), dev0);
        assert!(st.try_lock().is_ok(), "the State guard must be released after extracting the device path");
        st.lock().unwrap().mouse = Dev::Missing("gone".into());
        assert!(mouse_cmd_device(&st, "g502", Some(&prof0)).is_err());
        assert!(st.try_lock().is_ok(), "the guard must be released — toast re-locks State and would deadlock");
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn replacing_a_mouse_reopens_hidpp_and_clears_the_live_stage() {
        let st: Shared = Arc::new(Mutex::new(State::default()));
        let ctx = Context::default();
        let mut calib = HidCalib::default();
        let path = "/org/ratbag/device0".try_into().unwrap();
        on_reload_ok(&st, &ctx, &mut calib, &path, "first");
        on_reading(&st, &ctx, &mut calib, (2, 4));
        assert!(!on_reload_ok(&st, &ctx, &mut calib, &path, "first"));
        assert_eq!(lock_state(&st).dpi_stage, Some(4));
        assert!(on_reload_ok(&st, &ctx, &mut calib, &path, "second"));
        assert_eq!(lock_state(&st).dpi_stage, None);
        assert_eq!(calib.sample, None);
        let other = "/org/ratbag/device1".try_into().unwrap();
        assert!(on_reload_ok(&st, &ctx, &mut calib, &other, "second"));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn hidpp_calibration_and_state_survive_read_and_reload_failures() {
        use crate::mouse::{Mouse, Profile};
        // profiles 0..=2, ratbagd's IsActive stale at 0; HID++ numbers profiles 1-based
        let dev0: zbus::OwnedObjectPath = "/org/ratbag/device0".try_into().unwrap();
        let dev1: zbus::OwnedObjectPath = "/org/ratbag/device1".try_into().unwrap();
        let m = Mouse {
            path: dev0.clone(),
            name: "G502 HERO".into(),
            model: "g502-hero".into(),
            profiles: (0..=2)
                .map(|i| Profile {
                    path: format!("/org/ratbag/profile{i}").try_into().unwrap(),
                    index: i,
                    active: i == 0,
                    resolutions: vec![],
                    buttons: vec![],
                })
                .collect(),
        };
        // drive the worker's actual branch functions against a real shared State
        let st: Shared = Arc::new(Mutex::new(State::default()));
        let ctx = Context::default();
        let mut calib = HidCalib::default();
        let pair = |c: &HidCalib| (c.sample, c.resolved);
        let hid = |st: &Shared| lock_state(st).hid_profile;
        // reload Ok with device0: no sample yet, nothing invalidated
        on_reload_ok(&st, &ctx, &mut calib, &dev0, "g502-hero");
        update(&st, &ctx, |s| s.mouse = Dev::Ok(m.clone()));
        assert_eq!(hid(&st), None);
        // first reading is the baseline; switch 1 -> 2 anchors at stale IsActive 0 -> index 1
        assert_eq!(on_reading(&st, &ctx, &mut calib, (1, 0)), (false, false));
        assert_eq!(on_reading(&st, &ctx, &mut calib, (2, 0)), (true, false));
        assert_eq!(pair(&calib), (Some((2, 0)), Some(1)));
        assert_eq!(hid(&st), Some(1), "the resolved index must reach State.hid_profile");
        // the read-failure branch: pair AND State.hid_profile survive
        on_read_failed(&st, &ctx, &mut calib);
        assert_eq!(pair(&calib), (Some((2, 0)), Some(1)), "the read-failure branch must keep the pair");
        assert_eq!(hid(&st), Some(1), "the read-failure branch must keep State.hid_profile");
        // the reload-failure branch (marks the mouse missing): both survive too
        on_reload_failed(&st, &ctx, &mut calib, "ratbagd gone".into());
        assert!(matches!(lock_state(&st).mouse, Dev::Missing(_)));
        assert_eq!(pair(&calib), (Some((2, 0)), Some(1)), "the reload-failure branch must keep the pair");
        assert_eq!(hid(&st), Some(1), "missing() must not clear State.hid_profile");
        // the same device reloads: pair and State survive; the recovered reading is no change
        on_reload_ok(&st, &ctx, &mut calib, &dev0, "g502-hero");
        update(&st, &ctx, |s| s.mouse = Dev::Ok(m.clone()));
        assert_eq!(hid(&st), Some(1));
        assert_eq!(on_reading(&st, &ctx, &mut calib, (2, 0)), (false, false));
        // the next switch 2 -> 3 anchors at the RESOLVED 1 -> index 2 (hardware truth), mirrored
        // into State; had the failures cleared the pair, it would resolve to index 1
        assert_eq!(on_reading(&st, &ctx, &mut calib, (3, 0)), (true, false));
        assert_eq!(pair(&calib), (Some((3, 0)), Some(2)));
        assert_eq!(hid(&st), Some(2));
        // a different device reloads: the WHOLE calibration is invalidated, State cleared —
        // even with no sample yet, so a replacement mouse can't inherit the old base
        on_reload_ok(&st, &ctx, &mut calib, &dev1, "g502-hero");
        assert_eq!(pair(&calib), (None, None));
        assert_eq!(hid(&st), None);
        assert_eq!(calib.base, None);
        // the new device's first reading is a fresh baseline anchored at IsActive again
        assert_eq!(on_reading(&st, &ctx, &mut calib, (1, 0)), (false, false));
        assert_eq!(on_reading(&st, &ctx, &mut calib, (2, 0)), (true, false));
        assert_eq!(hid(&st), Some(1));
        assert_eq!(calib.base, Some(1), "1-based HID++ learned: hid 2 resolved to index 1");
        // a successful UI profile activation re-baselines pair and State but KEEPS the base
        on_rebaselined(&st, &ctx, &mut calib, None);
        assert_eq!(pair(&calib), (None, None));
        assert_eq!(hid(&st), None);
        assert_eq!(calib.base, Some(1), "the numbering base survives the activation");
        // ... but a device change right after the activation clears it too (no sample yet)
        on_reload_ok(&st, &ctx, &mut calib, &dev0, "g502-hero");
        assert_eq!(calib.base, None, "a different device must not inherit the old base");
        assert_eq!(hid(&st), None);
        // reload the same device, learn the base again, then activate
        on_reload_ok(&st, &ctx, &mut calib, &dev1, "g502-hero");
        update(&st, &ctx, |s| s.mouse = Dev::Ok(m.clone()));
        assert_eq!(on_reading(&st, &ctx, &mut calib, (1, 0)), (false, false));
        assert_eq!(on_reading(&st, &ctx, &mut calib, (2, 0)), (true, false));
        assert_eq!(calib.base, Some(1));
        on_rebaselined(&st, &ctx, &mut calib, None);
        // the mouse switches profile inside the activation window: the next reading pairs
        // with a known index via the base (HID 3 with base 1 -> index 2), never IsActive
        assert_eq!(on_reading(&st, &ctx, &mut calib, (3, 0)), (true, false));
        assert_eq!(hid(&st), Some(2), "the post-activation baseline pairs by numbering base");
        // switching back (HID 3 -> 2, delta -1) anchors at the resolved 2 -> index 1;
        // anchoring at stale IsActive 0 would wrongly give index 0
        assert_eq!(on_reading(&st, &ctx, &mut calib, (2, 0)), (true, false));
        assert_eq!(hid(&st), Some(1));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_first_activation_pairs_the_baseline_with_the_activated_index_not_a_raw_match() {
        use crate::mouse::{Mouse, Profile};
        // 1-based HID++ device, profiles 0..=2: activating index 1 shows raw 2, which a
        // bare 0-based raw match would misread as index 2
        let dev0: zbus::OwnedObjectPath = "/org/ratbag/device0".try_into().unwrap();
        let dev1: zbus::OwnedObjectPath = "/org/ratbag/device1".try_into().unwrap();
        let m = Mouse {
            path: dev0.clone(),
            name: "G502 HERO".into(),
            model: "g502-hero".into(),
            profiles: (0..=2)
                .map(|i| Profile {
                    path: format!("/org/ratbag/profile{i}").try_into().unwrap(),
                    index: i,
                    active: i == 0,
                    resolutions: vec![],
                    buttons: vec![],
                })
                .collect(),
        };
        let st: Shared = Arc::new(Mutex::new(State::default()));
        let ctx = Context::default();
        let mut calib = HidCalib::default();
        let hid = |st: &Shared| lock_state(st).hid_profile;
        on_reload_ok(&st, &ctx, &mut calib, &dev0, "g502-hero");
        update(&st, &ctx, |s| s.mouse = Dev::Ok(m.clone()));
        // baseline reading, then a UI activation of index 1 (raw 2 on this device)
        assert_eq!(on_reading(&st, &ctx, &mut calib, (2, 0)), (false, false));
        on_rebaselined(&st, &ctx, &mut calib, Some(1));
        assert_eq!(calib.base, None, "no base before any pairing");
        // the first post-activation reading pairs with the ACTIVATED index, and the base is
        // stored from that pairing (2 - 1 = 1, i.e. 1-based) — not from a raw match
        assert_eq!(on_reading(&st, &ctx, &mut calib, (2, 0)), (true, false));
        assert_eq!(hid(&st), Some(1), "pairs with the activated index, not the raw number");
        assert_eq!(calib.base, Some(1));
        // later deltas anchor correctly: HID 2 -> 3 moves index 1 -> 2
        assert_eq!(on_reading(&st, &ctx, &mut calib, (3, 0)), (true, false));
        assert_eq!(hid(&st), Some(2));
        // with neither a base nor an activated index, the baseline stays unresolved and no
        // base is stored (a device change discards the learned base first)
        on_reload_ok(&st, &ctx, &mut calib, &dev1, "g502-hero");
        assert_eq!(calib.base, None, "the device change discarded the base");
        on_reload_ok(&st, &ctx, &mut calib, &dev0, "g502-hero");
        update(&st, &ctx, |s| s.mouse = Dev::Ok(m.clone()));
        on_rebaselined(&st, &ctx, &mut calib, None);
        assert_eq!(calib.base, None);
        assert_eq!(on_reading(&st, &ctx, &mut calib, (2, 0)), (true, false));
        assert_eq!(hid(&st), None, "unresolved without base or activated index");
        assert_eq!(calib.base, None, "an unresolved pairing must not store a base");
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn only_a_successful_profile_activation_rebaselines_the_hidpp_sample() {
        let path: zbus::OwnedObjectPath = "/p0".try_into().unwrap();
        // successful UI profile activation: re-baseline (IsActive is the truth again)
        assert!(rebaseline_after_command(&MouseCmd::Activate("g502".into(), path.clone(), "Profile"), true));
        // failed activation: keep the sample and the hid_profile override
        assert!(!rebaseline_after_command(&MouseCmd::Activate("g502".into(), path.clone(), "Profile"), false));
        // a resolution activation doesn't change profiles: keep the sample
        assert!(!rebaseline_after_command(&MouseCmd::Activate("g502".into(), path, "Resolution"), true));
        // other commands keep the sample too, so a hardware switch during them is detected
        assert!(!rebaseline_after_command(&MouseCmd::Save("g502".into(), Default::default(), false), true));
    }

    #[test]
    fn mute_queued_behind_gain_stays_pending_until_amixer_accepts_it() {
        let live = std::cell::Cell::new(true);
        let poll = || Some(Mic {
            card: "Yeti".into(), monitor: None, speaker: None,
            gain: Some(audio::Level { value: 60, max: 100, on: live.get() }),
        });
        let st = Arc::new(Mutex::new(State {
            mic: Dev::Ok(poll().unwrap()), mic_mute_pending: Some(false), mic_mute_seq: 1,
            ..Default::default()
        }));
        let (tx, rx) = channel();
        for (seq, value) in [(0, "60"), (1, "nocap")] {
            tx.send(MicCmd { card: "Yeti".into(), control: "Mic", direction: "capture", value: value.into(), seq }).unwrap();
        }
        drop(tx);
        mic_with(st.clone(), Context::default(), &rx, poll, |_, cmd| {
            let s = lock_state(&st);
            let on = s.mic.ok().unwrap().gain.as_ref().unwrap().on;
            assert!(on);
            assert_eq!(crate::mic_status(on, s.mic_mute_pending), "Muting…");
            if cmd.value == "nocap" {
                live.set(false);
            }
            Ok(())
        });
        let s = lock_state(&st);
        let on = s.mic.ok().unwrap().gain.as_ref().unwrap().on;
        assert_eq!(crate::mic_status(on, s.mic_mute_pending), "Muted");
    }

    #[test]
    fn queued_mute_does_not_follow_a_replacement_card() {
        let mic = |card: &str| Mic {
            card: card.into(), monitor: None, speaker: None,
            gain: Some(audio::Level { value: 60, max: 100, on: true }),
        };
        let st: Shared = Arc::new(Mutex::new(State {
            mic: Dev::Ok(mic("Yeti")), mic_mute_pending: Some(false), mic_mute_seq: 1,
            ..Default::default()
        }));
        let (tx, rx) = channel();
        let mute = MicCmd { card: "Yeti".into(), control: "Mic", direction: "capture", value: "nocap".into(), seq: 1 };
        tx.send(mute).unwrap();
        drop(tx);
        let writes = std::cell::RefCell::new(Vec::new());
        mic_with(st.clone(), Context::default(), &rx, || Some(mic("Yeti_1")), |card, _| {
            writes.borrow_mut().push(card.to_string());
            Ok(())
        });
        assert!(writes.borrow().is_empty(), "sent mute to {:?}", writes.borrow());
        let s = lock_state(&st);
        assert!(s.mic.ok().unwrap().gain.as_ref().unwrap().on);
        assert_eq!(s.mic_mute_pending, None);
        assert!(s.toast.as_ref().unwrap().error);
    }

    #[test]
    fn mic_mute_sticks_only_when_amixer_takes_it() {
        let mut st = State {
            mic: Dev::Ok(Mic {
                card: "2".into(),
                monitor: Some(audio::Level { value: 0, max: 100, on: true }),
                gain: Some(audio::Level { value: 60, max: 100, on: true }),
                speaker: Some(audio::Level { value: 10, max: 100, on: true }),
            }),
            ..Default::default()
        };
        // refused mute: the switch stays where the mic has it
        let mute = MicCmd { card: "2".into(), control: "Mic", direction: "capture", value: "nocap".into(), seq: 0 };
        mic_done(&mut st, &Err(anyhow::anyhow!("no such control")), &mute);
        assert!(st.mic.ok().unwrap().gain.as_ref().unwrap().on, "a refused mute must not flip the switch");
        // accepted mute: now it flips
        mic_done(&mut st, &Ok(()), &mute);
        assert!(!st.mic.ok().unwrap().gain.as_ref().unwrap().on);
        // and back the other way
        let unmute = MicCmd { card: "2".into(), control: "Mic", direction: "capture", value: "cap".into(), seq: 0 };
        mic_done(&mut st, &Ok(()), &unmute);
        assert!(st.mic.ok().unwrap().gain.as_ref().unwrap().on);
        st.mic_mute_pending = Some(false);
        mic_done(&mut st, &Err(anyhow::anyhow!("no such control")), &mute);
        assert!(st.mic.ok().unwrap().gain.as_ref().unwrap().on, "a refused mute must stay live");
        assert_eq!(st.mic_mute_pending, None);
    }

    #[test]
    fn two_failed_mute_clicks_go_back_to_what_amixer_confirmed() {
        let mut st = State {
            mic: Dev::Ok(Mic {
                card: "2".into(),
                monitor: Some(audio::Level { value: 0, max: 100, on: true }),
                gain: Some(audio::Level { value: 60, max: 100, on: true }),
                speaker: Some(audio::Level { value: 10, max: 100, on: true }),
            }),
            ..Default::default()
        };
        // live, then mute, then unmute, both writes fail: `!want` of the last click
        // would show Muted while the mic is still live
        st.mic_mute_seq = 2;
        st.mic_mute_pending = Some(true);
        let mute = MicCmd { card: "2".into(), control: "Mic", direction: "capture", value: "nocap".into(), seq: 1 };
        let unmute = MicCmd { card: "2".into(), control: "Mic", direction: "capture", value: "cap".into(), seq: 2 };
        mic_done(&mut st, &Err(anyhow::anyhow!("no such control")), &mute);
        assert_eq!(st.mic_mute_pending, Some(true), "the newer click must stay pending");
        mic_done(&mut st, &Err(anyhow::anyhow!("no such control")), &unmute);
        assert!(st.mic.ok().unwrap().gain.as_ref().unwrap().on, "both writes failed: stay at the last confirmed Live");
        assert_eq!(st.mic_mute_pending, None);

        // first click taken, second refused: hardware is muted, so show Muted
        st.mic_mute_seq = 4;
        st.mic_mute_pending = Some(true);
        let mute = MicCmd { card: "2".into(), control: "Mic", direction: "capture", value: "nocap".into(), seq: 3 };
        let unmute = MicCmd { card: "2".into(), control: "Mic", direction: "capture", value: "cap".into(), seq: 4 };
        mic_done(&mut st, &Ok(()), &mute);
        mic_done(&mut st, &Err(anyhow::anyhow!("no such control")), &unmute);
        assert!(!st.mic.ok().unwrap().gain.as_ref().unwrap().on, "the accepted mute is what amixer confirmed");
    }

    #[test]
    fn a_mute_timeout_does_not_restore_the_old_confirmed_state() {
        let mut st = State {
            mic: Dev::Ok(Mic {
                card: "2".into(),
                monitor: Some(audio::Level { value: 0, max: 100, on: true }),
                gain: Some(audio::Level { value: 60, max: 100, on: false }),
                speaker: Some(audio::Level { value: 10, max: 100, on: true }),
            }),
            mic_mute_seq: 1,
            mic_mute_pending: Some(true),
            ..Default::default()
        };
        let unmute = MicCmd { card: "2".into(), control: "Mic", direction: "capture", value: "cap".into(), seq: 1 };
        let timeout = anyhow::Error::from(std::io::Error::from(std::io::ErrorKind::TimedOut)).context("amixer");
        mic_done(&mut st, &Err(timeout), &unmute);
        assert!(st.mic.ok().unwrap().gain.is_none(), "a timed-out switch is unknown until the next poll");
        assert_eq!(st.mic_mute_pending, None);
    }

    #[test]
    fn an_older_mute_command_does_not_clear_a_newer_pending_click() {
        let mut st = State {
            mic: Dev::Ok(Mic {
                card: "2".into(),
                monitor: Some(audio::Level { value: 0, max: 100, on: true }),
                gain: Some(audio::Level { value: 60, max: 100, on: true }),
                speaker: Some(audio::Level { value: 10, max: 100, on: true }),
            }),
            mic_mute_seq: 2,
            mic_mute_pending: Some(true),
            ..Default::default()
        };
        let older = MicCmd { card: "2".into(), control: "Mic", direction: "capture", value: "nocap".into(), seq: 1 };
        mic_done(&mut st, &Ok(()), &older);
        assert_eq!(st.mic_mute_pending, Some(true), "the newer click must stay pending");
        let on = st.mic.ok().unwrap().gain.as_ref().unwrap().on;
        assert!(!on, "amixer accepted the older mute");
        assert_eq!(crate::mic_status(on, st.mic_mute_pending), "Unmuting…");
        let newer = MicCmd { card: "2".into(), control: "Mic", direction: "capture", value: "cap".into(), seq: 2 };
        mic_done(&mut st, &Ok(()), &newer);
        assert_eq!(st.mic_mute_pending, None);
        assert!(st.mic.ok().unwrap().gain.as_ref().unwrap().on);
    }

    #[test]
    fn a_dropped_mute_does_not_stick_after_the_yeti_is_gone() {
        let mut st = State {
            mic_mute_seq: 2,
            mic_mute_pending: Some(false),
            ..Default::default()
        };
        let older = MicCmd { card: "2".into(), control: "Mic", direction: "capture", value: "nocap".into(), seq: 1 };
        finish_mic_cmd(&mut st, &older);
        assert_eq!(st.mic_mute_pending, Some(false), "an older dropped click must not clear a newer pending one");
        let newest = MicCmd { card: "2".into(), control: "Mic", direction: "capture", value: "nocap".into(), seq: 2 };
        finish_mic_cmd(&mut st, &newest);
        assert_eq!(st.mic_mute_pending, None, "the dropped latest click must not keep overriding later polls");
    }

    #[test]
    fn mic_levels_stick_only_when_amixer_takes_it() {
        let mut st = State {
            mic: Dev::Ok(Mic {
                card: "2".into(),
                monitor: Some(audio::Level { value: 0, max: 100, on: true }),
                gain: Some(audio::Level { value: 60, max: 100, on: true }),
                speaker: Some(audio::Level { value: 10, max: 100, on: true }),
            }),
            ..Default::default()
        };
        // refused gain: the slider keeps what the mic still runs at
        let gain = MicCmd { card: "2".into(), control: "Mic", direction: "capture", value: "80".into(), seq: 0 };
        mic_done(&mut st, &Err(anyhow::anyhow!("no such control")), &gain);
        assert!(st.mic.ok().unwrap().gain.as_ref().unwrap().value == 60, "a refused gain must not move the slider");
        // accepted gain: now it moves
        mic_done(&mut st, &Ok(()), &gain);
        assert!(st.mic.ok().unwrap().gain.as_ref().unwrap().value == 80);
        // monitor and headphone jack volume: same rule
        let mon = MicCmd { card: "2".into(), control: "Mic", direction: "playback", value: "40".into(), seq: 0 };
        mic_done(&mut st, &Err(anyhow::anyhow!("no such control")), &mon);
        assert!(st.mic.ok().unwrap().monitor.as_ref().unwrap().value == 0);
        mic_done(&mut st, &Ok(()), &mon);
        assert!(st.mic.ok().unwrap().monitor.as_ref().unwrap().value == 40);
        let spk = MicCmd { card: "2".into(), control: "Speaker", direction: "playback", value: "25".into(), seq: 0 };
        mic_done(&mut st, &Err(anyhow::anyhow!("no such control")), &spk);
        assert!(st.mic.ok().unwrap().speaker.as_ref().unwrap().value == 10);
        mic_done(&mut st, &Ok(()), &spk);
        assert!(st.mic.ok().unwrap().speaker.as_ref().unwrap().value == 25);
    }

    #[test]
    fn lcd_image_sticks_only_when_the_device_takes_it() {
        let old = std::env::temp_dir().join("rig-hub-test-old.png");
        let new = std::env::temp_dir().join("rig-hub-test-new.gif");
        let mut st = State { settings: Settings { lcd_image: Some(old.clone()), ..Default::default() }, ..Default::default() };
        // refused switch back to the liquid temperature: the stored image stays
        lcd_done(&mut st, &Err(anyhow::anyhow!("unplugged")), None, false);
        assert!(st.settings.lcd_image == Some(old.clone()), "a refused change must keep the stored image");
        // accepted switch: now it clears
        lcd_done(&mut st, &Ok(()), None, false);
        assert!(st.settings.lcd_image.is_none());
        // same for storing a picked image: refused keeps nothing stored, accepted stores it
        lcd_done(&mut st, &Err(anyhow::anyhow!("upload failed")), Some(new.clone()), false);
        assert!(st.settings.lcd_image.is_none());
        lcd_done(&mut st, &Ok(()), Some(new.clone()), false);
        assert!(st.settings.lcd_image == Some(new.clone()));
        // failed AFTER the LCD memory was wiped: the screen shows liquid and the old image
        // is gone from the device, so the stored image must be cleared, not kept
        lcd_done(&mut st, &Err(anyhow::anyhow!("bulk write timed out")), Some(new.clone()), true);
        assert!(st.settings.lcd_image.is_none(), "a wipe + failure must clear the stored image");
    }

    #[test]
    fn unparseable_settings_are_kept_as_a_bad_copy() {
        // settings.json that doesn't parse (half-written by a crash, hand-edit typo):
        // load falls back to defaults and the next save would overwrite the file,
        // so the unreadable original must be kept for recovery.
        let dir = std::env::temp_dir().join(format!("rig-hub-test-bad-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let p = dir.join("settings.json");
        std::fs::write(&p, "banana").unwrap();
        let s = Settings::load_from(&p);
        assert!(s == Settings::default(), "unparseable settings fall back to defaults");
        assert_eq!(std::fs::read_to_string(dir.join("settings.json.bad")).unwrap(), "banana",
            "the unreadable original must be kept as settings.json.bad before a save overwrites it");
        // a later bad file doesn't clobber the first copy (that one is the user's own file)
        std::fs::write(&p, "{").unwrap();
        let _ = Settings::load_from(&p);
        assert_eq!(std::fs::read_to_string(dir.join("settings.json.bad")).unwrap(), "banana");
        // a readable file in a fresh dir creates no copy
        let dir2 = std::env::temp_dir().join(format!("rig-hub-test-bad2-{}", std::process::id()));
        std::fs::create_dir_all(&dir2).unwrap();
        let p2 = dir2.join("settings.json");
        std::fs::write(&p2, r#"{"theme":"Nord"}"#).unwrap();
        let s = Settings::load_from(&p2);
        assert!(s.theme == "Nord", "readable settings are used as they are");
        assert!(!dir2.join("settings.json.bad").exists());
        let _ = std::fs::remove_dir_all(&dir);
        let _ = std::fs::remove_dir_all(&dir2);
    }

    #[test]
    fn a_panicking_worker_marks_missing_and_comes_back() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        static CALLS: AtomicUsize = AtomicUsize::new(0);
        static RESETS: AtomicUsize = AtomicUsize::new(0);
        // panics on its first run, works on its second
        fn flaky(st: Shared, ctx: Context, rx: &Receiver<()>) {
            if CALLS.fetch_add(1, Ordering::SeqCst) == 0 {
                panic!("first run dies");
            }
            update(&st, &ctx, |s| s.cooler = Dev::Ok(Cooler { name: "back", brightness: Some(1) }));
            let _ = rx.recv(); // stay until the test drops the sender
        }
        fn reset(s: &mut State) {
            RESETS.fetch_add(1, Ordering::SeqCst);
            s.cooler = Dev::Missing("restarting".into());
        }
        let st: Shared = Arc::default();
        let ctx = Context::default();
        let tx = go("test-cooler", &st, &ctx, reset, flaky);
        drop(tx); // let the worker end once it has recovered
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            if matches!(lock_state(&st).cooler, Dev::Ok(_)) {
                break;
            }
            assert!(Instant::now() < deadline, "a panicking worker must restart, not hang on Loading");
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(RESETS.load(Ordering::SeqCst) >= 1, "the panic must mark the device Missing first");
    }

    #[test]
    fn lock_state_recovers_from_a_poisoned_mutex() {
        let st: Shared = Arc::new(Mutex::new(State::default()));
        let clone = st.clone();
        let panicked = std::thread::spawn(move || {
            let _guard = clone.lock().unwrap();
            panic!("poison the mutex on purpose");
        });
        assert!(panicked.join().is_err());
        assert!(st.is_poisoned());
        // every later lock — the worker restart, the other workers, the UI — must still work
        lock_state(&st).cooler = Dev::Missing("still usable".into());
        assert!(matches!(lock_state(&st).cooler, Dev::Missing(_)));
    }

    #[test]
    fn a_panic_under_the_lock_still_restarts_the_worker() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        static CALLS: AtomicUsize = AtomicUsize::new(0);
        // panics on its first run INSIDE the update closure, i.e. while the guard is held:
        // the mutex is poisoned, and the reset + restart after the catch_unwind must still
        // get the lock (with a plain unwrap they would panic and the thread would die)
        fn flaky(st: Shared, ctx: Context, rx: &Receiver<()>) {
            if CALLS.fetch_add(1, Ordering::SeqCst) == 0 {
                update(&st, &ctx, |_| panic!("boom while holding the lock"));
            }
            update(&st, &ctx, |s| s.cooler = Dev::Ok(Cooler { name: "back", brightness: Some(1) }));
            let _ = rx.recv(); // stay until the test drops the sender
        }
        fn reset(s: &mut State) {
            s.cooler = Dev::Missing("restarting".into());
        }
        let st: Shared = Arc::default();
        let ctx = Context::default();
        let tx = go("test-cooler-poison", &st, &ctx, reset, flaky);
        drop(tx);
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            if matches!(lock_state(&st).cooler, Dev::Ok(_)) {
                break;
            }
            assert!(Instant::now() < deadline, "a panic under the lock must not kill the worker restart");
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    #[test]
    fn a_wrong_typed_field_only_resets_itself() {
        // {"theme": 5, "sidetone": 40}: the whole struct used to fail and every setting
        // reset to its default; only the wrong-typed field may fall back to its default
        let dir = std::env::temp_dir().join(format!("rig-hub-test-field-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let p = dir.join("settings.json");
        std::fs::write(&p, r#"{"theme": 5, "sidetone": 40}"#).unwrap();
        let s = Settings::load_from(&p);
        assert!(s.theme == "Midnight", "the wrong-typed field falls back to its default");
        assert!(s.sidetone == Some(40), "the good field must survive");
        assert!(s.close_to_tray, "untouched fields keep their defaults");
        assert_eq!(
            std::fs::read_to_string(dir.join("settings.json.bad")).unwrap(),
            r#"{"theme": 5, "sidetone": 40}"#,
            "what was dropped must be kept next to the file for recovery"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_broken_headset_name_does_not_make_saved_settings_portable() {
        let map = serde_json::from_str(r#"{"theme":"Nord","headset_name":5,"sidetone":120,"idle_minutes":0}"#).unwrap();
        let (settings, dropped) = Settings::parse_fields(map);
        assert!(dropped);
        assert_eq!(settings.theme, "Nord");
        assert!(reapply_list(&State::new(settings)).is_empty());
    }

    #[test]
    fn every_field_wrong_means_defaults_and_a_bad_copy() {
        let dir = std::env::temp_dir().join(format!("rig-hub-test-fields-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let p = dir.join("settings.json");
        let bad = r#"{"theme":5,"close_to_tray":1,"notify_dpi":1,"notify_battery":1,"lcd_image":5,"lcd_angle":"x","headset_name":5,"other_headsets":1,"sidetone":-1,"idle_minutes":"x","eq_on":1,"eq_preset":5,"eq_custom":5,"eq_apps":5,"tray_rows":5,"lights":5}"#;
        std::fs::write(&p, bad).unwrap();
        let s = Settings::load_from(&p);
        assert!(s == Settings::default(), "no good field is left, so all defaults");
        // this file names every field; a new Settings field must also join load_from's field! list
        let fields = serde_json::to_value(Settings::default()).unwrap();
        let broken: serde_json::Value = serde_json::from_str(bad).unwrap();
        assert!(fields.as_object().unwrap().keys().all(|key| broken.get(key).is_some()));
        assert_eq!(std::fs::read_to_string(dir.join("settings.json.bad")).unwrap(), bad);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn null_field_falls_back_but_an_optional_null_is_a_value() {
        let dir = std::env::temp_dir().join(format!("rig-hub-test-null-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let p = dir.join("settings.json");
        // null for a plain field is not a value: default, and kept as .bad
        std::fs::write(&p, r#"{"theme": null, "sidetone": 30}"#).unwrap();
        let s = Settings::load_from(&p);
        assert!(s.theme == "Midnight");
        assert!(s.sidetone == Some(30));
        assert!(dir.join("settings.json.bad").exists(), "the dropped field is kept for recovery");
        // null is a real value for an optional field: kept, nothing dropped
        let dir2 = std::env::temp_dir().join(format!("rig-hub-test-null2-{}", std::process::id()));
        std::fs::create_dir_all(&dir2).unwrap();
        let p2 = dir2.join("settings.json");
        std::fs::write(&p2, r#"{"lcd_image": null, "theme": "Nord"}"#).unwrap();
        let s = Settings::load_from(&p2);
        assert!(s.lcd_image.is_none());
        assert!(s.theme == "Nord");
        assert!(!dir2.join("settings.json.bad").exists(), "nothing was dropped");
        let _ = std::fs::remove_dir_all(&dir);
        let _ = std::fs::remove_dir_all(&dir2);
    }

    #[test]
    fn a_saved_file_loads_back_unchanged() {
        // round-trip through a real file on disk, not just through a string
        let dir = std::env::temp_dir().join(format!("rig-hub-test-round-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let p = dir.join("settings.json");
        let s = Settings { theme: "Nord".into(), lcd_angle: -90.0, lcd_image: Some(dir.clone()), ..Default::default() };
        s.save_at(&p);
        assert!(Settings::load_from(&p) == s, "a valid file round-trips unchanged");
        assert!(!dir.join("settings.json.bad").exists(), "nothing was dropped");
        // unknown extra fields (a future version) are still ignored, not dropped
        std::fs::write(&p, r#"{"theme":"Nord","nonsense":{"a":[1]}}"#).unwrap();
        let s = Settings::load_from(&p);
        assert!(s.theme == "Nord");
        assert!(!dir.join("settings.json.bad").exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[test]
    fn save_follows_a_symlinked_settings_json() {
        // dotfiles: settings.json is a symlink into the dotfiles repo, and a save must
        // replace the target, not the link
        let dir = std::env::temp_dir().join(format!("rig-hub-test-link-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let target = dir.join("target.json");
        std::fs::write(&target, "old").unwrap();
        let link = dir.join("settings.json");
        std::os::unix::fs::symlink(&target, &link).unwrap();
        Settings { theme: "Nord".into(), ..Default::default() }.save_at(&link);
        let saved = std::fs::read_to_string(&target).unwrap();
        assert!(saved.contains("\"theme\": \"Nord\""), "the symlink target got the settings");
        assert!(
            std::fs::symlink_metadata(&link).unwrap().file_type().is_symlink(),
            "the link itself is still a link"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[test]
    fn save_follows_a_dangling_symlinked_settings_json() {
        // A dotfiles link may point to a not-yet-created settings file. Saving must
        // create the target instead of replacing the link when canonicalize fails.
        let dir = std::env::temp_dir().join(format!("rig-hub-test-dangling-link-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let target = dir.join("target.json");
        let link = dir.join("settings.json");
        std::os::unix::fs::symlink(&target, &link).unwrap();

        assert!(Settings { theme: "Nord".into(), ..Default::default() }.save_at(&link));
        assert!(std::fs::read_to_string(&target).unwrap().contains("\"theme\": \"Nord\""));
        assert!(std::fs::symlink_metadata(&link).unwrap().file_type().is_symlink());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[test]
    fn save_follows_a_relative_dangling_symlink_target() {
        let dir = std::env::temp_dir().join(format!("rig-hub-test-relative-link-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let target = dir.join("target.json");
        let link = dir.join("settings.json");
        std::os::unix::fs::symlink("target.json", &link).unwrap();

        assert!(Settings { theme: "Nord".into(), ..Default::default() }.save_at(&link));
        assert!(std::fs::read_to_string(&target).unwrap().contains("\"theme\": \"Nord\""));
        assert!(std::fs::symlink_metadata(&link).unwrap().file_type().is_symlink());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[test]
    fn load_cleans_a_stale_temp_beside_the_symlink_target() {
        // a crashed save writes settings.tmp.<pid> next to the resolved target.
        // load used to sweep the link's directory, so a dotfiles target kept the
        // temp file forever.
        let dir = std::env::temp_dir().join(format!("rig-hub-test-link-tmp-{}", std::process::id()));
        let dots = dir.join("dotfiles");
        let cfg = dir.join("config");
        std::fs::create_dir_all(&dots).unwrap();
        std::fs::create_dir_all(&cfg).unwrap();
        let target = dots.join("target.json");
        std::fs::write(&target, r#"{"theme":"Nord"}"#).unwrap();
        let link = cfg.join("settings.json");
        std::os::unix::fs::symlink(&target, &link).unwrap();
        write_stale(&dots.join("target.tmp.999999"));
        write_stale(&cfg.join("settings.tmp.999999"));
        let s = Settings::load_from(&link);
        assert!(s.theme == "Nord");
        assert!(!dots.join("target.tmp.999999").exists(), "stale temp beside the target is removed");
        assert!(cfg.join("settings.tmp.999999").exists(), "the link's directory is not where the write goes");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[test]
    fn save_rejects_a_symlink_cycle() {
        let dir = std::env::temp_dir().join(format!("rig-hub-test-symlink-cycle-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let first = dir.join("first.json");
        let second = dir.join("second.json");
        std::os::unix::fs::symlink("second.json", &first).unwrap();
        std::os::unix::fs::symlink("first.json", &second).unwrap();

        assert!(!Settings::default().save_at(&first));
        assert!(std::fs::symlink_metadata(&first).unwrap().file_type().is_symlink());
        assert!(std::fs::symlink_metadata(&second).unwrap().file_type().is_symlink());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn invalid_utf8_settings_are_kept_as_a_bad_copy() {
        // settings.json with invalid UTF-8: read_to_string used to fail -> plain defaults,
        // and the broken file was silently overwritten by the next save
        let dir = std::env::temp_dir().join(format!("rig-hub-test-utf8-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let p = dir.join("settings.json");
        std::fs::write(&p, [0xff, 0xfe]).unwrap();
        let s = Settings::load_from(&p);
        assert!(s == Settings::default(), "unparseable bytes fall back to defaults");
        assert!(
            dir.join("settings.json.bad").exists(),
            "the unreadable original must be kept as settings.json.bad"
        );
        assert_eq!(std::fs::read(dir.join("settings.json.bad")).unwrap(), [0xff, 0xfe], "the .bad copy keeps the original bytes");
        // a bad byte inside a JSON string decodes lossily into valid JSON: the original is still kept
        let _ = std::fs::remove_file(dir.join("settings.json.bad"));
        std::fs::write(&p, b"{\"theme\":\"\xff\",\"sidetone\":7}").unwrap();
        let s = Settings::load_from(&p);
        assert!(s.sidetone == Some(7));
        assert_eq!(std::fs::read(dir.join("settings.json.bad")).unwrap(), b"{\"theme\":\"\xff\",\"sidetone\":7}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn stale_tmp_files_from_older_processes_are_cleaned_on_load() {
        // a crash mid-write leaves settings.tmp.<oldpid> next to settings.json forever
        // (write_atomic's temp name carries the pid); load must sweep those, and only those
        let dir = std::env::temp_dir().join(format!("rig-hub-test-tmp-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let p = dir.join("settings.json");
        std::fs::write(&p, r#"{"theme":"Nord"}"#).unwrap();
        write_stale(&dir.join("settings.tmp.999999")); // another process, long gone
        std::fs::write(dir.join("settings.tmp.555555"), "live").unwrap(); // another instance saving right now
        write_stale(&dir.join(format!("settings.tmp.{}", std::process::id()))); // ours: a live write
        std::fs::write(dir.join("settings.json.bak"), "keep").unwrap(); // not the pattern
        std::fs::write(dir.join("settings.tmp.txt"), "keep").unwrap(); // suffix isn't a pid
        std::fs::create_dir_all(dir.join("settings.tmp.888888")).unwrap(); // a directory, not a file
        let s = Settings::load_from(&p);
        assert!(s.theme == "Nord");
        assert!(!dir.join("settings.tmp.999999").exists(), "a stale pid's temp file must be removed on load");
        assert!(dir.join("settings.tmp.555555").exists(), "a fresh temp file may belong to another instance's save");
        assert!(dir.join(format!("settings.tmp.{}", std::process::id())).exists(), "our own pid's temp file belongs to a live write");
        assert!(dir.join("settings.json.bak").exists(), "only the exact settings.tmp.<pid> pattern is touched");
        assert!(dir.join("settings.tmp.txt").exists(), "a non-pid suffix is not the pattern");
        assert!(dir.join("settings.tmp.888888").exists(), "a directory with that name is left alone");
        #[cfg(unix)]
        {
            // a symlink with that name is left alone too (its target least of all)
            std::os::unix::fs::symlink(dir.join("settings.json.bak"), dir.join("settings.tmp.666666")).unwrap();
            let _ = Settings::load_from(&p);
            assert!(dir.join("settings.tmp.666666").symlink_metadata().is_ok(), "a matching symlink is not removed");
            assert!(dir.join("settings.json.bak").exists());
        }
        // also swept when settings.json itself is unparseable (the same load path)
        std::fs::write(&p, "banana").unwrap();
        write_stale(&dir.join("settings.tmp.777777"));
        let _ = Settings::load_from(&p);
        assert!(!dir.join("settings.tmp.777777").exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_stale_temp_from_the_bad_copy_write_is_cleaned_too() {
        // keep_bad_copy writes settings.json.bad through write_atomic, whose temp replaces
        // the last extension: settings.json.tmp.<pid>. A crash mid-write used to leave it
        // next to settings.json forever because only settings.tmp.<pid> was swept.
        let dir = std::env::temp_dir().join(format!("rig-hub-test-badtmp-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let p = dir.join("settings.json");
        std::fs::write(&p, r#"{"theme":"Nord"}"#).unwrap();
        write_stale(&dir.join("settings.json.tmp.999999")); // the .bad write's temp, another pid, stale
        std::fs::write(dir.join("settings.json.tmp.555555"), "live").unwrap(); // fresh: another instance mid-save
        write_stale(&dir.join("settings.tmp.999998")); // the plain save's temp: still swept as before
        let s = Settings::load_from(&p);
        assert!(s.theme == "Nord");
        assert!(!dir.join("settings.json.tmp.999999").exists(), "the .bad write's stale temp must be swept too");
        assert!(!dir.join("settings.tmp.999998").exists());
        assert!(dir.join("settings.json.tmp.555555").exists(), "a fresh temp file may be a live save");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[test]
    fn save_reports_failure_and_later_success() {
        // a full disk or a read-only config dir used to fail silently: save must say so,
        // and report success again once the directory is writable
        use std::os::unix::fs::PermissionsExt;
        let dir = std::env::temp_dir().join(format!("rig-hub-test-readonly-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let p = dir.join("settings.json");
        let s = Settings { theme: "Nord".into(), ..Default::default() };
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o500)).unwrap();
        assert!(!s.save_at(&p), "a read-only dir must report a failed save");
        assert!(!p.exists(), "a failed save must leave no half-written file");
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700)).unwrap();
        assert!(s.save_at(&p), "once writable, the save works again");
        assert_eq!(std::fs::read_to_string(&p).unwrap(), serde_json::to_string_pretty(&s).unwrap());
        let _ = std::fs::remove_dir_all(&dir);
    }
}

#[cfg(test)]
mod prop_tests {
    use super::*;
    use proptest::prelude::*;

    /// A Settings with only finite angles (JSON can't hold NaN; an overflow becomes ±inf,
    /// which serializes to null and loads back as the default — covered separately).
    fn any_settings() -> impl Strategy<Value = Settings> {
        (
            "[A-Za-z0-9 _-]{0,20}",
            any::<bool>(),
            any::<bool>(),
            any::<bool>(),
            prop::option::of(proptest::collection::vec(any::<char>(), 0..20).prop_map(|cs| PathBuf::from(cs.into_iter().collect::<String>()))),
            any::<f32>().prop_filter("finite", |f| f.is_finite()),
            // the valid UI ranges: an out-of-range value loads as "never set" (tested separately)
            prop::option::of(0..=128u32),
            prop::option::of(0..=90u32),
        )
            .prop_map(
                |(theme, close_to_tray, notify_dpi, notify_battery, lcd_image, lcd_angle, sidetone, idle_minutes)| Settings {
                    theme,
                    close_to_tray,
                    notify_dpi,
                    notify_battery,
                    lcd_image,
                    lcd_angle,
                    sidetone,
                    idle_minutes,
                    ..Default::default()
                },
            )
    }

    /// load_from on one explicit path, so all cases of a test share one scratch dir.
    fn load_bytes(tag: &str, bytes: &[u8]) -> Settings {
        let dir = std::env::temp_dir().join(format!("rig-hub-prop-{tag}-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let p = dir.join("settings.json");
        std::fs::write(&p, bytes).unwrap();
        let s = Settings::load_from(&p);
        let _ = std::fs::remove_dir_all(&dir);
        s
    }

    proptest! {
        #[test]
        fn settings_load_never_panics_on_any_file_bytes(bytes in proptest::collection::vec(any::<u8>(), 0..200)) {
            let s = load_bytes("bytes", &bytes);
            // whatever came out must survive a save + load round-trip unchanged, except a
            // non-finite angle (JSON overflow), which is a known corrupt value handled as 0°
            if s.lcd_angle.is_finite() {
                let dir = std::env::temp_dir().join(format!("rig-hub-prop-rt-{}", std::process::id()));
                std::fs::create_dir_all(&dir).unwrap();
                let p = dir.join("settings.json");
                prop_assert!(s.save_at(&p));
                prop_assert_eq!(Settings::load_from(&p), s);
                let _ = std::fs::remove_dir_all(&dir);
            } else {
                prop_assert!(s.lcd_angle.is_infinite(), "load can only produce ±inf, never NaN");
            }
        }

        #[test]
        fn a_saved_settings_file_always_loads_back_equal(s in any_settings()) {
            let dir = std::env::temp_dir().join(format!("rig-hub-prop-save-{}", std::process::id()));
            std::fs::create_dir_all(&dir).unwrap();
            let p = dir.join("settings.json");
            prop_assert!(s.save_at(&p));
            prop_assert_eq!(Settings::load_from(&p), s);
            let _ = std::fs::remove_dir_all(&dir);
        }

        #[test]
        fn a_whole_valid_settings_json_loads_verbatim(s in any_settings()) {
            let bytes = serde_json::to_vec(&s).unwrap();
            prop_assert_eq!(load_bytes("json", &bytes), s);
        }
    }
}
