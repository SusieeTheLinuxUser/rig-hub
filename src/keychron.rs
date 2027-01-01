//! The Keychron part of the Keyboard page: a picture of the keyboard with its keys, lights,
//! macros and a key test. Edits go into `State::keychron`; the worker writes them on Save.

use crate::keycodes::{self as kc, Entry, cap, describe};
use crate::theme::{self, Palette, bold};
use crate::via::{self, Config, Effect, Live, Step};
use crate::workers::{self, Dev, KcFirmware, KeychronCmd as Cmd, Shared, State, UpdateCheck, lock_state, set_toast};
use crate::{Bar, card, live_slider, modal, pill, save_bar, toggle};
use eframe::egui::{self, Align2, Color32, Event, Rect, RichText, Sense, Stroke, StrokeKind, Ui, vec2};
use std::collections::HashSet;
use std::sync::mpsc::{Receiver, Sender};
use std::time::{Duration, Instant};

const EFFECTS: [&str; 25] = [
    "Off", "One color", "Breathing", "Spiral, one color", "All colors, slowly", "Rainbow, left to right", "Rainbow, up and down",
    "Rainbow arrows", "Rainbow, out from the middle", "Rainbow, out from two sides", "Rainbow pinwheel", "Rainbow spiral",
    "Two beacons", "Rainbow beacon", "Jellybeans", "Pixel rain", "Heatmap (warm where you type)", "Digital rain", "Key lights up when pressed",
    "Wide glow around pressed keys", "Lines from pressed keys", "Rainbow splash from pressed keys", "Splash from pressed keys",
    "Your own colors, key by key", "Two zones with their own effects",
];
const PAINT_KINDS: [&str; via::PAINT_KINDS as usize] = ["Steady", "Breathing", "Key lights up when pressed", "Wide glow when pressed", "Splash when pressed"];
const SNAP_MODES: [&str; via::SNAP_MODES as usize] =
    ["Off", "Normal (both together: the newer one)", "The last pressed one wins", "The first key always wins", "The second key always wins", "Both together cancel out"];
const DEBOUNCE: [&str; via::DEBOUNCE_KINDS as usize] = [
    "Steady, whole keyboard", "Steady, per row", "Steady, per key", "Fast, per row", "Fast, per key", "Fast press, steady release", "Off",
];
const SWATCHES: [(u8, u8, u8); 10] = [
    (255, 255, 255), (255, 0, 0), (255, 110, 0), (255, 220, 0), (0, 255, 0), (0, 255, 200), (0, 120, 255), (90, 0, 255), (255, 0, 200), (0, 0, 0),
];

// ------------------------------------------------------------------ colors

/// The keyboard's hue, saturation and value are all 0-255.
fn to_color([h, s, v]: [u8; 3]) -> Color32 {
    let (h, s, v) = (f32::from(h) / 256.0 * 6.0, f32::from(s) / 255.0, f32::from(v));
    let f = |n: f32| {
        let k = (n + h) % 6.0;
        (v * (1.0 - s * k.min(4.0 - k).clamp(0.0, 1.0))).round() as u8
    };
    Color32::from_rgb(f(5.0), f(3.0), f(1.0))
}

fn from_color(c: Color32) -> [u8; 3] {
    let [r, g, b] = [c.r(), c.g(), c.b()].map(f32::from);
    let (max, min) = (r.max(g).max(b), r.min(g).min(b));
    let d = max - min;
    if max == 0.0 || d == 0.0 {
        return [0, 0, max as u8];
    }
    let h = if max == r {
        ((g - b) / d).rem_euclid(6.0)
    } else if max == g {
        (b - r) / d + 2.0
    } else {
        (r - g) / d + 4.0
    };
    [(h / 6.0 * 256.0).round() as u16 as u8, (d / max * 255.0).round() as u8, max as u8]
}

/// A color button. Some(color) while the user picks.
fn color_button(ui: &mut Ui, now: [u8; 3]) -> Option<[u8; 3]> {
    let mut c = to_color(now);
    egui::widgets::color_picker::color_edit_button_srgba(ui, &mut c, egui::widgets::color_picker::Alpha::Opaque).changed().then(|| from_color(c))
}

fn uses_color(effect: u8) -> bool {
    matches!(effect, 1..=3 | 18..=20 | 22)
}

// ----------------------------------------------------------------- picture

struct Look {
    text: String,
    tip: String,
    fill: Color32,
    fg: Color32,
    outline: Option<Color32>,
}

struct Touch {
    key: usize,
    clicked: bool,
    /// the mouse button is down on it
    held: bool,
}

/// The keyboard. Returns the key under the pointer.
fn picture(ui: &mut Ui, p: &Palette, live: &Live, look: impl Fn(usize) -> Look) -> Option<Touch> {
    let (w, h) = live.board.size();
    let unit = (ui.available_width() / w).min(46.0);
    let (rect, resp) = ui.allocate_exact_size(vec2(w * unit, h * unit), Sense::click_and_drag());
    let pointer = resp.hover_pos().or_else(|| resp.interact_pointer_pos());
    let mut touch = None;
    for k in &live.board.keys {
        let r = Rect::from_min_size(rect.min + vec2(k.x, k.y) * unit, vec2(k.w, k.h) * unit).shrink(1.5);
        let l = look(k.at);
        let round = if k.knob { r.width() / 2.0 } else { 5.0 };
        let hover = pointer.is_some_and(|at| r.contains(at));
        let stroke = match l.outline {
            Some(c) => Stroke::new(2.0, c),
            None => Stroke::new(1.0, if hover { p.sub } else { p.border }),
        };
        ui.painter().rect(r, round, l.fill, stroke, StrokeKind::Inside);
        // the biggest text that fits; the full one is in the tooltip
        for size in [13.0, 11.0, 9.0, 7.5] {
            let galley = ui.painter().layout_no_wrap(l.text.clone(), egui::FontId::proportional(size), l.fg);
            if galley.size().x <= r.width() - 4.0 || size < 8.0 {
                ui.painter().with_clip_rect(r).galley(Align2::CENTER_CENTER.anchor_size(r.center(), galley.size()).min, galley, l.fg);
                break;
            }
        }
        if hover {
            touch = Some(Touch { key: k.at, clicked: resp.clicked(), held: resp.is_pointer_button_down_on() });
            resp.clone().on_hover_text_at_pointer(&l.tip).on_hover_cursor(egui::CursorIcon::PointingHand);
        }
    }
    touch
}

/// Important keys the edits take away, per position of the Mac/Windows switch.
fn lost(live: &Live) -> Vec<(String, Vec<String>)> {
    let n = live.cfg.layers.len();
    let base = |c: &Config, l: usize| -> Vec<u16> {
        c.layers[l]
            .iter()
            .enumerate()
            .map(|(k, code)| if *code == kc::PASS { shows_through(&c.layers, l, k) } else { *code })
            .collect()
    };
    (0..n)
        .step_by(2)
        .map(|l| (layer_name(l, n), kc::lost(&base(&live.saved, l), &base(&live.cfg, l))))
        .filter(|(_, keys)| !keys.is_empty())
        .collect()
}

fn place_name(live: &Live, key: usize) -> String {
    // the key's name on a new keyboard: what it types on the base layer
    let code = live.cfg.layers.get(usize::from(live.base.unwrap_or(0))).and_then(|l| l.get(key)).copied().unwrap_or(kc::NONE);
    let code = if code == kc::PASS { live.cfg.layers[0][key] } else { code };
    describe(code)
}

/// The Mac/Windows switch picks layer 0 or 2, and Fn adds one.
fn layer_name(n: usize, of: usize) -> String {
    match (n, of) {
        (0, 4) => "Mac".into(),
        (1, 4) => "Mac + Fn".into(),
        (2, 4) => "Windows".into(),
        (3, 4) => "Windows + Fn".into(),
        _ => format!("Layer {n}"),
    }
}

/// The key that shows through a "same as the layer below" key: the base layer under an Fn
/// layer, and the bottom one under that.
fn shows_through(layers: &[Vec<u16>], layer: usize, key: usize) -> u16 {
    let below = if layer % 2 == 1 { layer - 1 } else { 0 };
    match layers[below][key] {
        kc::PASS => layers[0][key],
        code => code,
    }
}

// ------------------------------------------------------------------- panel

#[derive(Clone, Copy, Default, PartialEq)]
enum Tab {
    #[default]
    Keys,
    Lights,
    Macros,
    Test,
    More,
}

#[derive(Clone, Copy, PartialEq)]
enum Target {
    Key(usize),
    /// turning the knob; true = right
    Knob(bool),
}

