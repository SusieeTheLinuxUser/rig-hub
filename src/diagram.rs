//! Interactive mouse picture, drawn from Piper's artwork (see assets/mice/README.md).

use crate::theme::{Palette, bold};
use eframe::egui::{self, Align2, Color32, FontId, Pos2, Rect, Response, Sense, Stroke, TextureHandle, Vec2};
use include_dir::{Dir, include_dir};
use resvg::{tiny_skia, usvg};

static ART: Dir = include_dir!("$CARGO_MANIFEST_DIR/assets/mice");

/// The Svg= entry the lookup ini picks for `model`, or None. The name always
/// comes from the ini's own Svg= line, never from `model`, so no model string
/// can name another file.
fn lookup_svg(ini: &str, model: &str) -> Option<String> {
    let mut svg = None;
    let mut matched = false;
    for line in ini.lines() {
        if line.starts_with('[') {
            matched = false;
        } else if let Some(m) = line.strip_prefix("DeviceMatch=") {
            matched = m.split(';').any(|m| !m.is_empty() && model.starts_with(m));
        } else if let Some(s) = line.strip_prefix("Svg=")
            && matched
        {
            svg = Some(s.trim().to_string());
        }
    }
    svg
}

/// (width, height, highlighted button, color) the cached texture was drawn for.
type TextureKey = (u32, u32, Option<usize>, Color32);

pub struct Diagram {
    tree: usvg::Tree,
    /// which button is drawn on each pixel of the picture at its own size
    drawn: Vec<Option<usize>>,
    texture: Option<(TextureHandle, TextureKey)>,
}

/// The text next to one button.
pub struct Label {
    pub button: usize,
    pub name: String,
    /// what it does
    pub text: String,
    pub changed: bool,
}

/// A button that is in the picture.
pub struct Spot {
    pub button: usize,
    pub label: Response,
    /// on the text or on the button itself
    pub clicked: bool,
    pub hovered: bool,
}

/// Room left and right of the mouse for labels; less in a small window.
const SIDE: std::ops::RangeInclusive<f32> = 125.0..=190.0;
const SMALLEST: f32 = 0.3;
/// From one label's middle to the next: 34 high and a little air.
const STEP: f32 = 36.0;

/// Moves labels (their middles, sorted) apart so none covers another, and keeps them between
/// 0 and `height` as long as they fit.
fn spread(ys: &mut [f32], height: f32) {
    let mut least = STEP / 2.0;
    for y in ys.iter_mut() {
        *y = y.max(least);
        least = *y + STEP;
    }
    let mut most = height - STEP / 2.0;
    for y in ys.iter_mut().rev() {
        *y = y.min(most);
        most = *y - STEP;
    }
}

/// The buttons of the picture, in the order they are drawn.
fn buttons_in(group: &usvg::Group, out: &mut Vec<usize>) {
    for node in group.children() {
        out.extend(node.id().strip_prefix("button").and_then(|n| n.parse::<usize>().ok()));
        if let usvg::Node::Group(g) = node {
            buttons_in(g, out);
        }
    }
}

impl Diagram {
    /// The picture for a ratbag model like "usb:046d:c08b:0", if there is one.
    pub fn of(model: &str) -> Option<Self> {
        let ini = ART.get_file("svg-lookup.ini")?.contents_utf8()?;
        Self::new(ART.get_file(lookup_svg(ini, model)?)?.contents())
    }

    pub fn new(svg: &[u8]) -> Option<Self> {
        let tree = usvg::Tree::from_data(svg, &usvg::Options::default(), &usvg::Resolvers::default()).ok()?;
        let mut d = Self { tree, drawn: Vec::new(), texture: None };
        d.drawn = d.draw_map();
        Some(d)
    }

    /// Only the button, where it sits in the picture.
    fn button_alone(&self, w: u32, h: u32, t: tiny_skia::Transform, button: usize) -> Option<tiny_skia::Pixmap> {
        let node = self.tree.node_by_id(&format!("button{button}"))?;
        let b = node.abs_layer_bounding_box()?;
        let mut over = tiny_skia::Pixmap::new(w, h)?;
        // render_node leaves out where the groups around the button put it
        let own = if let usvg::Node::Group(g) = node { g.transform() } else { tiny_skia::Transform::identity() };
        let parents = node.abs_transform().pre_concat(own.invert().unwrap_or_default());
        resvg::render_node(node, t.pre_concat(parents).pre_translate(b.x(), b.y()), &mut over.as_mut());
        Some(over)
    }

