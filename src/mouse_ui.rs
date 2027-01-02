//! The Mouse page: the picture with clickable buttons, DPI stages, and the edits that wait for Save.

use crate::diagram::{Diagram, Label};
use crate::mouse::{self, Action, Button, Edits, KEY, MACRO, Mouse};
use crate::theme::{self, Palette, bold};
use crate::workers::{Dev, MouseCmd, State};
use crate::{Bar, button_name, card, dpi_slider_index, header, keys, live_slider, loading, missing, modal, pill, profile_pill, save_bar, use_now_button};
use eframe::egui::{self, RichText, Ui};
use std::sync::mpsc::Sender;
use std::time::{Duration, Instant};

pub(super) fn button_scope(model: &str, path: &str, profile: u32) -> egui::Id {
    egui::Id::unique((model, path, profile))
}

#[derive(Default)]
pub struct Panel {
    /// (model, its picture)
    picture: Option<(String, Option<Diagram>)>,
    /// the button under the pointer, lit up in the picture
    lit: Option<usize>,
    /// (profile, button, target id) waiting for a key press
    recording: Option<(u32, u32, egui::Id)>,
    /// (model, edits that are not on the mouse yet)
    draft: (String, Edits),
    /// "are you sure" is open
    sure: bool,
    /// when the last risky save was sent
    pub risky_sent: Option<Instant>,
}

enum Pick {
    Set(Action),
    Record,
}

/// Everything a button can do, in groups.
fn choices(ui: &mut Ui, p: &Palette, b: &Button, now: &Action, max_button: u32) -> Option<Pick> {
    let mut pick = None;
    let mut group = |ui: &mut Ui, title: &str, actions: &mut dyn Iterator<Item = Action>| {
        let mut actions = actions.peekable();
        if actions.peek().is_none() {
            return;
        }
        ui.add_space(6.0);
        ui.label(RichText::new(title).small().color(p.sub));
        for a in actions {
            if ui.selectable_label(a == *now, a.label()).clicked() {
                pick = Some(Pick::Set(a));
            }
        }
    };
    let all = Action::choices(&b.types, max_button);
    group(ui, "Clicks", &mut all.iter().filter(|a| matches!(a, Action::Button(_))).cloned());
    group(ui, "Wheel, DPI and profiles", &mut all.iter().filter(|a| matches!(a, Action::Special(_))).cloned());
    if b.types.contains(&KEY) {
        group(ui, "Media and modifier keys", &mut keys::uncapturable().map(|k| Action::Key(k.0)));
    }
    group(ui, "Nothing", &mut all.iter().filter(|a| matches!(a, Action::None)).cloned());
    pick
}

/// The list that opens at a button. `clicked` also counts a click on the button in the picture.
fn menu(p: &Palette, at: &egui::Response, clicked: bool, name: &str, b: &Button, now: &Action, max_button: u32) -> Option<Pick> {
    egui::Popup::menu(at)
        .open_memory(clicked.then_some(egui::SetOpenCommand::Toggle))
        .close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside)
        .width(270.0)
        .show(|ui| {
            ui.label(RichText::new(name).font(bold(15.0)));
            if *now == Action::Macro || b.types == [MACRO] {
                ui.label("This button has a macro. Macros can be edited in Piper for now.");
                return None;
            }
            let mut pick = None;
            if b.types.contains(&KEY) && ui.button("⌨  Use a key: press it…").clicked() {
                pick = Some(Pick::Record);
            }
            ui.separator();
            egui::ScrollArea::vertical().max_height(340.0).show(ui, |ui| {
                ui.spacing_mut().item_spacing.y = 1.0;
                pick = choices(ui, p, b, now, max_button).or(pick.take());
            });
            if pick.is_some() {
                ui.close();
            }
            pick
        })
        .and_then(|r| r.inner)
}