pub struct Panel {
    asked: bool,
    tab: Tab,
    layer: Option<usize>,
    target: Option<Target>,
    group: usize,
    search: String,
    // the "two jobs" and "shortcut" keys being put together
    tap: u8,
    hold: Hold,
    mods: u8,
    brush: [u8; 3],
    zone: u8,
    slot: usize,
    /// (macro, when the last key moved) while recording
    recording: Option<(usize, Option<Instant>)>,
    /// steps the macro had when the recording started
    had: usize,
    pauses: bool,
    text: String,
    held: HashSet<usize>,
    seen: HashSet<usize>,
    undo: Vec<Config>,
    /// what was there before a file was loaded, from the thread that loads it
    loaded: (Sender<Config>, Receiver<Config>),
    /// when the keyboard was last asked where its Mac/Windows switch is
    asked_switch: Option<Instant>,
    /// (what was edited, when): a drag through a color picker is one step back, not fifty
    last_edit: Option<(&'static str, Instant)>,
    sure: Option<Big>,
    /// "these keys would be gone" is open
    warn: bool,
    /// the firmware guide is open: the warnings that are ticked, and whether the steps are shown
    guide: Option<([bool; RISKS.len()], bool)>,
    /// the firmware version that was last looked up
    looked_up: Option<String>,
}

const CABLE: &str = "Only works with the USB cable plugged in. What you save stays in the keyboard, so it also works over Bluetooth and the receiver.";

/// Each one has to be ticked before the guide shows how.
const RISKS: [(&str, &str); 4] = [
    ("It can break your keyboard.", "If an update is interrupted or the file is wrong, the keyboard can stop working. Sometimes nothing brings it back."),
    ("Don't do it without a reason.", "Keychron says the same: if everything works, don't flash the firmware."),
    ("You can lose your keys, lights and macros.", "Save them to a file first. The first step has a button for that."),
    ("It is at your own risk.", "You do the update yourself, with Keychron's tool on Keychron's site. Rig Hub and the people who make it take no responsibility for a broken keyboard, lost settings or anything else that goes wrong."),
];
/// What Keychron's own page says (keychron.com/pages/how-to-factory-reset-or-use-the-launcher-web-app-to-flash-firmware-for-your-keyboard).
const STEPS: [&str; 8] = [
    "Save your settings to a file with the button below. Use the mouse for the rest: the keyboard doesn't type during the update. On a laptop, plug in the charger.",
    "Set the switch on the back of the keyboard to Cable. Plug the cable straight into the PC, not into a hub.",
    "Open launcher.keychron.com in Chrome, Edge, Vivaldi or another browser based on Chromium. Firefox can't do it. Click Connect and choose your keyboard.",
    "Click Firmware Update on the left. Check that it names your keyboard and a newer version, then go on with Next.",
    "Pull the cable out. Hold Esc, plug the cable back in while you hold it, then let go. The keyboard stays dark and doesn't type: that is right.",
    "Click Match Device and choose the entry that starts with STM32, WB or DFU in FS Mode.",
    "Click Flash Firmware and wait until it says it is done. Until then: don't touch the cable, don't close the browser, don't let the PC sleep.",
    "Pull the cable out and plug it in again. Look at your keys here. If they are gone: More, Load from a file, then Save.",
];
const DFU_RULE: &str = r#"sudo mkdir -p /run/udev/rules.d && echo 'SUBSYSTEM=="usb", ATTRS{idVendor}=="0483", ATTRS{idProduct}=="df11", TAG+="uaccess"' | sudo tee /run/udev/rules.d/71-rig-hub-dfu.rules && sudo udevadm control --reload-rules"#;

#[derive(Clone, Copy, PartialEq)]
enum Hold {
    Mod(u8),
    Layer(u8),
}

/// The buttons that ask "are you sure".
#[derive(Clone, Copy, PartialEq)]
enum Big {
    Factory,
    Before,
}

impl Default for Panel {
    fn default() -> Self {
        Self {
            asked: false,
            tab: Tab::Keys,
            layer: None,
            target: None,
            group: 0,
            search: String::new(),
            tap: 0x39,
            hold: Hold::Mod(1),
            mods: 1,
            brush: [0, 255, 255],
            zone: 1,
            slot: 0,
            recording: None,
            had: 0,
            pauses: false,
            text: String::new(),
            held: HashSet::new(),
            seen: HashSet::new(),
            undo: Vec::new(),
            loaded: std::sync::mpsc::channel(),
            asked_switch: None,
            last_edit: None,
            sure: None,
            warn: false,
            guide: None,
            looked_up: None,
        }
    }
}

/// What an edit needs besides the panel itself.
struct Env<'a> {
    p: &'a Palette,
    live: &'a mut Live,
    tx: &'a Sender<Cmd>,
}

impl Panel {
    fn edit(&mut self, e: &mut Env, what: &'static str, f: impl FnOnce(&mut Config)) {
        let before = e.live.cfg.clone();
        f(&mut e.live.cfg);
        if e.live.cfg == before {
            return;
        }
        let lights = !e.live.cfg.same_lights(&before);
        let same = self.last_edit.is_some_and(|(w, at)| w == what && !what.is_empty() && at.elapsed() < Duration::from_secs(1));
        if !same {
            self.undo.push(before);
            if self.undo.len() > 50 {
                self.undo.remove(0);
            }
        }
        self.last_edit = Some((what, Instant::now()));
        if lights {
            let _ = e.tx.send(Cmd::Preview);
        }
    }

    pub fn unsaved(&self, st: &State) -> bool {
        st.keychron.ok().is_some_and(Live::unsaved)
    }

    /// The Save bar and its warning, below everything else on the page.
    pub fn bar(&mut self, ui: &mut Ui, p: &Palette, st: &mut State, tx: &Sender<Cmd>) {
        let busy = st.busy.is_some();
        let Dev::Ok(live) = &mut st.keychron else { return };
        if !live.unsaved() {
            self.warn = false;
            return;
        }
        let problem = live.cfg.fits(&live.saved, live.macro_space).err().map(|e| e.to_string());
        let lost = lost(live);
        let preview = !live.cfg.same_lights(&live.saved);
        let text = match (live.macros_off, preview) {
            (true, _) => "Saving the macros broke off, so none of them works. Check each one in the Macros tab, then save again.",
            (_, true) => "Not saved yet. The lights are a preview.",
            _ => "Not saved yet",
        };
        let recording = self.recording.is_some();
        match save_bar(ui, p, text, problem.as_deref().or(recording.then_some("Stop the recording first.")), busy) {
            Bar::Nothing => {}
            Bar::Save if lost.is_empty() => {
                let _ = tx.send(Cmd::Save);
            }
            Bar::Save => self.warn = true,
            Bar::Discard => {
                live.cfg = live.saved.clone();
                self.undo.clear();
                self.recording = None;
                if preview {
                    let _ = tx.send(Cmd::Preview);
                }
            }
        }
        if !self.warn {
            return;
        }
        modal(ui.ctx(), p, "keychron-sure", "Are you sure?", |ui| {
            for (layer, keys) in &lost {
                ui.label(RichText::new(format!("⚠  No key does this any more on {layer}: {}", keys.join(", "))).color(p.warn));
            }
            ui.add_space(4.0);
            ui.label("You may need these to log in or to use your PC. If it goes wrong, use the mouse: More › All keys as from the factory.");
            ui.add_space(8.0);
            ui.horizontal(|ui| {
                if ui.button("Don't save").clicked() {
                    self.warn = false;
                }
                if ui.button("Save anyway").clicked() {
                    self.warn = false;
                    let _ = tx.send(Cmd::Save);
                }
            });
        });
    }