    fn map_size(&self) -> (u32, u32) {
        let size = self.tree.size();
        ((size.width().ceil() as u32).max(1), (size.height().ceil() as u32).max(1))
    }

    fn draw_map(&self) -> Vec<Option<usize>> {
        let (w, h) = self.map_size();
        let mut map = vec![None; (w * h) as usize];
        // in the order of the picture, so the one on top wins
        let mut order = Vec::new();
        buttons_in(self.tree.root(), &mut order);
        // the wheel last: the G600 has its two tilt buttons as invisible halves over it
        order.sort_by_key(|b| *b == 2);
        for button in order {
            let Some(alone) = self.button_alone(w, h, tiny_skia::Transform::identity(), button) else { continue };
            for (at, px) in map.iter_mut().zip(alone.pixels()) {
                if px.alpha() > 127 {
                    *at = Some(button);
                }
            }
        }
        map
    }

    /// The button at a place in the picture: the one drawn there, or else the smallest whose box
    /// is around it (some are only outlines, or not drawn at all).
    fn button_at(&self, at: Pos2, shapes: &[(usize, Rect)]) -> Option<usize> {
        let (w, h) = self.map_size();
        if at.x < 0.0 || at.y < 0.0 || at.x >= w as f32 || at.y >= h as f32 {
            return None;
        }
        let drawn = self.drawn[at.y as usize * w as usize + at.x as usize];
        drawn
            .filter(|b| shapes.iter().any(|s| s.0 == *b))
            .or_else(|| shapes.iter().rev().find(|s| s.1.contains(at)).map(|s| s.0))
    }

    fn render(&self, w: u32, h: u32, scale: f32, highlight: Option<usize>, accent: Color32) -> egui::ColorImage {
        let mut pm = tiny_skia::Pixmap::new(w, h).expect("non-zero size");
        let t = tiny_skia::Transform::from_scale(scale, scale);
        resvg::render(&self.tree, t, &mut pm.as_mut());
        if let Some(over) = highlight.and_then(|i| self.button_alone(w, h, t, i)) {
            // tint the button's own pixels with the accent color
            for (dst, src) in pm.pixels_mut().iter_mut().zip(over.pixels()) {
                if src.alpha() > 0 {
                    let a = src.alpha() as f32 / 255.0 * 0.85;
                    let mix = |d: u8, c: u8| (d as f32 * (1.0 - a) + c as f32 * a) as u8;
                    let c = dst.demultiply();
                    *dst = tiny_skia::ColorU8::from_rgba(mix(c.red(), accent.r()), mix(c.green(), accent.g()), mix(c.blue(), accent.b()), c.alpha()).premultiply();
                }
            }
        }
        egui::ColorImage::from_rgba_premultiplied([w as usize, h as usize], pm.data())
    }

    /// Where the buttons are in the picture, the biggest first: the smallest one under the pointer
    /// gets the click, and the wheel lies inside the area of the left button in many pictures.
    fn shapes(&self, buttons: impl Iterator<Item = usize>) -> Vec<(usize, Rect)> {
        let mut all: Vec<_> = buttons
            .filter_map(|i| {
                let b = self.tree.node_by_id(&format!("button{i}"))?.abs_bounding_box()?;
                Some((i, Rect::from_min_size(Pos2::new(b.x(), b.y()), Vec2::new(b.width(), b.height()))))
            })
            .collect();
        all.sort_by(|a, b| b.1.area().total_cmp(&a.1.area()));
        all
    }

