//! The Lights page.

use crate::lights::{self, About, Cmd, EFFECTS, Engine, Light, Lights, Look, Own, Saved, part_key};
use crate::openrgb::Rgb;
use crate::theme::Palette;
use crate::workers::State;
use crate::{bold, card, fit_columns, header, pill, theme, toggle};
use eframe::egui::{self, Align2, Color32, Rect, RichText, Sense, Slider, Stroke, StrokeKind, Ui, vec2};
use std::sync::mpsc::Sender;
use std::time::Duration;

#[derive(Default)]
pub struct Panel {
    /// the device being edited (`Light::key`); None = all lights
    device: Option<String>,
    /// one part of it; None = the whole device
    part: Option<usize>,
    /// a device was just picked: bring its settings into view
    jump: bool,
    name: String,
}

pub fn dot(st: &State, p: &Palette) -> Color32 {
    match &st.lights {
        Engine::On(_) => p.good,
        Engine::Starting => p.warn,
        Engine::Off => p.sub.gamma_multiply(0.5),
        Engine::NotInstalled | Engine::OpenElsewhere | Engine::Failed(_) => p.bad,
    }
}

fn to_color([r, g, b]: Rgb) -> Color32 {
    Color32::from_rgb(r, g, b)
}

/// A row of glowing dots with what `f` gives for (place 0 to 1, number).
fn strip(ui: &mut Ui, p: &Palette, rect: Rect, n: usize, f: impl Fn(f32, usize) -> Option<Rgb>) {
    let painter = ui.painter();
    let n = n.clamp(1, 24);
    let step = rect.width() / n as f32;
    let r = (step * 0.36).min(rect.height() * 0.4).min(7.0);
    for i in 0..n {
        let at = rect.left_center() + vec2(step * (i as f32 + 0.5), 0.0);
        match f(i as f32 / n as f32, i) {
            Some(c) => {
                painter.circle_filled(at, r * 1.45, to_color(c).gamma_multiply(0.25));
                painter.circle_filled(at, r, to_color(c));
                painter.circle_stroke(at, r, Stroke::new(1.0, p.border));
            }
            None => _ = painter.circle_stroke(at, r, Stroke::new(1.0, p.border)),
        }
    }
}

impl Panel {
    pub fn show(&mut self, ui: &mut Ui, p: &Palette, st: &mut State, tx: &Sender<Cmd>) {
        header(ui, p, "Lights", "Every light in and on your PC, in one place");
        let send = |c| _ = tx.send(c);
        let cpu = st.cpu_c;
        let set = &mut st.settings.lights;

        card(ui, p, "", |ui| {
            if toggle(ui, p, &mut set.on, "Control my lights with Rig Hub", "Uses OpenRGB in the background, without its window. Your colors stay when you quit Rig Hub. Switched off, some devices go back to their own lights, often a rainbow.") {
                send(Cmd::Wake);
            }
        });
        if !set.on {
            return;
        }
        let all = match &st.lights {
            Engine::On(all) => all,
            Engine::Off | Engine::Starting => {
                card(ui, p, "", |ui| {
                    ui.horizontal(|ui| {
                        ui.spinner();
                        ui.label(RichText::new("Looking for your lights… this takes a few seconds.").color(p.sub));
                    });
                });
                return;
            }
            Engine::NotInstalled => {
                card(ui, p, "", |ui| {
                    ui.label(RichText::new("OpenRGB is missing").font(bold(17.0)));
                    ui.label(RichText::new("Rig Hub needs it to talk to the lights. Install it with your package manager (the package is called openrgb), then try again. You never have to open it.").color(p.sub));
                    ui.hyperlink_to("openrgb.org", "https://openrgb.org/releases.html");
                    if ui.button("Try again").clicked() {
                        send(Cmd::Wake);
                    }
                });
                return;
            }
            Engine::OpenElsewhere => {
                card(ui, p, "", |ui| {
                    ui.label(RichText::new("OpenRGB is open").font(bold(17.0)));
                    ui.label(RichText::new("Two apps can't control the same lights. Close OpenRGB and Rig Hub takes over. Anything you didn't save in OpenRGB is lost.").color(p.sub));
                    ui.horizontal(|ui| {
                        if ui.button("Close OpenRGB and continue").clicked() {
                            send(Cmd::CloseOpenRgb);
                        }
                        if ui.button("I closed it myself").clicked() {
                            send(Cmd::Wake);
                        }
                    });
                });
                return;
            }
            Engine::Failed(why) => {
                card(ui, p, "", |ui| {
                    ui.label(RichText::new("The lights can't be reached").font(bold(17.0)));
                    ui.label(RichText::new(why).color(p.sub));
                    if ui.button("Try again").clicked() {
                        send(Cmd::Wake);
                    }
                });
                return;
            }
        };
        // a device that is gone can't be edited
        if self.device.as_ref().is_some_and(|k| !all.iter().any(|l| l.key == *k && l.untouched.is_none())) {
            (self.device, self.part) = (None, None);
        }

        if std::mem::take(&mut self.jump) {
            ui.scroll_to_cursor(Some(egui::Align::TOP));
        }
        self.editor(ui, p, set, all, cpu, &send);
        self.list(ui, p, set, all, cpu, &send);
        self.saved(ui, p, set);
        ui.ctx().request_repaint_after(Duration::from_millis(33));
    }