    pub fn show(&mut self, ui: &mut Ui, p: &Palette, st: &mut State, shared: &Shared, tx: &Sender<Cmd>, ctx: &workers::Context) {
        if !self.asked {
            self.asked = true;
            let _ = tx.send(Cmd::Load);
        }
        for old in self.loaded.1.try_iter() {
            self.undo.push(old);
            self.recording = None;
            self.last_edit = None;
        }
        // not while another window has the focus: a password typed there is not for a macro. It may
        // have come and gone between two frames
        let here = ui.input(|i| i.focused && !i.events.iter().any(|e| matches!(e, Event::WindowFocused(_))));
        let watch = (self.tab == Tab::Test || (self.tab == Tab::Macros && self.recording.is_some())) && here;
        // also while the keyboard is gone: it is, in the middle of an update
        self.guide(ui.ctx(), p, st.keychron.ok(), shared, ctx);
        let keychrons: Vec<_> = st.keyboards.ok().into_iter().flatten().filter(|k| k.name.to_lowercase().contains("keychron")).collect();
        let keychron_seen = !keychrons.is_empty();
        // on the cable and still not ours. A V6 Max that was just plugged in takes a moment
        let other_model = keychrons.iter().any(|k| k.connected && k.link == "USB" && !k.name.contains("V6 Max"));
        let State { keychron, kc_watch, kc_events, kc_firmware, .. } = st;
        let live = match keychron {
            Dev::Ok(live) => live,
            Dev::Loading => return,
            Dev::Missing(why) => {
                // steps back belong to the keyboard that is gone
                self.undo.clear();
                self.recording = None;
                if !why.is_empty() {
                    card(ui, p, "Keychron", |ui| ui.label(RichText::new(why.as_str()).color(p.sub)));
                } else if other_model {
                    card(ui, p, "Keychron", |ui| {
                        ui.label(RichText::new("Rig Hub can't change this Keychron yet").font(bold(15.0)));
                        ui.label(RichText::new("Supported so far: V6 Max (ANSI, with knob).").color(p.sub));
                    });
                } else if keychron_seen {
                    card(ui, p, "Keychron", |ui| {
                        ui.label(RichText::new("🔌  Plug the keyboard in with its USB cable to change it").font(bold(15.0)).color(p.warn));
                        ui.label(RichText::new(CABLE).color(p.sub));
                        ui.label(RichText::new("Set the switch on its back to Cable. Supported so far: V6 Max (ANSI, with knob).").color(p.sub));
                    });
                }
                return;
            }
        };
        // the daily check can be from before the keyboard was plugged in or updated
        if self.looked_up.as_ref() != Some(&live.firmware) {
            self.looked_up = Some(live.firmware.clone());
            if kc_firmware.as_ref().map(|f| f.have) != via::version(&live.firmware) {
                look_up(shared, ctx);
            }
        }
        // not during the guide: the launcher talks to the keyboard then
        if self.guide.is_none() && self.asked_switch.is_none_or(|t| t.elapsed() >= Duration::from_secs(2)) {
            self.asked_switch = Some(Instant::now());
            let _ = tx.send(Cmd::Watch);
        }
        ui.ctx().request_repaint_after(Duration::from_secs(2));
        let mut events = std::mem::take(kc_events);
        if !watch {
            events.clear();
            self.held.clear();
            *kc_watch = None; // the worker stops now, not in a second
        }
        if watch {
            if kc_watch.is_none_or(|t| t.elapsed() > Duration::from_millis(900)) {
                let _ = tx.send(Cmd::Watch);
                events.clear(); // from before, nobody was looking
                self.held.clear();
                // coming back to a recording: the time away is not a pause
                if let Some((_, last)) = &mut self.recording {
                    *last = None;
                }
            }
            *kc_watch = Some(Instant::now());
            ui.ctx().request_repaint_after(Duration::from_millis(200));
            // the keys are being looked at, so they must not press buttons here
            ui.ctx().memory_mut(|m| {
                if let Some(id) = m.focused() {
                    m.surrender_focus(id);
                }
            });
            ui.input_mut(|i| i.events.retain(|e| !matches!(e, Event::Key { .. } | Event::Text(_))));
        }
        for (_, key, down) in &events {
            if *down {
                self.held.insert(*key);
                self.seen.insert(*key);
            } else {
                self.held.remove(key);
            }
        }

        // leaving ends a recording: the keys of Alt+Tab would stay down in it
        // so does the sidebar's firmware note, which opens another tab
        let mut stop = !here || (self.recording.is_some() && self.tab != Tab::Macros);
        card(ui, p, "", |ui| {
            ui.horizontal_wrapped(|ui| {
                ui.label(RichText::new(&live.board.name).font(bold(17.0)));
                ui.label(RichText::new(format!("connected  ·  firmware {}", live.firmware)).color(p.sub));
                if let Some(v) = kc_firmware.as_ref().and_then(|f| f.newer())
                    && ui.small_button(RichText::new(format!("⬆  {v} is out")).color(p.accent)).clicked()
                {
                    self.tab = Tab::More;
                    stop = true;
                }
            });
            ui.label(RichText::new(format!("🔌  {CABLE}")).small().color(p.sub));
            ui.add_space(4.0);
            ui.horizontal_wrapped(|ui| {
                for (tab, name) in [(Tab::Keys, "Keys"), (Tab::Lights, "Lights"), (Tab::Macros, "Macros"), (Tab::Test, "Key test"), (Tab::More, "More")] {
                    if choice(ui, p, self.tab == tab, name) {
                        self.tab = tab;
                        self.sure = None;
                        self.seen.clear();
                        stop = true;
                    }
                }
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui.add_enabled(!self.undo.is_empty(), egui::Button::new("Undo")).on_hover_text("Take back the last change").clicked()
                        && let Some(old) = self.undo.pop()
                    {
                        let lights = !live.cfg.same_lights(&old);
                        live.cfg = old;
                        self.recording = None;
                        self.last_edit = None;
                        if lights {
                            let _ = tx.send(Cmd::Preview);
                        }
                    }
                });
            });
            ui.add_space(8.0);
            let mut e = Env { p, live, tx };
            if stop {
                self.stop(&mut e, !here);
            }
            match self.tab {
                Tab::Keys => self.keys(ui, &mut e),
                Tab::Lights => self.lights(ui, &mut e),
                Tab::Macros => self.macros(ui, &mut e, &events),
                Tab::Test => self.test(ui, &e),
                Tab::More => self.more(ui, &mut e, kc_firmware.as_ref(), shared, ctx),
            }
        });
    }

    // ---------------------------------------------------------------- keys

    fn keys(&mut self, ui: &mut Ui, e: &mut Env) {
        let p = e.p;
        let n = e.live.cfg.layers.len();
        let base = e.live.base.map(usize::from).filter(|b| *b < n);
        let layer = self.layer.filter(|l| *l < n).unwrap_or(base.unwrap_or(0));
        ui.horizontal_wrapped(|ui| {
            for l in 0..n {
                if choice(ui, p, l == layer, &layer_name(l, n)) {
                    self.layer = Some(l);
                }
            }
            if let Some(b) = base {
                ui.label(RichText::new(format!("The switch on the keyboard is on {}.", layer_name(b, n))).small().color(p.sub));
            }
        });
        ui.add_space(6.0);
        let touch = picture(ui, p, e.live, |key| {
            let code = e.live.cfg.layers[layer][key];
            let (shown, fg) = match code {
                kc::PASS => (shows_through(&e.live.cfg.layers, layer, key), p.sub.gamma_multiply(0.6)),
                _ => (code, p.text),
            };
            let fg = if code == e.live.saved.layers[layer][key] { fg } else { p.accent };
            Look {
                text: cap(shown),
                tip: if code == kc::PASS { format!("{} (same as the layer below)", describe(shown)) } else { describe(code) },
                fill: p.surface2,
                fg,
                outline: (self.target == Some(Target::Key(key))).then_some(p.accent),
            }
        });
        if let Some(t) = touch.filter(|t| t.clicked) {
            self.target = Some(Target::Key(t.key));
        }
        if let Some([left, right]) = e.live.cfg.knobs.get(layer).copied() {
            ui.add_space(4.0);
            ui.horizontal_wrapped(|ui| {
                ui.label(RichText::new("Knob").color(p.sub));
                for (side, name, code) in [(false, "Turn left", left), (true, "Turn right", right)] {
                    if choice(ui, p, self.target == Some(Target::Knob(side)), &format!("{name}: {}", describe(code))) {
                        self.target = Some(Target::Knob(side));
                    }
                }
            });
        }
        ui.add_space(8.0);
        let Some(target) = self.target else {
            ui.label(RichText::new("Click a key in the picture, then pick what it should do.").color(p.sub));
            return;
        };
        let (name, now) = match target {
            Target::Key(k) => (place_name(e.live, k), e.live.cfg.layers[layer][k]),
            Target::Knob(right) => (if right { "Knob, turned right" } else { "Knob, turned left" }.into(), e.live.cfg.knobs[layer][usize::from(right)]),
        };
        ui.horizontal_wrapped(|ui| {
            ui.label(RichText::new(name).font(bold(15.0)));
            ui.label(RichText::new(format!("on {}:", layer_name(layer, n))).color(p.sub));
            ui.label(describe(now));
        });
        ui.add_space(4.0);
        if let Some(code) = self.picker(ui, p, now, n, e.live.cfg.macros.len())
            && !kc::dangerous(code)
        {
            self.edit(e, "", |c| match target {
                Target::Key(k) => c.layers[layer][k] = code,
                Target::Knob(right) => c.knobs[layer][usize::from(right)] = code,
            });
        }
    }

    /// The list of things a key can do. Returns the picked code.
    fn picker(&mut self, ui: &mut Ui, p: &Palette, now: u16, layers: usize, macros: usize) -> Option<u16> {
        let mut out = None;
        ui.horizontal_wrapped(|ui| {
            for (i, name) in ["Keys", "Media", "Mouse", "Macros", "Layers", "Lights", "Keychron", "Two jobs", "Shortcut"].iter().enumerate() {
                if choice(ui, p, self.search.is_empty() && self.group == i, name) {
                    self.group = i;
                    self.search.clear();
                }
            }
            ui.add(egui::TextEdit::singleline(&mut self.search).hint_text("Search").desired_width(120.0));
        });
        ui.add_space(6.0);
        let mut offer = |ui: &mut Ui, list: &[Entry]| {
            ui.horizontal_wrapped(|ui| {
                for (code, cap, what) in list {
                    if key_button(ui, p, *code == now, cap, what) {
                        out = Some(*code);
                    }
                }
            });
            ui.add_space(4.0);
        };
        let all: [&[&[Entry]]; 7] = [
            &[kc::LETTERS, kc::CONTROL, kc::FUNCTION, kc::NUMPAD],
            &[kc::MEDIA, kc::SYSTEM],
            &[kc::MOUSE],
            &[],
            &[],
            &[kc::LIGHTS],
            &[kc::KEYCHRON, kc::SPECIAL],
        ];
        if !self.search.is_empty() {
            let q = self.search.to_lowercase();
            let hits: Vec<Entry> =
                all.iter().flat_map(|g| g.iter()).flat_map(|l| l.iter()).filter(|e| e.1.to_lowercase().contains(&q) || e.2.to_lowercase().contains(&q)).copied().collect();
            if hits.is_empty() {
                ui.label(RichText::new("Nothing found.").color(p.sub));
            }
            offer(ui, &hits);
            return out;
        }
        if self.group == 0 {
            offer(ui, &[(kc::NONE, "Nothing", "The key does nothing"), (kc::PASS, "As below", "Same as the layer below")]);
        }
        for list in all.get(self.group).copied().unwrap_or_default() {
            offer(ui, list);
        }
        match self.group {
            3 => {
                ui.horizontal_wrapped(|ui| {
                    for i in 0..macros {
                        let code = kc::macro_key(i);
                        if key_button(ui, p, code == now, &cap(code), &describe(code)) {
                            out = Some(code);
                        }
                    }
                });
                ui.label(RichText::new("Make the macro itself in the Macros tab.").small().color(p.sub));
            }
            4 => {
                egui::Grid::new("kc-layers").num_columns(layers + 1).spacing([8.0, 6.0]).show(ui, |ui| {
                    for (first, _, what) in kc::LAYER_KEYS {
                        ui.label(RichText::new(what).color(p.sub));
                        for l in 0..layers {
                            let code = first + l as u16;
                            if key_button(ui, p, code == now, &cap(code), &format!("{}, {what}", layer_name(l, layers))) {
                                out = Some(code);
                            }
                        }
                        ui.end_row();
                    }
                });
            }
            7 => {
                ui.label(RichText::new("One job when you tap the key, another while you hold it.").color(p.sub));
                ui.horizontal_wrapped(|ui| {
                    ui.label("Tap:");
                    basic_key(ui, "kc-tap", &mut self.tap);
                    ui.label("Hold:");
                    let name = |h: Hold| match h {
                        Hold::Mod(m) => kc::MODS.iter().find(|x| x.0 == m).map_or(String::new(), |x| x.1.into()),
                        Hold::Layer(l) => layer_name(l.into(), layers),
                    };
                    egui::ComboBox::from_id_salt("kc-hold").selected_text(name(self.hold)).show_ui(ui, |ui| {
                        let holds = kc::MODS.iter().map(|m| Hold::Mod(m.0)).chain((0..layers.min(16) as u8).map(Hold::Layer));
                        for h in holds {
                            ui.selectable_value(&mut self.hold, h, name(h));
                        }
                    });
                    if ui.button("Use this").clicked() {
                        out = Some(match self.hold {
                            Hold::Mod(m) => kc::mod_tap(m, self.tap),
                            Hold::Layer(l) => kc::layer_tap(l, self.tap),
                        });
                    }
                });
            }
            8 => {
                ui.label(RichText::new("One key that presses a shortcut, like Ctrl+Shift+Esc.").color(p.sub));
                ui.horizontal_wrapped(|ui| {
                    for (bit, name) in kc::MODS {
                        if choice(ui, p, self.mods & bit != 0, name) {
                            self.mods ^= bit;
                        }
                    }
                    ui.label("+");
                    basic_key(ui, "kc-combo", &mut self.tap);
                    if ui.add_enabled(self.mods != 0, egui::Button::new("Use this")).clicked() {
                        out = Some(kc::combo(self.mods, self.tap));
                    }
                });
            }
            _ => {}
        }
        out
    }

    // -------------------------------------------------------------- lights

    fn lights(&mut self, ui: &mut Ui, e: &mut Env) {
        let p = e.p;
        let l = e.live.cfg.light;
        egui::Grid::new("kc-light").num_columns(2).spacing([24.0, 10.0]).show(ui, |ui| {
            ui.label("Effect");
            let last = if e.live.cfg.paint.is_some() { via::ZONES } else { via::PAINTED - 1 };
            if let Some(n) = effect_box(ui, "kc-effect", l.effect, last) {
                self.edit(e, "effect", |c| c.light.effect = n);
            }
            ui.end_row();
            // the keyboard ignores it while the lights are off
            if l.effect != 0 {
                ui.label("Brightness");
                if let Some(v) = live_slider(ui, "kc-bright", percent(l.brightness), 0..=100, |v| format!("{v}%")) {
                    self.edit(e, "brightness", |c| c.light.brightness = byte(v));
                }
                ui.end_row();
            }
            if l.effect > 1 && l.effect != via::ZONES {
                ui.label("Speed");
                if let Some(v) = live_slider(ui, "kc-speed", percent(l.speed), 0..=100, |v| format!("{v}%")) {
                    self.edit(e, "speed", |c| c.light.speed = byte(v));
                }
                ui.end_row();
            }
            if uses_color(l.effect) {
                ui.label("Color");
                ui.horizontal(|ui| {
                    let picked = color_button(ui, [l.hue, l.sat, 255]).or_else(|| swatches(ui, p));
                    if let Some([h, s, _]) = picked {
                        self.edit(e, "color", |c| (c.light.hue, c.light.sat) = (h, s));
                    }
                });
                ui.end_row();
            }
        });
        match l.effect {
            via::PAINTED => self.painted(ui, e),
            via::ZONES => self.zones(ui, e),
            _ => {}
        }
        if let Some(locks) = e.live.cfg.locks {
            ui.add_space(10.0);
            ui.label(RichText::new("Num Lock and Caps Lock lights").font(bold(13.5)));
            ui.horizontal_wrapped(|ui| {
                for (bit, name) in [(1, "Num Lock"), (2, "Caps Lock")] {
                    let mut on = locks.off & bit == 0;
                    if toggle(ui, p, &mut on, name, "") {
                        self.edit(e, "", |c| {
                            if let Some(l) = &mut c.locks {
                                l.off ^= bit;
                            }
                        });
                    }
                    ui.add_space(12.0);
                }
                ui.label("Color");
                if let Some([h, s, v]) = color_button(ui, locks.color) {
                    // the firmware raises anything darker than 128 to 128
                    self.edit(e, "locks", |c| {
                        if let Some(l) = &mut c.locks {
                            l.color = [h, s, v.max(128)];
                        }
                    });
                }
            });
        }
    }

    fn painted(&mut self, ui: &mut Ui, e: &mut Env) {
        let p = e.p;
        let Some(paint) = e.live.cfg.paint.clone() else { return };
        ui.add_space(8.0);
        ui.horizontal_wrapped(|ui| {
            ui.label("Paint with");
            if let Some(c) = color_button(ui, self.brush).or_else(|| swatches(ui, p)) {
                self.brush = c;
            }
            let brush = self.brush;
            if ui.button("Paint every key").clicked() {
                self.edit(e, "", |c| c.paint.iter_mut().for_each(|p| p.colors.fill(brush)));
            }
        });
        ui.horizontal(|ui| {
            ui.label("The colors");
            let kind = usize::from(paint.kind);
            egui::ComboBox::from_id_salt("kc-paint").width(180.0).selected_text(*PAINT_KINDS.get(kind).unwrap_or(&"Unknown")).show_ui(ui, |ui| {
                for (i, name) in PAINT_KINDS.iter().enumerate() {
                    if ui.selectable_label(i == kind, *name).clicked() {
                        self.edit(e, "", |c| c.paint.iter_mut().for_each(|p| p.kind = i as u8));
                    }
                }
            });
        });
        ui.add_space(6.0);
        let touch = picture(ui, p, e.live, |key| {
            let fill = e.live.leds[key].map_or(p.surface2, |led| to_color(paint.colors[usize::from(led)]));
            Look { text: key_cap(e.live, key), tip: place_name(e.live, key), fill, fg: theme::on(fill), outline: None }
        });
        if let Some(led) = touch.filter(|t| t.held || t.clicked).and_then(|t| e.live.leds[t.key]) {
            let brush = self.brush;
            self.edit(e, "paint", |c| c.paint.iter_mut().for_each(|p| p.colors[usize::from(led)] = brush));
        }
        ui.label(RichText::new("Pick a color, then click keys or drag over them.").small().color(p.sub));
    }

    fn zones(&mut self, ui: &mut Ui, e: &mut Env) {
        let p = e.p;
        let Some(paint) = e.live.cfg.paint.clone() else { return };
        if paint.effects.is_empty() {
            return;
        }
        let fills = [p.surface2, p.accent, p.good, p.warn];
        let fill = |z: u8| fills[usize::from(z) % fills.len()];
        self.zone = self.zone.min(paint.effects.len() as u8 - 1);
        ui.add_space(8.0);
        ui.horizontal_wrapped(|ui| {
            for z in 0..paint.effects.len() as u8 {
                if choice(ui, p, self.zone == z, &format!("Zone {}", z + 1)) {
                    self.zone = z;
                }
            }
            ui.label(RichText::new("Click keys or drag over them to put them in this zone.").small().color(p.sub));
        });
        let touch = picture(ui, p, e.live, |key| {
            let fill = e.live.leds[key].map_or(p.surface, |led| fill(paint.zones[usize::from(led)]));
            Look { text: key_cap(e.live, key), tip: place_name(e.live, key), fill, fg: theme::on(fill), outline: None }
        });
        let zone = self.zone;
        if let Some(led) = touch.filter(|t| t.held || t.clicked).and_then(|t| e.live.leds[t.key]) {
            self.edit(e, "zone", |c| c.paint.iter_mut().for_each(|p| p.zones[usize::from(led)] = zone));
        }
        ui.add_space(6.0);
        ui.label(RichText::new(format!("Zone {} goes through these, one after the other:", zone + 1)).color(p.sub));
        egui::Grid::new("kc-zone").num_columns(4).spacing([12.0, 6.0]).show(ui, |ui| {
            for (i, now) in paint.effects[usize::from(zone)].iter().enumerate() {
                let mut new = *now;
                if let Some(n) = effect_box(ui, &format!("kc-zone{zone}-{i}"), now.effect, via::PAINTED) {
                    // an empty slot has no time and no color yet
                    new = if now.effect == 0 { Effect { effect: n, hue: 0, sat: 255, speed: 127, ms: 5000 } } else { Effect { effect: n, ..*now } };
                    if n == 0 {
                        new = Effect::default();
                    }
                }
                if now.effect != 0 {
                    ui.horizontal(|ui| {
                        let mut s = new.ms as f32 / 1000.0;
                        if ui.add(egui::DragValue::new(&mut s).range(0.5..=3600.0).speed(0.1).max_decimals(1).suffix(" s").update_while_editing(false)).changed() {
                            new.ms = (s * 1000.0).round() as u32;
                        }
                        ui.label(RichText::new("long").color(p.sub));
                    });
                    ui.horizontal(|ui| {
                        let mut speed = percent(new.speed);
                        if ui.add(egui::DragValue::new(&mut speed).range(0..=100).suffix("%").update_while_editing(false)).changed() {
                            new.speed = byte(speed);
                        }
                        ui.label(RichText::new("speed").color(p.sub));
                    });
                    if uses_color(now.effect)
                        && let Some([h, s, _]) = color_button(ui, [now.hue, now.sat, 255])
                    {
                        (new.hue, new.sat) = (h, s);
                    }
                }
                ui.end_row();
                if new != *now {
                    self.edit(e, "zone effect", |c| c.paint.iter_mut().for_each(|p| p.effects[usize::from(zone)][i] = new));
                }
            }
        });
    }

    // -------------------------------------------------------------- macros

    fn macros(&mut self, ui: &mut Ui, e: &mut Env, events: &[(Instant, usize, bool)]) {
        let p = e.p;
        let count = e.live.cfg.macros.len();
        if count == 0 {
            ui.label(RichText::new("This keyboard has no macros.").color(p.sub));
            return;
        }
        ui.label(RichText::new("A macro types text or presses keys for you. It lives in the keyboard, so it works on every computer.").color(p.sub));
        ui.add_space(6.0);
        ui.horizontal_wrapped(|ui| {
            for (i, m) in e.live.cfg.macros.iter().enumerate() {
                let name = format!("M{}{}", i + 1, if m.is_empty() { "" } else { " •" });
                if choice(ui, p, self.slot == i, &name) {
                    self.slot = i;
                }
            }
        });
        let slot = self.slot.min(count - 1);
        ui.add_space(8.0);

        if self.recording.is_some_and(|r| r.0 != slot) {
            self.stop(e, false);
        }
        let Some(mut steps) = via::parse_macro(&e.live.cfg.macros[slot]) else {
            ui.label("Another program made this macro in a way Rig Hub can't show.");
            if ui.button("Delete it").clicked() {
                self.edit(e, "", |c| c.macros[slot].clear());
            }
            return;
        };
        if let Some((_, last)) = &mut self.recording {
            record(&mut steps, last, events, self.pauses, |key| base_code(e.live, key));
        }
        let mut gone = None;
        for (i, s) in steps.iter_mut().enumerate() {
            // wrapped, so all of a long text can be seen: it may come from somebody else's file
            ui.horizontal_wrapped(|ui| {
                if ui.small_button("🗑").on_hover_text("Remove this step").clicked() {
                    gone = Some(i);
                }
                match s {
                    Step::Tap(k) => ui.label(format!("Tap {}", describe((*k).into()))),
                    Step::Down(k) => ui.label(format!("Press {} and hold", describe((*k).into()))),
                    Step::Up(k) => ui.label(format!("Let go of {}", describe((*k).into()))),
                    Step::Wait(ms) => {
                        ui.label("Wait");
                        ui.add(egui::DragValue::new(ms).range(1..=via::MAX_WAIT).suffix(" ms"))
                    }
                    Step::Text(t) => {
                        ui.label("Type");
                        ui.label(RichText::new(shown(t)).monospace())
                    }
                };
            });
        }
        if let Some(i) = gone {
            steps.remove(i);
            if i < self.had {
                self.had -= 1;
            }
        }
        if steps.is_empty() {
            ui.label(RichText::new("Empty. Record some keys, or add text.").color(p.sub));
        }
        ui.add_space(6.0);
        ui.horizontal_wrapped(|ui| {
            if self.recording.is_some() {
                pill(ui, "Recording: press keys on the Keychron", p.bad, theme::on(p.bad));
                if ui.button("Stop").clicked() {
                    self.recording = None;
                    close_keys(&mut steps);
                }
                return;
            }
            if ui.button("Record keys").clicked() {
                self.recording = Some((slot, None));
                self.had = steps.len();
            }
            ui.checkbox(&mut self.pauses, "with pauses");
            if ui.button("Add a pause").clicked() {
                steps.push(Step::Wait(100));
            }
            ui.add(egui::TextEdit::singleline(&mut self.text).hint_text("Text to type").desired_width(200.0));
            let ok = !self.text.is_empty() && self.text.chars().all(via::typable);
            if ui.add_enabled(ok, egui::Button::new("Add text")).on_disabled_hover_text("Only plain English letters, numbers and signs: the keyboard can't type others.").clicked() {
                steps.push(Step::Text(std::mem::take(&mut self.text)));
            }
        });

        self.edit(e, "macro", |c| c.macros[slot] = via::encode_macro(&steps));
        let used = via::macro_bytes(&e.live.cfg.macros);
        ui.add_space(6.0);
        ui.label(RichText::new(format!("{used} of {} bytes used by all macros", e.live.macro_space)).small().color(if used <= e.live.macro_space { p.sub } else { p.bad }));
        ui.label(RichText::new(format!("To use it: Keys tab, click a key, then Macros, then M{}.", slot + 1)).small().color(p.sub));
    }

    /// End a recording. A macro that never lets go of a key would leave it stuck down.
    fn stop(&mut self, e: &mut Env, left: bool) {
        let Some((slot, _)) = self.recording.take() else { return };
        if let Some(mut steps) = e.live.cfg.macros.get(slot).and_then(|m| via::parse_macro(m)) {
            if left {
                cut_open(&mut steps, self.had);
            }
            close_keys(&mut steps);
            self.edit(e, "macro", |c| c.macros[slot] = via::encode_macro(&steps));
        }
    }

    // ---------------------------------------------------------------- test

    fn test(&mut self, ui: &mut Ui, e: &Env) {
        let p = e.p;
        ui.horizontal_wrapped(|ui| {
            ui.label(RichText::new("Press every key. Purple is down now, green has worked.").color(p.sub));
            ui.label(format!("{} of {}", self.seen.len(), e.live.board.keys.len()));
            if ui.button("Start over").clicked() {
                self.seen.clear();
            }
        });
        ui.add_space(6.0);
        picture(ui, p, e.live, |key| {
            let fill = if self.held.contains(&key) {
                p.accent
            } else if self.seen.contains(&key) {
                p.good
            } else {
                p.surface2
            };
            Look { text: key_cap(e.live, key), tip: place_name(e.live, key), fill, fg: theme::on(fill), outline: None }
        });
        ui.label(RichText::new("The keys still do their normal job in the system, so a shortcut can open something. Turning the knob doesn't show here, pressing it does.").small().color(p.sub));
    }

    // ---------------------------------------------------------------- more

    fn more(&mut self, ui: &mut Ui, e: &mut Env, firmware: Option<&KcFirmware>, shared: &Shared, ctx: &workers::Context) {
        let p = e.p;
        title(ui, "Firmware");
        let (text, color) = match firmware {
            Some(f) if f.newer().is_some() => (format!("Version {} is out. You have {}.", f.newer().unwrap_or_default(), e.live.firmware), p.accent),
            Some(f) if f.check == UpdateCheck::Done => (format!("{} is the newest version.", e.live.firmware), p.good),
            Some(f) if f.check == UpdateCheck::Running => ("Looking for a newer version…".into(), p.sub),
            _ => (format!("You have {}. Couldn't look for a newer one.", e.live.firmware), p.warn),
        };
        ui.label(RichText::new(text).color(color));
        ui.label(RichText::new("Rig Hub looks on Keychron's site once a day. It never installs anything by itself.").small().color(p.sub));
        ui.horizontal_wrapped(|ui| {
            let running = firmware.is_some_and(|f| f.check == UpdateCheck::Running);
            if ui.add_enabled(!running, egui::Button::new("Look again")).clicked() {
                look_up(shared, ctx);
            }
            if ui.button("How to update…").clicked() {
                self.guide = Some(Default::default());
            }
        });

        if let Some(snap) = e.live.cfg.snap.clone() {
            title(ui, "Snap click");
            ui.label(RichText::new("Two keys that fight, like A and D in a shooter. Some games ban this (Counter-Strike 2 does), so check first.").small().color(p.sub));
            egui::Grid::new("kc-snap").num_columns(4).spacing([10.0, 6.0]).show(ui, |ui| {
                for (i, now) in snap.iter().enumerate().filter(|(_, s)| s[0] != 0) {
                    let mut new = *now;
                    basic_key(ui, &format!("kc-snap-a{i}"), &mut new[1]);
                    basic_key(ui, &format!("kc-snap-b{i}"), &mut new[2]);
                    egui::ComboBox::from_id_salt(("kc-snap", i)).width(260.0).selected_text(*SNAP_MODES.get(usize::from(now[0])).unwrap_or(&"Unknown")).show_ui(ui, |ui| {
                        for (m, name) in SNAP_MODES.iter().enumerate().skip(1) {
                            ui.selectable_value(&mut new[0], m as u8, *name);
                        }
                    });
                    if ui.button("Remove").clicked() {
                        new = [0; 3];
                    }
                    ui.end_row();
                    if new != *now {
                        self.edit(e, "", |c| c.snap.iter_mut().for_each(|s| s[i] = new));
                    }
                }
            });
            if let Some(free) = snap.iter().position(|s| s[0] == 0)
                && ui.button("Add a pair (A and D)").clicked()
            {
                self.edit(e, "", |c| c.snap.iter_mut().for_each(|s| s[free] = [2, 0x04, 0x07]));
            }
        }
        if let Some([kind, ms]) = e.live.cfg.debounce {
            title(ui, "Key bounce filter (debounce)");
            ui.label(RichText::new("Stops one press from typing twice. Higher is safer, lower is a little faster.").small().color(p.sub));
            ui.horizontal_wrapped(|ui| {
                let now = usize::from(kind);
                egui::ComboBox::from_id_salt("kc-debounce").width(220.0).selected_text(*DEBOUNCE.get(now).unwrap_or(&"Unknown")).show_ui(ui, |ui| {
                    for (i, name) in DEBOUNCE.iter().enumerate() {
                        if ui.selectable_label(i == now, *name).clicked() {
                            self.edit(e, "", |c| c.debounce = Some([i as u8, ms]));
                        }
                    }
                });
                // 0 switches the filter off in the firmware; "Off" in the list says that
                if let Some(v) = live_slider(ui, "kc-debounce-ms", ms.into(), 1..=50, |v| format!("{v} ms")) {
                    self.edit(e, "", |c| c.debounce = Some([kind, v as u8]));
                }
            });
        }
        if let Some([light, all]) = e.live.cfg.sleep {
            title(ui, "Saving battery without the cable");
            egui::Grid::new("kc-sleep").num_columns(2).spacing([24.0, 8.0]).show(ui, |ui| {
                ui.label("Lights off after");
                if let Some(v) = live_slider(ui, "kc-sleep-light", u32::from(light).div_ceil(60), 1..=60, |v| format!("{v} min")) {
                    self.edit(e, "", |c| c.sleep = Some([v as u16 * 60, all]));
                }
                ui.end_row();
                ui.label("Sleep after");
                if let Some(v) = live_slider(ui, "kc-sleep-all", u32::from(all).div_ceil(60), 1..=720, |v| format!("{v} min")) {
                    self.edit(e, "", |c| c.sleep = Some([light, v as u16 * 60]));
                }
            });
        }

        title(ui, "Copy and reset");
        ui.horizontal_wrapped(|ui| {
            if ui.button("Save to a file…").clicked() {
                export(e.live.cfg.clone(), shared.clone(), ctx.clone());
            }
            if ui.button("Load from a file…").clicked() {
                import(e.tx.clone(), self.loaded.0.clone(), shared.clone(), ctx.clone());
            }
            if ui.button("Read the keyboard again").on_hover_text("After changing something on launcher.keychron.com. Edits you didn't save are gone.").clicked() {
                self.undo.clear();
                let _ = e.tx.send(Cmd::Load);
            }
        });
        ui.horizontal_wrapped(|ui| {
            for (big, name) in [(Big::Before, "As before Rig Hub"), (Big::Factory, "All keys as from the factory")] {
                if ui.button(name).clicked() {
                    self.sure = Some(big);
                }
            }
        });
        if let Some(big) = self.sure {
            ui.horizontal_wrapped(|ui| {
                ui.label(match big {
                    Big::Before => "Loads how Rig Hub first found your keyboard. You still have to press Save.",
                    Big::Factory => "Every key and the knob go back to how Keychron ships them, right now, without Save. Macros and lights stay. Edits you didn't save are gone.",
                });
                if ui.button("Do it").clicked() {
                    self.sure = None;
                    match big {
                        Big::Factory => {
                            self.undo.clear();
                            let _ = e.tx.send(Cmd::ResetKeys);
                        }
                        Big::Before => {
                            let path = workers::keychron_backup(e.live.board.pid);
                            load(path, true, e.tx.clone(), self.loaded.0.clone(), shared.clone(), ctx.clone());
                        }
                    }
                }
                if ui.button("Cancel").clicked() {
                    self.sure = None;
                }
            });
        }
    }

    /// From the note in the sidebar.
    pub fn show_firmware(&mut self) {
        self.tab = Tab::More;
    }

    /// The warnings, and after all of them are ticked how to update the firmware.
    fn guide(&mut self, ctx: &egui::Context, p: &Palette, live: Option<&Live>, shared: &Shared, wctx: &workers::Context) {
        let Some((read, steps)) = &mut self.guide else { return };
        let mut close = false;
        modal(ctx, p, "keychron-firmware", "Updating the keyboard's firmware", |ui| {
            let height = (ui.ctx().content_rect().height() - 220.0).max(120.0);
            egui::ScrollArea::vertical().max_height(height).show(ui, |ui| {
                if !*steps {
                    ui.label(RichText::new("Read and tick every warning first.").color(p.sub));
                    for ((title, text), read) in RISKS.iter().zip(read.iter_mut()) {
                        ui.add_space(6.0);
                        ui.checkbox(read, RichText::new(format!("⚠  {title}")).font(bold(14.0)).color(p.warn));
                        ui.label(*text);
                    }
                    return;
                }
                ui.label(RichText::new("⚠  At your own risk. Read all steps once before you start.").color(p.warn));
                for (i, step) in STEPS.iter().enumerate() {
                    ui.add_space(6.0);
                    ui.label(RichText::new(format!("Step {}", i + 1)).font(bold(13.5)).color(p.accent));
                    ui.label(*step);
                    if i == 0 && ui.add_enabled(live.is_some(), egui::Button::new("Save to a file…")).on_disabled_hover_text("The keyboard is not connected.").clicked() && let Some(live) = live {
                        export(live.cfg.clone(), shared.clone(), wctx.clone());
                    }
                    if i == 2 && ui.button("Open launcher.keychron.com").clicked() {
                        crate::open_url("https://launcher.keychron.com/");
                    }
                }
                ui.add_space(10.0);
                ui.label(RichText::new("If it goes wrong").font(bold(13.5)).color(p.warn));
                ui.label("It broke off, or the keyboard stays dead: start again at step 5. If Esc does nothing, pull off the space bar's cap and hold the small button left of its switch instead of Esc.");
                ui.add_space(4.0);
                ui.label("Match Device shows nothing on Linux: the browser has no permission yet. Unplug the keyboard and plug it in without Esc, so it types again. Run this command in a terminal, then start again at step 5. It lasts until you restart the PC. Or use a Windows PC or a Mac.");
                ui.label(RichText::new(DFU_RULE).monospace().small());
                if ui.small_button("Copy the command").clicked() {
                    ui.ctx().copy_text(DFU_RULE.into());
                }
            });
            ui.add_space(10.0);
            ui.horizontal(|ui| {
                close = ui.button("Close").clicked();
                if !*steps && ui.add_enabled(!read.contains(&false), egui::Button::new("I understand, show me the steps")).on_disabled_hover_text("Tick every warning first.").clicked() {
                    *steps = true;
                }
            });
        });
        if close {
            self.guide = None;
        }
    }
}