/// After a risky save: keep it, or wait and get the old buttons back. Shown on every page, and
/// the worker does the waiting, so it also works when nobody can click or the window is closed.
pub fn trial(ctx: &egui::Context, p: &Palette, st: &State, tx: &Sender<MouseCmd>) {
    let Some(t) = &st.mouse_trial else { return };
    let left = t.until.saturating_duration_since(Instant::now()).as_secs_f32().ceil();
    modal(ctx, p, "mouse-trial", "Does your mouse still work?", |ui| {
        ui.label("Can't click any more? Just wait, your old buttons come back by themselves.");
        ui.add_space(4.0);
        ui.label(RichText::new(if left > 0.0 { format!("Going back in {left} s") } else { "Going back…".into() }).font(bold(20.0)).color(p.accent));
        ui.add_space(8.0);
        ui.horizontal(|ui| {
            if ui.button("It works, keep it").clicked() {
                let _ = tx.send(MouseCmd::Keep);
            }
            if ui.button("Go back now").clicked() {
                let _ = tx.send(MouseCmd::Undo);
            }
        });
    });
    ctx.request_repaint_after(Duration::from_millis(200));
}

impl Panel {
    /// Before the State lock is taken: reading a picture takes a moment.
    pub fn load_picture(&mut self, model: &str) {
        if self.picture.as_ref().is_none_or(|d| d.0 != model) {
            self.picture = Some((model.into(), Diagram::of(model)));
        }
    }

    /// A new window: textures of the old one are gone.
    pub fn new_window(&mut self) {
        self.picture = None;
        self.recording = None;
    }

    pub fn stop_recording(&mut self) {
        self.recording = None;
    }

    pub fn unsaved(&self) -> bool {
        !self.draft.1.is_empty()
    }