    fn list(&mut self, ui: &mut Ui, p: &Palette, set: &Lights, all: &[Light], cpu: Option<f32>, send: &impl Fn(Cmd)) {
        let t = lights::now();
        card(ui, p, "Your lights", |ui| {
            ui.label(RichText::new("Click one to give it its own look.").color(p.sub));
            if row(ui, p, self.device.is_none(), "✨", "All lights", "", 24, |x, i| Some(lights::color(&set.look, t, x, i, cpu))) {
                (self.device, self.part, self.jump) = (None, None, true);
            }
            for l in all {
                let leds: usize = l.parts.iter().map(|p| p.leds).sum();
                let note = match set.own.get(&l.key) {
                    _ if l.untouched.is_some() => "not from here",
                    _ if leds == 0 => "nothing connected",
                    Some(Own::LeaveAlone) => "left alone",
                    Some(Own::Look(_)) => "own look",
                    None if (0..l.parts.len()).any(|i| set.own.contains_key(&part_key(&l.key, i))) => "parts differ",
                    None => "",
                };
                let note = [l.model.as_str(), note].into_iter().filter(|s| !s.is_empty()).collect::<Vec<_>>().join("  ·  ");
                // what each of the dots stands for: a light of one of the parts
                let places: Vec<(usize, usize)> = l.parts.iter().enumerate().flat_map(|(z, part)| (0..part.leds).map(move |i| (z, i))).collect();
                let n = places.len().min(24);
                let dots = |_, i: usize| {
                    let (z, led) = *places.get(i * places.len() / n.max(1))?;
                    l.untouched.is_none().then(|| set.look_of(&l.key, z)).flatten().map(|look| lights::color(&l.shows(look), t, l.parts[z].x(led), led, cpu))
                };
                let selected = self.device.as_ref() == Some(&l.key);
                let clicked = ui.add_enabled_ui(l.untouched.is_none(), |ui| row(ui, p, selected, l.icon, &l.name, &note, n, dots)).inner;
                if let Some(why) = l.untouched {
                    ui.label(RichText::new(why).small().color(p.sub));
                }
                if clicked && !selected {
                    (self.device, self.part, self.jump) = (Some(l.key.clone()), None, true);
                }
            }
            ui.add_space(4.0);
            if ui.button("Look for lights again").on_hover_text("After plugging something in").clicked() {
                send(Cmd::Rescan);
            }
        });
    }