/// Curl can take seconds, so on its own thread.
fn look_up(shared: &Shared, ctx: &workers::Context) {
    let (shared, ctx) = (shared.clone(), ctx.clone());
    std::thread::spawn(move || workers::check_firmware(&shared, &ctx));
}

// ------------------------------------------------------------------- files

/// The file dialogs block, so they run on their own thread, never under the State lock.
fn export(cfg: Config, shared: Shared, ctx: workers::Context) {
    std::thread::spawn(move || {
        let Some(path) = rfd::FileDialog::new().set_title("Save the keyboard's settings").set_file_name("keychron.json").add_filter("Keyboard settings", &["json"]).save_file() else {
            return;
        };
        let ok = serde_json::to_vec_pretty(&cfg).is_ok_and(|b| crate::write_atomic(&path, b, true));
        let text = if ok { "The keyboard's settings are saved.".to_string() } else { format!("Couldn't write {}.", path.display()) };
        set_toast(&mut lock_state(&shared), text, !ok);
        ctx.request_repaint();
    });
}

fn import(tx: Sender<Cmd>, undo: Sender<Config>, shared: Shared, ctx: workers::Context) {
    std::thread::spawn(move || {
        let path = rfd::FileDialog::new().set_title("Load keyboard settings").add_filter("Keyboard settings", &["json"]).pick_file();
        if path.is_some() {
            load(path, false, tx, undo, shared, ctx);
        }
    });
}