    /// Draws the mouse with one label per button. Labels without a place in the picture are left out.
    pub fn show(&mut self, ui: &mut egui::Ui, p: &Palette, labels: &[Label], lit: Option<usize>) -> Vec<Spot> {
        let size = self.tree.size();
        let avail = ui.available_width().min(900.0);
        let side = ((avail - SMALLEST * size.width()) / 2.0).clamp(*SIDE.start(), *SIDE.end());
        let scale = ((avail - 2.0 * side) / size.width()).clamp(SMALLEST, 1.1);
        let (sw, sh) = (size.width() * scale, size.height() * scale);
        // where each label goes: next to its button, but never on top of another label
        let mut places = Vec::new();
        for (n, l) in labels.iter().enumerate() {
            let Some(leader) = self.tree.node_by_id(&format!("button{}-leader", l.button)) else { continue };
            // no bbox (resvg 0.50): empty node, nothing to anchor the label to
            let Some(b) = leader.abs_bounding_box() else { continue };
            places.push((b.x() < size.width() / 2.0, (b.y() + b.height() / 2.0) * scale, n));
        }
        places.sort_by(|a, b| a.0.cmp(&b.0).then(a.1.total_cmp(&b.1)));
        let split = places.partition_point(|a| !a.0);
        let height = sh.max(STEP * split.max(places.len() - split) as f32);
        let mut ys: Vec<f32> = places.iter().map(|a| a.1).collect();
        let (right, left) = ys.split_at_mut(split);
        spread(right, height);
        spread(left, height);

        let (rect, _) = ui.allocate_exact_size(Vec2::new(sw + 2.0 * side, height), Sense::hover());
        let img_rect = Rect::from_min_size(rect.min + Vec2::new(side, 0.0), Vec2::new(sw, sh));

        let ppp = ui.ctx().pixels_per_point();
        let (pw, ph) = ((sw * ppp).round() as u32, (sh * ppp).round() as u32);
        let key = (pw, ph, lit, p.accent);
        if self.texture.as_ref().map(|t| t.1) != Some(key) {
            let img = self.render(pw.max(1), ph.max(1), scale * ppp, lit, p.accent);
            let tex = ui.ctx().load_texture("mouse-diagram", img, egui::TextureOptions::LINEAR);
            self.texture = Some((tex, key));
        }
        let tex = &self.texture.as_ref().unwrap().0;
        ui.painter().image(tex.id(), img_rect, Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0)), Color32::WHITE);

        // the buttons themselves are clickable too
        let shapes = self.shapes(places.iter().map(|a| labels[a.2].button));
        let picture = ui.interact(img_rect, ui.scope_id().with("picture"), Sense::click());
        // a finger is gone again in the frame of its tap
        let pointer = picture.hover_pos().or_else(|| picture.clicked().then(|| picture.interact_pointer_pos()).flatten());
        let pointed = pointer.and_then(|at| self.button_at(((at - img_rect.min) / scale).to_pos2(), &shapes));
        if pointed.is_some() {
            ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
        }

        let mut spots = Vec::new();
        for ((left, line_y, n), y) in places.into_iter().zip(ys) {
            let l = &labels[n];
            let y = img_rect.top() + y;
            let width = side - 12.0;
            let x = if left { img_rect.left() - 8.0 - width } else { img_rect.right() + 8.0 };
            // the picture's own line ends at its edge
            let (from, to) = if left { (img_rect.left(), x + width) } else { (img_rect.right(), x) };
            ui.painter().line_segment([Pos2::new(from, img_rect.top() + line_y), Pos2::new(to, y)], Stroke::new(1.0, p.border));
            let hit = Rect::from_min_size(Pos2::new(x, y - 17.0), Vec2::new(width, 34.0));
            let label = ui.interact(hit, ui.scope_id().with(("btn", l.button)), Sense::click()).on_hover_cursor(egui::CursorIcon::PointingHand);
            let on_it = pointed == Some(l.button);
            let (clicked, hovered) = (label.clicked() || on_it && picture.clicked(), label.hovered() || on_it);
            let on = hovered || lit == Some(l.button);
            let edge = if on || l.changed { p.accent } else { p.border };
            ui.painter().rect(hit, 8.0, if on { p.surface2 } else { p.bg }, Stroke::new(1.0, edge), egui::StrokeKind::Inside);
            let (anchor, tx) = if left { (Align2::RIGHT_CENTER, hit.right() - 10.0) } else { (Align2::LEFT_CENTER, hit.left() + 10.0) };
            let painter = ui.painter().with_clip_rect(hit.shrink2(Vec2::new(6.0, 0.0)).intersect(ui.clip_rect()));
            painter.text(Pos2::new(tx, y - 7.0), anchor, &l.text, bold(13.5), if l.changed { p.accent } else { p.text });
            painter.text(Pos2::new(tx, y + 9.0), anchor, &l.name, FontId::proportional(11.0), p.sub);
            spots.push(Spot { button: l.button, label, clicked, hovered });
        }
        spots
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // the shape of piper's svg-lookup.ini: DeviceMatch is a ';' list of model
    // prefixes, Svg= names the file inside the gresource
    const INI: &str = "[svg:g502-hero]\nDeviceMatch=usb:046d:c08b;usb:046d:c33b\nSvg=g502-hero.svg\n\n[svg:g305]\nDeviceMatch=usb:046d:c07f\nSvg=g305.svg\n";

    #[test]
    fn every_listed_mouse_has_a_picture_that_loads() {
        let ini = ART.get_file("svg-lookup.ini").unwrap().contents_utf8().unwrap();
        for svg in ini.lines().filter_map(|l| l.strip_prefix("Svg=")) {
            assert!(Diagram::new(ART.get_file(svg.trim()).expect(svg).contents()).is_some(), "{svg}");
        }
        let g502 = Diagram::of("usb:046d:c08b:0").unwrap();
        for i in 0..11 {
            assert!(g502.tree.node_by_id(&format!("button{i}-leader")).is_some_and(|n| n.abs_bounding_box().is_some()), "button {i}");
        }
        assert!(Diagram::of("usb:0000:0000:0").is_none());
    }

    #[test]
    fn a_click_on_the_wheel_is_for_the_wheel() {
        let ini = ART.get_file("svg-lookup.ini").unwrap().contents_utf8().unwrap();
        let (mut wheels, mut wrong) = (0, Vec::new());
        for svg in ini.lines().filter_map(|l| l.strip_prefix("Svg=")) {
            let d = Diagram::new(ART.get_file(svg.trim()).unwrap().contents()).unwrap();
            let shapes = d.shapes(0..32);
            let Some((_, wheel)) = shapes.iter().find(|s| s.0 == 2) else { continue };
            wheels += 1;
            if d.button_at(wheel.center(), &shapes) != Some(2) {
                wrong.push(svg);
            }
        }
        assert!(wheels > 50 && wrong.is_empty(), "{wheels} {wrong:?}");
    }

    #[test]
    fn a_click_is_for_the_button_drawn_there() {
        // small buttons inside the box of a neighbour
        for (svg, buttons) in [("logitech-g700.svg", [4, 5, 2]), ("logitech-g600.svg", [2, 0, 1])] {
            let d = Diagram::new(ART.get_file(svg).unwrap().contents()).unwrap();
            let shapes = d.shapes(0..32);
            let (w, h) = d.map_size();
            for b in buttons {
                let alone = d.button_alone(w, h, tiny_skia::Transform::identity(), b).unwrap();
                let own: Vec<usize> = (0..alone.pixels().len()).filter(|i| alone.pixels()[*i].alpha() > 127).collect();
                let hits = own.iter().filter(|i| d.button_at(Pos2::new((**i % w as usize) as f32, (**i / w as usize) as f32), &shapes) == Some(b)).count();
                assert!(hits * 10 > own.len() * 8, "{svg} button {b}: {hits} of {}", own.len());
            }
        }
    }

    #[test]
    fn a_lit_button_lights_up_where_it_is() {
        let d = Diagram::of("usb:046d:c08b:0").unwrap();
        let (w, h) = (d.tree.size().width() as u32, d.tree.size().height() as u32);
        let plain = d.render(w, h, 1.0, None, Color32::RED);
        for (i, r) in d.shapes(0..11) {
            let lit = d.render(w, h, 1.0, Some(i), Color32::RED);
            let changed: Vec<Pos2> = (0..lit.pixels().len())
                .filter(|p| lit.pixels()[*p] != plain.pixels()[*p])
                .map(|p| Pos2::new((p % w as usize) as f32, (p / w as usize) as f32))
                .collect();
            assert!(!changed.is_empty() && changed.iter().all(|p| r.expand(3.0).contains(*p)), "button {i}: {} pixels", changed.len());
        }
    }

    #[test]
    fn labels_never_cover_each_other() {
        let apart = |ys: &[f32]| ys.windows(2).all(|w| w[1] - w[0] >= STEP - 0.01);
        let mut ys = [5.0, 20.0, 30.0, 290.0, 299.0];
        spread(&mut ys, 300.0);
        assert!(apart(&ys) && ys[0] >= STEP / 2.0 && ys[4] <= 300.0 - STEP / 2.0, "{ys:?}");
        // just enough room
        let mut ys = [100.0; 6];
        spread(&mut ys, 6.0 * STEP);
        assert!(apart(&ys), "{ys:?}");
        // enough room already: nothing moves
        let mut ys = [40.0, 90.0, 200.0];
        spread(&mut ys, 300.0);
        assert_eq!(ys, [40.0, 90.0, 200.0]);
        spread(&mut [], 0.0);
    }

    #[test]
    fn new_accepts_only_parseable_svg() {
        assert!(Diagram::new(br#"<svg xmlns="http://www.w3.org/2000/svg" width="10" height="10"/>"#).is_some());
        assert!(Diagram::new(b"not svg").is_none());
        assert!(Diagram::new(b"").is_none());
    }

    #[test]
    fn lookup_matches_the_model_prefix() {
        assert_eq!(lookup_svg(INI, "usb:046d:c08b:0").as_deref(), Some("g502-hero.svg"));
        assert_eq!(lookup_svg(INI, "usb:046d:c33b").as_deref(), Some("g502-hero.svg"));
        assert_eq!(lookup_svg(INI, "usb:046d:c07f:1").as_deref(), Some("g305.svg"));
        assert_eq!(lookup_svg(INI, "usb:1234:5678:0"), None);
        assert_eq!(lookup_svg(INI, ""), None);
    }

    #[test]
    fn a_weird_model_only_selects_it_never_names_the_file() {
        // /, .. and spaces in the model change at most WHICH entry is picked
        for evil in ["../etc/passwd", "usb:../..", "a b c", "  ", "\n[svg:evil]\nSvg=evil.svg"] {
            assert_eq!(lookup_svg(INI, evil), None, "{evil:?} must not match");
        }
        // a model with path bits that happens to match still resolves to the ini's
        // own name, which carries none of the model's path bits
        for evil in ["usb:046d:c08b/../../x", "usb:046d:c08b with spaces"] {
            assert_eq!(lookup_svg(INI, evil).as_deref(), Some("g502-hero.svg"), "{evil:?} may select, not name");
        }
    }

    #[test]
    fn sections_reset_the_match_and_empty_segments_never_match() {
        // the section without its own DeviceMatch must not inherit the previous one
        let boundary = "[svg:a]\nDeviceMatch=usb:046d:c08b\nSvg=a.svg\n\n[svg:b]\nSvg=b.svg\n";
        assert_eq!(lookup_svg(boundary, "usb:046d:c08b:0").as_deref(), Some("a.svg"));
        // a leading or trailing ';' makes an empty segment, which matches nothing
        let padded = "[svg:a]\nDeviceMatch=;usb:046d:c08b;\nSvg=a.svg\n";
        assert_eq!(lookup_svg(padded, ""), None);
        assert_eq!(lookup_svg(padded, "usb:046d:c08b:0").as_deref(), Some("a.svg"));
        // a CRLF ini file works the same
        assert_eq!(lookup_svg(&INI.replace('\n', "\r\n"), "usb:046d:c08b:0").as_deref(), Some("g502-hero.svg"));
    }
}

#[cfg(test)]
mod prop_tests {
    use super::*;
    use proptest::prelude::*;

    proptest! {
        #[test]
        fn lookup_svg_never_panics_and_the_name_comes_from_an_svg_line(
            ini in any::<String>(),
            model in any::<String>(),
        ) {
            if let Some(name) = lookup_svg(&ini, &model) {
                // the returned file name is always some Svg= line's own value, never
                // anything the model string contributed
                prop_assert!(
                    ini.lines().any(|l| l.strip_prefix("Svg=").is_some_and(|s| s.trim() == name)),
                    "{:?} is not an Svg= line of the ini",
                    name
                );
            }
        }

        #[test]
        fn diagram_new_never_panics_on_any_bytes(bytes in proptest::collection::vec(any::<u8>(), 0..400)) {
            let _ = Diagram::new(&bytes);
        }
    }
}