    fn editor(&mut self, ui: &mut Ui, p: &Palette, set: &mut Lights, all: &[Light], cpu: Option<f32>, send: &impl Fn(Cmd)) {
        let Some(l) = self.device.as_ref().and_then(|k| all.iter().find(|l| l.key == *k)) else {
            card(ui, p, "All lights", |ui| look_editor(ui, p, &mut set.look, cpu, false));
            return;
        };
        card(ui, p, &l.name, |ui| {
            ui.horizontal_wrapped(|ui| {
                let own = set.own.get(&l.key).cloned();
                let find = ui.add_enabled(own != Some(Own::LeaveAlone) && !l.still, egui::Button::new("Which one is it?"));
                let why_not = if l.still { "It stores every color, so blinking would wear it out" } else { "Rig Hub leaves it alone" };
                if find.on_hover_text("Blinks it white for a few seconds").on_disabled_hover_text(why_not).clicked() {
                    send(Cmd::Find(l.key.clone()));
                }
                if choice(ui, p, own.is_none(), "Like all lights") {
                    set.own.remove(&l.key);
                }
                if choice(ui, p, matches!(own, Some(Own::Look(_))), "Its own look") && !matches!(own, Some(Own::Look(_))) {
                    set.own.insert(l.key.clone(), Own::Look(set.look.clone()));
                }
                if choice(ui, p, own == Some(Own::LeaveAlone), "Leave it alone") {
                    set.own.insert(l.key.clone(), Own::LeaveAlone);
                    self.part = None;
                }
            });
            if set.own.get(&l.key) == Some(&Own::LeaveAlone) {
                ui.label(RichText::new("Rig Hub doesn't send it anything. It keeps its last colors until it is switched off or something else changes them.").color(p.sub));
                return;
            }
            if l.still {
                ui.label(RichText::new("It stores every color it gets, which wears it out, so effects that change show as one color.").color(p.sub));
            }

            if l.parts.len() > 1 || l.parts.iter().any(|p| p.count.is_some()) {
                ui.add_space(6.0);
                ui.horizontal_wrapped(|ui| {
                    if choice(ui, p, self.part.is_none(), "Whole device") {
                        self.part = None;
                    }
                    for (i, part) in l.parts.iter().enumerate() {
                        if choice(ui, p, self.part == Some(i), &part.name) {
                            self.part = Some(i);
                        }
                    }
                });
            }
            if let Some((i, part)) = self.part.and_then(|i| Some((i, l.parts.get(i)?))) {
                if let Some((min, max)) = part.count {
                    ui.horizontal(|ui| {
                        ui.label("Lights connected here");
                        if let Some(n) = crate::live_slider(ui, &format!("count {} {i}", l.key), part.connected as u32, min..=max, |n| n.to_string())
                            && n as usize != part.connected
                        {
                            send(Cmd::Count(l.key.clone(), i, n));
                        }
                    });
                    ui.label(RichText::new("If some stay dark, raise it until the last one lights up.").small().color(p.sub));
                }
                let key = part_key(&l.key, i);
                let mut own = set.own.contains_key(&key);
                if toggle(ui, p, &mut own, "This part has its own look", "") {
                    if own {
                        let look = set.look_of(&l.key, i).cloned().unwrap_or_default();
                        set.own.insert(key.clone(), Own::Look(look));
                    } else {
                        set.own.remove(&key);
                    }
                }
                if let Some(Own::Look(look)) = set.own.get_mut(&key) {
                    look_editor(ui, p, look, cpu, l.still);
                }
            } else if let Some(Own::Look(look)) = set.own.get_mut(&l.key) {
                look_editor(ui, p, look, cpu, l.still);
            }
        });
    }

    fn saved(&mut self, ui: &mut Ui, p: &Palette, set: &mut Lights) {
        card(ui, p, "Saved looks", |ui| {
            let mut gone = None;
            ui.horizontal_wrapped(|ui| {
                for (i, s) in set.saved.iter().enumerate() {
                    let now = s.look == set.look && s.own == set.own;
                    if choice(ui, p, now, &s.name) {
                        (set.look, set.own) = (s.look.clone(), s.own.clone());
                    }
                    if ui.small_button("🗑").on_hover_text(format!("Delete {}", s.name)).clicked() {
                        gone = Some(i);
                    }
                }
            });
            if let Some(i) = gone {
                set.saved.remove(i);
            }
            ui.horizontal(|ui| {
                ui.add(egui::TextEdit::singleline(&mut self.name).hint_text("Name, like Movie night").char_limit(40).desired_width(220.0));
                let name = self.name.trim().to_string();
                let replaces = set.saved.iter().position(|s| s.name == name);
                let text = if replaces.is_some() { "Replace it" } else { "Save how it looks now" };
                if ui.add_enabled(!name.is_empty(), egui::Button::new(text)).clicked() {
                    let new = Saved { name, look: set.look.clone(), own: set.own.clone() };
                    match replaces {
                        Some(i) => set.saved[i] = new,
                        None => set.saved.push(new),
                    }
                    self.name.clear();
                }
            });
        });
    }
}

/// One line of the list. True when clicked.
#[allow(clippy::too_many_arguments)]
fn row(ui: &mut Ui, p: &Palette, selected: bool, icon: &str, name: &str, note: &str, n: usize, dots: impl Fn(f32, usize) -> Option<Rgb>) -> bool {
    let (rect, resp) = ui.allocate_exact_size(vec2(ui.available_width(), 40.0), Sense::click());
    let resp = resp.on_hover_cursor(egui::CursorIcon::PointingHand);
    let fill = if selected { p.accent.gamma_multiply(0.22) } else if resp.hovered() { p.surface2 } else { Color32::TRANSPARENT };
    ui.painter().rect(rect, 10.0, fill, Stroke::new(1.0, if selected { p.accent } else { Color32::TRANSPARENT }), StrokeKind::Inside);
    let inner = rect.shrink2(vec2(12.0, 6.0));
    let half = Rect::from_min_max(inner.min, egui::pos2(inner.left() + inner.width() * 0.56, inner.bottom()));
    let text = if ui.is_enabled() { p.text } else { p.sub };
    let painter = ui.painter().with_clip_rect(half);
    painter.text(half.left_center(), Align2::LEFT_CENTER, icon, egui::FontId::proportional(16.0), text);
    let used = painter.text(half.left_center() + vec2(28.0, 0.0), Align2::LEFT_CENTER, name, egui::FontId::proportional(14.5), text);
    painter.text(egui::pos2(used.right() + 10.0, half.center().y), Align2::LEFT_CENTER, note, egui::FontId::proportional(12.0), p.sub);
    if n > 0 {
        let right = Rect::from_min_max(egui::pos2(half.right() + 12.0, inner.top()), inner.max);
        strip(ui, p, right, n, dots);
    }
    resp.clicked()
}