/// The macros a file would change, by name. One that can't be shown is refused: pressing its key
/// would type something nobody could look at first.
fn new_macros(new: &Config, now: &Config) -> anyhow::Result<Vec<String>> {
    let mut names = Vec::new();
    for (i, m) in new.macros.iter().enumerate().filter(|(i, m)| now.macros.get(*i) != Some(*m)) {
        if via::parse_macro(m).is_none() {
            anyhow::bail!("Macro M{} in this file can't be shown, so the file was not loaded.", i + 1);
        }
        if !m.is_empty() {
            names.push(format!("M{}", i + 1));
        }
    }
    Ok(names)
}

/// Puts a file's settings in the draft. `backup`: it is our own, from before the first edit.
/// Returns what to tell the user, and the settings that were there.
fn take(mut new: Config, live: &mut Live, backup: bool) -> anyhow::Result<(String, Config)> {
    let skipped = backup && new.without_dangerous(&live.cfg);
    new.fits(&live.cfg, live.macro_space)?;
    let macros = if backup { Vec::new() } else { new_macros(&new, &live.saved)? };
    let text = if skipped {
        "Loaded, except keys that would erase the keyboard. Look it over, then press Save.".into()
    } else if macros.is_empty() {
        "Loaded. Look it over, then press Save.".into()
    } else {
        format!("Loaded. Check what these macros type before you save: {}", macros.join(", "))
    };
    Ok((text, std::mem::replace(&mut live.cfg, new)))
}