    pub fn show(&mut self, ui: &mut Ui, p: &Palette, st: &mut State, tx: &Sender<MouseCmd>) {
        let m = match &mut st.mouse {
            Dev::Ok(m) => m,
            Dev::Loading => return loading(ui, p),
            Dev::Missing(why) => {
                self.recording = None;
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
        if self.draft.0 != m.model {
            self.draft = (m.model.clone(), Edits::default());
            self.recording = None;
            self.sure = false;
        }
        // while a save is on its way, an edit back to the old value is a real edit
        if st.busy.is_none() {
            self.draft.1.prune(m);
        }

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
                    let _ = tx.send(MouseCmd::Activate(m.model.clone(), prof.path.clone(), "Profile"));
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

        let Some(prof) = m.profiles.iter().find(|p| Some(p.index) == selected) else {
            self.recording = None;
            return missing(ui, p, "No active profile", "ratbagd reports no active profile.", &[]);
        };
        card(ui, p, "Buttons", |ui| {
            ui.push_id(button_scope(&m.model, m.path.as_str(), prof.index), |ui| self.buttons(ui, p, &m.model, prof));
        });
        card(ui, p, "DPI stages", |ui| {
            ui.label(RichText::new("Your mouse's DPI buttons step through these.").color(p.sub));
            ui.add_space(4.0);
            for (i, r) in prof.resolutions.iter().enumerate() {
                let active = stage.map_or(r.active, |s| s as u32 == r.index);
                let key = (prof.index, r.index);
                let now = self.draft.1.dpi.get(&key).copied().unwrap_or(r.dpi);
                ui.horizontal_wrapped(|ui| {
                    let (fill, fg) = if active { (p.accent, theme::on(p.accent)) } else { (p.surface2, p.sub) };
                    pill(ui, &format!("{}", i + 1), fill, fg);
                    if r.allowed.len() > 1 {
                        let allowed = mouse::dpi_steps(&r.allowed, r.dpi);
                        let at = dpi_slider_index(&allowed, now) as u32;
                        // Scope both egui’s number box and the pending arrow edit to this stage.
                        let new = ui.push_id((m.model.as_str(), r.path.as_str(), prof.index, r.index), |ui| {
                            live_slider(ui, "dpi", at, 0..=allowed.len() as u32 - 1, |n| format!("{} DPI", allowed[n as usize]))
                        }).inner;
                        if let Some(dpi) = new.map(|n| allowed[n as usize]) {
                            self.draft.1.dpi.insert(key, dpi);
                        }
                    } else {
                        ui.label(format!("{} DPI", r.dpi));
                    }
                    if self.draft.1.dpi.contains_key(&key) {
                        // libratbag refuses a value it doesn't list, so there is no way back to one
                        if r.allowed.contains(&r.dpi) {
                            ui.label(RichText::new(format!("was {}", r.dpi)).small().color(p.accent));
                        } else {
                            ui.label(RichText::new(format!("was {}, only Throw away brings that back", r.dpi)).small().color(p.warn));
                        }
                    }
                    if r.default {
                        ui.label(RichText::new("default").small().color(p.sub));
                    }
                    if !active {
                        // libratbag applies a resolution's active state only when its profile
                        // is ratbagd's active one; with the HID++-selected profile shown, the
                        // commit would still succeed but the stage would not change — so only
                        // offer "Use now" when both profiles agree
                        // (the mouse itself is asked when it speaks HID++, and it knows its profile)
                        let enabled = stage.is_some() || active_idx == Some(prof.index);
                        if use_now_button(ui, enabled, "Activate this profile first (click its number in the picker) — a DPI stage can only be activated on the active profile.").clicked() {
                            let _ = tx.send(MouseCmd::Activate(m.model.clone(), r.path.clone(), "Resolution"));
                        }
                    }
                });
            }
            if prof.resolutions.is_empty() {
                ui.label(RichText::new("This mouse reports no DPI stages.").color(p.sub));
            }
        });
        self.save(ui, p, m, st.busy.is_some() || st.mouse_trial.is_some(), tx);
    }

    fn buttons(&mut self, ui: &mut Ui, p: &Palette, model: &str, prof: &mouse::Profile) {
        // a recording is over on another profile, and behind an open list or the question:
        // the key pressed there (Esc, mostly) isn't meant for the button
        let target = |b: &Button| crate::capture_target(model, b.path.as_str(), prof.index, b.index);
        self.recording = self.recording.filter(|r| {
            !self.sure && !egui::Popup::is_any_open(ui.ctx()) && prof.buttons.iter().any(|b| target(b) == r.2)
        });
        if let Some((profile, button, _)) = self.recording {
            // the press is for us, not for a button of this window
            ui.ctx().memory_mut(|m| {
                if let Some(id) = m.focused() {
                    m.surrender_focus(id);
                }
            });
            if let Some(code) = ui.input(|i| keys::captured(&i.events)) {
                self.draft.1.buttons.insert((profile, button), Action::Key(code));
                self.recording = None;
            }
        }
        if self.recording.is_some() {
            ui.horizontal(|ui| {
                ui.label(RichText::new("Press the key you want on that button…").color(p.accent));
                if ui.button("Cancel").clicked() {
                    self.recording = None;
                }
            });
        } else {
            // not in a row: text in one doesn't wrap and would push the card past a small window
            ui.label(RichText::new("Click a button to change what it does. Nothing is sent to the mouse until you save.").color(p.sub));
        }
        ui.add_space(8.0);

        let Self { picture, lit, recording, draft, .. } = self;
        let edits = &mut draft.1;
        let active = recording.map(|(profile, button, _)| (profile, button));
        let max_button = prof.buttons.iter().map(|b| b.index + 1).max().unwrap_or(11);
        let text = |edits: &Edits, recording: Option<(u32, u32)>, b: &Button| {
            if recording == Some((prof.index, b.index)) { "Press a key…".into() } else { edits.action(prof.index, b).label() }
        };
        let mut picked = None;
        let mut drawn = Vec::new();
        if let Some(art) = picture.as_mut().and_then(|d| d.1.as_mut()) {
            let labels: Vec<Label> = prof
                .buttons
                .iter()
                .map(|b| Label {
                    button: b.index as usize,
                    name: button_name(model, b.index),
                    text: text(edits, active, b),
                    changed: edits.buttons.contains_key(&(prof.index, b.index)) || active == Some((prof.index, b.index)),
                })
                .collect();
            let spots = ui.vertical_centered(|ui| art.show(ui, p, &labels, *lit)).inner;
            *lit = spots.iter().find(|s| s.hovered || egui::Popup::is_id_open(ui.ctx(), egui::Popup::default_response_id(&s.label))).map(|s| s.button);
            for s in spots {
                let Some(b) = prof.buttons.iter().find(|b| b.index as usize == s.button) else { continue };
                if let Some(pick) = menu(p, &s.label, s.clicked, &button_name(model, b.index), b, edits.action(prof.index, b), max_button) {
                    picked = Some((b, pick));
                }
                drawn.push(b.index);
            }
        }
        // no picture of this mouse, or a button the picture doesn't have
        let rest: Vec<&Button> = prof.buttons.iter().filter(|b| !drawn.contains(&b.index)).collect();
        if !rest.is_empty() {
            egui::Grid::new("buttons").num_columns(2).spacing([24.0, 8.0]).show(ui, |ui| {
                for b in rest {
                    let changed = edits.buttons.contains_key(&(prof.index, b.index));
                    ui.label(button_name(model, b.index));
                    let r = ui.add(egui::Button::new(RichText::new(text(edits, active, b)).color(if changed { p.accent } else { p.text })).min_size(egui::vec2(230.0, 0.0)));
                    if let Some(pick) = menu(p, &r, r.clicked(), &button_name(model, b.index), b, edits.action(prof.index, b), max_button) {
                        picked = Some((b, pick));
                    }
                    ui.end_row();
                }
            });
        }
        match picked {
            Some((b, Pick::Set(a))) => {
                edits.buttons.insert((prof.index, b.index), a);
                *recording = None;
            }
            Some((b, Pick::Record)) => *recording = Some((prof.index, b.index, target(b))),
            None => {}
        }
    }

    fn save(&mut self, ui: &mut Ui, p: &Palette, m: &Mouse, busy: bool, tx: &Sender<MouseCmd>) {
        let edits = &mut self.draft.1;
        if !busy {
            edits.prune(m);
        }
        if edits.is_empty() {
            self.sure = false;
            return;
        }
        let no_click = m.profiles.iter().find(|p| edits.no_left_click(p.index, &p.buttons));
        let problem = no_click.map(|p| format!("Profile {} has no left click now. Give it to a button first.", p.index + 1));
        let warnings = edits.warnings(m);
        let n = edits.len();
        match save_bar(ui, p, &format!("{n} change{} not saved yet", if n == 1 { "" } else { "s" }), problem.as_deref(), busy) {
            Bar::Nothing => {}
            Bar::Save if warnings.is_empty() => {
                let _ = tx.send(MouseCmd::Save(m.model.clone(), edits.clone(), false));
            }
            Bar::Save => self.sure = true,
            Bar::Discard => {
                *edits = Edits::default();
                self.recording = None;
                return;
            }
        }
        if !self.sure {
            return;
        }
        modal(ui.ctx(), p, "mouse-sure", "Are you sure?", |ui| {
            for w in &warnings {
                ui.label(RichText::new(format!("⚠  {w}")).color(p.warn));
            }
            ui.add_space(4.0);
            ui.label("Your PC may be hard to use after this. You get 15 seconds to say it still works. If you don't, your old buttons come back.");
            ui.add_space(8.0);
            ui.horizontal(|ui| {
                if ui.button("Don't save").clicked() {
                    self.sure = false;
                }
                if ui.button("Save anyway").clicked() {
                    self.sure = false;
                    self.risky_sent = Some(Instant::now());
                    let _ = tx.send(MouseCmd::Save(m.model.clone(), self.draft.1.clone(), true));
                }
            });
        });
    }
}