fn choice(ui: &mut Ui, p: &Palette, on: bool, text: &str) -> bool {
    let text = RichText::new(text).color(if on { theme::on(p.accent) } else { p.text });
    ui.add(egui::Button::new(text).fill(if on { p.accent } else { p.surface2 })).clicked()
}

fn look_editor(ui: &mut Ui, p: &Palette, look: &mut Look, cpu: Option<f32>, still: bool) {
    let t = lights::now();
    ui.add_space(6.0);
    let cols = fit_columns(ui.available_width(), 170.0, 6);
    let gap = 10.0;
    let size = vec2((ui.available_width() - gap * (cols - 1) as f32) / cols as f32, 72.0);
    let shown: Vec<&About> = EFFECTS.iter().filter(|a| !still || a.for_still()).collect();
    for line in shown.chunks(cols) {
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = gap;
            for a in line {
                let (rect, resp) = ui.allocate_exact_size(size, Sense::click());
                let on = look.effect == a.effect;
                let stroke = Stroke::new(if on { 2.0 } else { 1.0 }, if on || resp.hovered() { p.accent } else { p.border });
                ui.painter().rect(rect, 12.0, p.surface2, stroke, StrokeKind::Inside);
                // the colors as they will be, whatever the brightness is now
                let sample = Look { effect: a.effect, brightness: 100, ..look.clone() };
                let top = Rect::from_min_size(rect.min + vec2(10.0, 8.0), vec2(rect.width() - 20.0, 28.0));
                strip(ui, p, top, 10, |x, i| Some(lights::color(&sample, t, x, i, cpu)));
                ui.painter().text(rect.center_bottom() - vec2(0.0, 18.0), Align2::CENTER_CENTER, a.name, bold(13.0), p.text);
                if resp.on_hover_text(a.hint).on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
                    look.effect = a.effect;
                }
            }
        });
    }
    let a = look.effect.about();
    ui.add_space(4.0);
    ui.label(RichText::new(a.hint).color(p.sub));
    if look.effect == lights::Effect::Temperature {
        let text = cpu.map_or("The temperature can't be read, so the lights are gray.".into(), |c| format!("Now {c:.0}°"));
        pill(ui, &text, p.surface2, p.text);
    }

    if a.colors > 0 {
        if look.colors.is_empty() {
            look.colors.push([255; 3]);
        }
        ui.horizontal(|ui| {
            ui.label(if a.colors == 1 { "Color" } else { "Colors" });
            let n = look.colors.len().min(a.colors);
            let mut remove = None;
            for (i, c) in look.colors.iter_mut().take(n).enumerate() {
                ui.spacing_mut().interact_size = vec2(44.0, 30.0);
                let r = ui.color_edit_button_srgb(c);
                if n > 1 && r.on_hover_text("Right-click to remove it").secondary_clicked() {
                    remove = Some(i);
                }
            }
            if let Some(i) = remove {
                look.colors.remove(i);
            }
            if n < a.colors && ui.button("+").on_hover_text("One more color").clicked() {
                look.colors.push([255; 3]);
            }
            if n > 1 && remove.is_none() && ui.button("−").on_hover_text("Remove the last color").clicked() {
                look.colors.pop();
            }
        });
    }
    egui::Grid::new("look").num_columns(2).spacing(vec2(16.0, 8.0)).show(ui, |ui| {
        if look.effect != lights::Effect::Off {
            ui.label("Brightness");
            ui.add(Slider::new(&mut look.brightness, 0..=100).suffix("%"));
            ui.end_row();
        }
        if a.moves {
            ui.label("Speed");
            ui.add(Slider::new(&mut look.speed, 0..=100).suffix("%"));
            ui.end_row();
        }
    });
    if a.direction {
        toggle(ui, p, &mut look.backwards, "The other way round", "");
    }
}