fn load(path: Option<std::path::PathBuf>, backup: bool, tx: Sender<Cmd>, undo: Sender<Config>, shared: Shared, ctx: workers::Context) {
    std::thread::spawn(move || {
        let read = || -> anyhow::Result<Config> {
            let path = path.ok_or_else(|| anyhow::anyhow!("There is no config folder."))?;
            serde_json::from_slice(&std::fs::read(path)?).map_err(|_| anyhow::anyhow!("This isn't a keyboard file from Rig Hub."))
        };
        let new = read();
        let mut st = lock_state(&shared);
        let r = new.and_then(|new| match &mut st.keychron {
            Dev::Ok(live) => take(new, live, backup),
            _ => Err(anyhow::anyhow!("The keyboard is not connected; nothing was changed.")),
        });
        match r {
            Ok((text, old)) => {
                let _ = undo.send(old);
                let _ = tx.send(Cmd::Preview);
                set_toast(&mut st, text, false);
            }
            Err(e) => set_toast(&mut st, format!("{e:#}"), true),
        }
        drop(st);
        ctx.request_repaint();
    });
}

// --------------------------------------------------------------- recording

/// Turn key presses into steps. `last` is when the key before moved.
fn record(steps: &mut Vec<Step>, last: &mut Option<Instant>, events: &[(Instant, usize, bool)], pauses: bool, code: impl Fn(usize) -> Option<u8>) {
    for (at, key, down) in events {
        let Some(k) = code(*key) else { continue };
        // a key that was already down when the recording started
        if !*down && !open_keys(steps).contains(&k) {
            continue;
        }
        if let Some(before) = last.replace(*at).filter(|_| pauses) {
            let ms = at.saturating_duration_since(before).as_millis().min(via::MAX_WAIT.into()) as u16;
            if ms > 0 {
                steps.push(Step::Wait(ms));
            }
        }
        if *down {
            steps.push(Step::Down(k));
        } else if steps.last() == Some(&Step::Down(k)) {
            steps.pop();
            steps.push(Step::Tap(k));
        } else {
            steps.push(Step::Up(k));
        }
    }
}

