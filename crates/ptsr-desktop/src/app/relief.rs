use super::*;

/// Decoration only: the native egui button keeps its hit box, focus and accessibility.
pub(super) fn raised(label: &str) -> impl egui::Widget + '_ {
    move |ui: &mut Ui| {
        let response = ui.button(label);
        bevel(ui, &response);
        response
    }
}

#[derive(Clone, Copy)]
pub(super) enum Icon {
    New,
    Settings,
    Sessions,
    Sidebar,
    Import,
    Export,
    Accounts,
}

impl Icon {
    pub(super) fn button(self, label: &str) -> impl egui::Widget + '_ {
        move |ui: &mut Ui| {
            // One atom inside the native button, never a separate focus or click target.
            let id = egui::Id::new("command-icon");
            let slot = egui::Atom::custom(id, Vec2::splat(14.));
            let button = Button::new((slot, label)).atom_ui(ui);
            let response = &button.response;
            bevel(ui, response);
            let color = ui.visuals().text_color();
            if let Some(rect) = button.rect(id) {
                self.paint(ui, rect, Stroke::new(1.4, color));
            }
            // The popup style removes the normal focus stroke.
            if response.enabled() && response.has_focus() {
                ui.painter().rect_stroke(
                    response.rect,
                    3.,
                    Stroke::new(2., color),
                    egui::StrokeKind::Inside,
                );
            }
            button.response
        }
    }

    fn paint(self, ui: &Ui, rect: egui::Rect, stroke: Stroke) {
        let painter = ui.painter().with_clip_rect(rect);
        let at = |x, y| rect.center() + egui::vec2(x, y);
        let line = |a, b| {
            painter.line_segment([a, b], stroke);
        };
        let outline = |a, b| {
            painter.rect_stroke(
                egui::Rect::from_min_max(a, b),
                1.,
                stroke,
                egui::StrokeKind::Middle,
            );
        };
        match self {
            Self::New => {
                line(at(-5., 0.), at(5., 0.));
                line(at(0., -5.), at(0., 5.));
            }
            Self::Settings => {
                for (y, x) in [(-3., 2.), (3., -2.)] {
                    line(at(-5., y), at(5., y));
                    painter.circle_filled(at(x, y), 2., stroke.color);
                }
            }
            Self::Sessions => {
                outline(at(-5., -5.), at(5., 2.));
                line(at(0., 2.), at(0., 5.));
                line(at(-3., 5.), at(3., 5.));
            }
            Self::Sidebar => {
                outline(at(-5., -5.), at(5., 5.));
                line(at(-1., -5.), at(-1., 5.));
            }
            Self::Import | Self::Export => {
                let (tail, head) = if matches!(self, Self::Import) {
                    (-5., 2.)
                } else {
                    (2., -5.)
                };
                let wing = head + (tail - head) * 0.43;
                line(at(0., tail), at(0., head));
                for x in [-3., 3.] {
                    line(at(x, wing), at(0., head));
                }
                painter.add(egui::Shape::line(
                    vec![at(-5., 2.), at(-5., 5.), at(5., 5.), at(5., 2.)],
                    stroke,
                ));
            }
            Self::Accounts => {
                painter.circle_stroke(at(0., -3.), 2.3, stroke);
                painter.add(egui::Shape::line(
                    vec![at(-5., 5.), at(-4., 2.), at(0., 1.), at(4., 2.), at(5., 5.)],
                    stroke,
                ));
            }
        }
    }
}

pub(super) fn bevel(ui: &Ui, response: &egui::Response) {
    if !response.enabled() {
        return;
    }
    let r = response.rect.shrink(2.0);
    if r.width() < 10.0 || r.height() < 8.0 {
        return;
    }
    let light = egui::Color32::from_white_alpha(if ui.visuals().dark_mode { 42 } else { 165 });
    let shadow = egui::Color32::from_black_alpha(if ui.visuals().dark_mode { 100 } else { 48 });
    let (upper, lower) = if response.is_pointer_button_down_on() {
        (shadow, light)
    } else {
        (light, shadow)
    };
    for (y, color) in [(r.top(), upper), (r.bottom(), lower)] {
        ui.painter()
            .hline(r.left() + 2.0..=r.right() - 2.0, y, Stroke::new(1.0, color));
    }
}