fn open_keys(steps: &[Step]) -> Vec<u8> {
    let mut open = Vec::new();
    for s in steps {
        match s {
            Step::Down(k) => open.push(*k),
            Step::Up(k) => open.retain(|o| o != k),
            _ => {}
        }
    }
    open
}

/// Left the window with Alt+Tab: cut that off again, from the first key that is still down.
/// The first `had` steps were there before the recording and stay.
fn cut_open(steps: &mut Vec<Step>, had: usize) {
    let new = steps.get(had..).unwrap_or_default();
    let first = open_keys(new).iter().filter_map(|k| new.iter().rposition(|s| *s == Step::Down(*k))).min();
    steps.truncate(first.map_or(steps.len(), |i| had + i));
}

/// Let go of every key that is still down at the end.
fn close_keys(steps: &mut Vec<Step>) {
    for k in open_keys(steps).into_iter().rev() {
        steps.push(Step::Up(k));
    }
}

/// The plain key a switch types without Fn. None for layer keys and the like.
fn base_code(live: &Live, key: usize) -> Option<u8> {
    let layers = &live.cfg.layers;
    let code = match *layers.get(usize::from(live.base.unwrap_or(0)))?.get(key)? {
        kc::PASS => layers[0][key],
        code => code,
    };
    plain(code)
}

fn plain(code: u16) -> Option<u8> {
    // Keychron's own codes for Option and Command on the Mac layers
    match code {
        0x7E00 => Some(0xE2),
        0x7E01 => Some(0xE6),
        0x7E02 => Some(0xE3),
        0x7E03 => Some(0xE7),
        _ => u8::try_from(code).ok().filter(|c| *c > 3),
    }
}

/// A macro's text with the invisible parts made visible.
fn shown(text: &str) -> String {
    let mut out = String::new();
    for part in text.split_inclusive(|c| c != ' ') {
        let word = part.trim_start_matches(' ');
        let n = part.len() - word.len();
        if n > 3 {
            out += &format!("[{n} spaces]");
        } else {
            out += &part[..n];
        }
        out += word;
    }
    out.replace('\n', "⏎").replace('\t', "⇥")
}

fn key_cap(live: &Live, key: usize) -> String {
    let layer = live.base.map(usize::from).filter(|b| *b < live.cfg.layers.len()).unwrap_or(0);
    match live.cfg.layers[layer][key] {
        kc::PASS => cap(live.cfg.layers[0][key]),
        code => cap(code),
    }
}

// ---------------------------------------------------------------- controls

fn percent(v: u8) -> u32 {
    (u32::from(v) * 100).div_ceil(255)
}

fn byte(percent: u32) -> u8 {
    (percent.min(100) * 255 / 100) as u8
}

fn title(ui: &mut Ui, text: &str) {
    ui.add_space(12.0);
    ui.label(RichText::new(text).font(bold(13.5)));
}

/// One of several things to choose from.
fn choice(ui: &mut Ui, p: &Palette, on: bool, text: &str) -> bool {
    let (fill, fg) = if on { (p.accent, theme::on(p.accent)) } else { (p.surface2, p.text) };
    ui.add(egui::Button::new(RichText::new(text).color(fg)).fill(fill)).clicked()
}

fn key_button(ui: &mut Ui, p: &Palette, on: bool, cap: &str, what: &str) -> bool {
    let (fill, fg) = if on { (p.accent, theme::on(p.accent)) } else { (p.surface2, p.text) };
    ui.add(egui::Button::new(RichText::new(cap).size(12.5).color(fg)).fill(fill).min_size(vec2(38.0, 30.0))).on_hover_text(what).clicked()
}

/// A list of the plain keys.
fn basic_key(ui: &mut Ui, id: &str, key: &mut u8) {
    egui::ComboBox::from_id_salt(id).width(130.0).height(360.0).selected_text(describe((*key).into())).show_ui(ui, |ui| {
        for (code, _, what) in [kc::LETTERS, kc::CONTROL, kc::FUNCTION, kc::NUMPAD, kc::MEDIA].into_iter().flatten() {
            ui.selectable_value(key, *code as u8, *what);
        }
    });
}

fn effect_box(ui: &mut Ui, id: &str, now: u8, last: u8) -> Option<u8> {
    let mut out = None;
    egui::ComboBox::from_id_salt(id).width(260.0).height(420.0).selected_text(*EFFECTS.get(usize::from(now)).unwrap_or(&"Unknown")).show_ui(ui, |ui| {
        for (i, name) in EFFECTS.iter().enumerate().take(usize::from(last) + 1) {
            if ui.selectable_label(i == usize::from(now), *name).clicked() {
                out = Some(i as u8);
            }
        }
    });
    out.filter(|n| *n != now)
}

fn swatches(ui: &mut Ui, p: &Palette) -> Option<[u8; 3]> {
    let mut out = None;
    for (r, g, b) in SWATCHES {
        let (rect, resp) = ui.allocate_exact_size(vec2(22.0, 22.0), Sense::click());
        let c = Color32::from_rgb(r, g, b);
        ui.painter().rect(rect, 6.0, c, Stroke::new(1.0, p.border), StrokeKind::Inside);
        if resp.on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
            out = Some(from_color(c));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn colors_survive_the_round_trip() {
        for (r, g, b) in SWATCHES {
            let c = Color32::from_rgb(r, g, b);
            let back = to_color(from_color(c));
            for (x, y) in [(c.r(), back.r()), (c.g(), back.g()), (c.b(), back.b())] {
                assert!(x.abs_diff(y) <= 4, "{c:?} came back as {back:?}");
            }
        }
        // the firmware's own yellow and blue
        assert_eq!(to_color([43, 255, 255]), Color32::from_rgb(253, 255, 0));
        assert_eq!(to_color([170, 255, 255]), Color32::from_rgb(0, 4, 255));
        assert_eq!(to_color([9, 0, 100]), Color32::from_rgb(100, 100, 100));
    }

    #[test]
    fn percent_settles() {
        // showing a value and storing it again must not creep
        for v in 0..=255u8 {
            let once = byte(percent(v));
            assert_eq!(byte(percent(once)), once, "{v}");
        }
        assert_eq!((percent(0), percent(1), percent(255), byte(100)), (0, 1, 100, 255));
    }

    #[test]
    fn recording_pairs_presses_and_closes_open_keys() {
        let t = Instant::now();
        let at = |ms: u64| t + Duration::from_millis(ms);
        let code = |k: usize| (k != 9).then_some(k as u8);
        let (mut steps, mut last) = (Vec::new(), None);
        // key 4 was down before the recording, 9 is Fn, then Ctrl+C
        let ev = [(at(0), 4, false), (at(1), 9, true), (at(2), 224, true), (at(50), 6, true), (at(90), 6, false), (at(99), 224, false)];
        record(&mut steps, &mut last, &ev, false, code);
        assert_eq!(steps, [Step::Down(224), Step::Tap(6), Step::Up(224)]);

        let (mut steps, mut last) = (Vec::new(), None);
        record(&mut steps, &mut last, &ev[2..4], true, code);
        assert_eq!(steps, [Step::Down(224), Step::Wait(48), Step::Down(6)]);
        close_keys(&mut steps);
        assert_eq!(steps[3..], [Step::Up(6), Step::Up(224)]);
    }

    #[test]
    fn the_alt_tab_that_left_the_window_is_cut_off() {
        let ab = [Step::Tap(4), Step::Down(225), Step::Tap(5), Step::Up(225)];
        for way_out in [&[][..], &[Step::Down(226)], &[Step::Down(226), Step::Tap(43)], &[Step::Down(226), Step::Down(43)]] {
            let mut steps = [&ab[..], way_out].concat();
            cut_open(&mut steps, 0);
            assert_eq!(steps, ab, "{way_out:?}");
        }
        // a key that was open before the recording stays
        let mut steps = vec![Step::Down(224), Step::Tap(6), Step::Tap(4), Step::Down(226)];
        cut_open(&mut steps, 2);
        assert_eq!(steps, [Step::Down(224), Step::Tap(6), Step::Tap(4)]);
    }

    #[test]
    fn a_recording_knows_the_mac_keys() {
        assert_eq!([0x7E00, 0x7E01, 0x7E02, 0x7E03, 0x04, 0x01, 0x5223].map(plain), [Some(0xE2), Some(0xE6), Some(0xE3), Some(0xE7), Some(4), None, None]);
    }

    /// What a recording holds after another window got the focus. `frame`: one was drawn
    /// while it was away. `late`: back after more than the second the worker keeps reading.
    fn recorded_after_leaving(frame: bool, late: bool) -> (bool, Vec<Step>) {
        let ctx = egui::Context::default();
        crate::setup_fonts(&ctx);
        let st: Shared = Default::default();
        let live = via::tests::a_live_v6();
        let looked_up = Some(live.firmware.clone()); // no internet in a test
        lock_state(&st).keychron = Dev::Ok(live);
        let (tx, _rx) = std::sync::mpsc::channel();
        let mut page = Panel { tab: Tab::Macros, recording: Some((0, None)), looked_up, ..Default::default() };
        let mut draw = |focused: bool, events: Vec<Event>, keys: &[usize]| {
            let mut s = lock_state(&st);
            s.kc_events.extend(keys.iter().flat_map(|k| [(Instant::now(), *k, true), (Instant::now(), *k, false)]));
            let raw = egui::RawInput { focused, events, ..Default::default() };
            let mut out = ctx.run_ui(raw, |ui| page.show(ui, &theme::by_name(""), &mut s, &st, &tx, &workers::Context::default()));
            out.textures_delta.clear();
            (page.recording.is_some(), s.kc_watch.is_some())
        };
        assert_eq!(draw(true, vec![], &[]), (true, true));
        if frame {
            assert_eq!(draw(false, vec![Event::WindowFocused(false)], &[]), (false, false));
        }
        if late {
            lock_state(&st).kc_watch = (!frame).then(|| Instant::now() - Duration::from_secs(5));
        }
        // typed elsewhere, then back
        let back = if frame { vec![Event::WindowFocused(true)] } else { vec![Event::WindowFocused(false), Event::WindowFocused(true)] };
        let (on, _) = draw(true, back, &[30, 31]);
        draw(true, vec![], &[]);
        let macros = lock_state(&st).keychron.ok().unwrap().cfg.macros.clone();
        (on, via::parse_macro(&macros[0]).unwrap())
    }

    #[test]
    fn leaving_the_window_ends_a_recording() {
        for (frame, late) in [(true, false), (true, true), (false, false), (false, true)] {
            assert_eq!(recorded_after_leaving(frame, late), (false, vec![]), "{frame} {late}");
        }
    }

    #[test]
    fn a_file_cant_hide_what_its_macros_type() {
        let c = |m: &[&[u8]]| Config { macros: m.iter().map(|m| m.to_vec()).collect(), ..Default::default() };
        let now = c(&[b"a", b"\x01\x09", b""]);
        assert_eq!(new_macros(&c(&[b"b", b"\x01\x09", b"c"]), &now).unwrap(), ["M1", "M3"]);
        assert!(new_macros(&c(&[b"", b"\x01\x09", b""]), &now).unwrap().is_empty());
        assert!(new_macros(&c(&[b"curl x\n\x01\x09", b"", b""]), &now).unwrap_err().to_string().contains("M1"));
        assert_eq!(shown(&format!("a b{}rm\n  ", " ".repeat(400))), "a b[400 spaces]rm⏎  ");
    }

    #[test]
    fn a_see_through_key_shows_the_key_under_it() {
        let layers = vec![vec![4, 4], vec![kc::PASS; 2], vec![5, kc::PASS], vec![kc::PASS; 2]];
        assert_eq!([shows_through(&layers, 3, 0), shows_through(&layers, 3, 1), shows_through(&layers, 1, 0), shows_through(&layers, 2, 1)], [5, 4, 4, 4]);
    }
}
