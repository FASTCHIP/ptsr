use eframe::egui::{Button, Ui};
use ptsr_model::rdp::display::{Grid, Layout, Plan, Scale};
use ptsr_model::rdp::{LayoutEdit, LayoutSelection, ScreenId};
use ptsr_model::{Language, PaneId};

pub(super) fn fit_request(
    choice: impl Into<LayoutSelection>,
    viewport: Option<(u16, u16)>,
) -> LayoutSelection {
    LayoutSelection {
        viewport,
        ..choice.into()
    }
}

// Keep the variable number of primary choices out of the measured viewport.
pub(super) fn toolbar(
    ui: &mut Ui,
    lang: Language,
    pane: PaneId,
    current: Layout,
    screen: Option<ScreenId>,
    enabled: bool,
) -> (Option<LayoutSelection>, bool) {
    // RawInput may have been sampled over a menu from the previous generation.
    // Do not rebind its release (including a held swap) to the new surface.
    let owner = ui.make_persistent_id(("monitor-owner", pane));
    let changed = ui
        .ctx()
        .data(|d| d.get_temp::<Option<ScreenId>>(owner))
        .flatten()
        != screen;
    if changed && !ui.input(|i| i.pointer.any_down()) {
        ui.ctx().data_mut(|d| d.insert_temp(owner, screen.clone()));
    }
    let enabled = enabled && screen.is_some() && !changed;
    let hint = lang.text(
        "Щёлкните изображение для ввода",
        "Click the image to send input",
    );
    // Keep this label stable: wrapping on a topology change would send
    // a second resize even though the user did not resize the window.
    ui.small(lang.text("Ввод по щелчку", "Click to type"))
        .on_hover_text(hint);
    let mut request = None;
    let mut visible = false;
    ui.push_id(("monitor-layout", pane), |ui| {
        if !enabled {
            ui.disable();
        }
        ui.menu_button(lang.text("Мониторы", "Monitors"), |ui| {
            visible = true;
            if !enabled {
                ui.close();
                return;
            }
            request = controls(ui, lang, current, enabled);
            if let Some(candidate) = current
                .top_left()
                .and_then(|id| LayoutSelection::relative(current, LayoutEdit::Remove(id)))
                && ui
                    .add_enabled(
                        enabled,
                        Button::new(lang.text("Убрать верхнюю левую", "Remove top-left")),
                    )
                    .clicked()
            {
                request = Some(candidate);
            }
            if request.is_some() {
                ui.close();
            }
        });
    });
    // A topology change is not a viewport resize. Keep the same toolbar
    // footprint, including the swap slot on a single-monitor desktop.
    let swap = match current.panels() {
        [first, second, ..] => {
            LayoutSelection::relative(current, LayoutEdit::Swap(first.id, second.id))
        }
        _ => None,
    };
    if ui
        .add_enabled(
            enabled && swap.is_some(),
            Button::new(lang.text("Переставить панели", "Swap panels")),
        )
        .clicked()
    {
        request = swap;
    }
    (request, visible)
}

pub(super) fn controls(
    ui: &mut Ui,
    lang: Language,
    current: Layout,
    enabled: bool,
) -> Option<LayoutSelection> {
    let mut request = None;
    if ui.add_enabled(enabled, Button::new("1")).clicked() {
        request = LayoutSelection::relative(current, LayoutEdit::Single);
    }
    for (label, grid, primary) in [
        ("2", Grid::Across, 0),
        ("4", Grid::Quad, 0),
        (
            lang.text("4 · основная справа снизу", "4 · bottom-right primary"),
            Grid::Quad,
            3,
        ),
    ] {
        if ui.add_enabled(enabled, Button::new(label)).clicked() {
            request = Plan::new(grid, primary, Scale::ALL).map(|p| p.layout().into());
        }
    }
    if current.len() > 1 {
        ui.small(lang.text("Основная:", "Primary:"));
        for panel in current.panels() {
            let label = format!("#{} · {}%", panel.id, panel.scale);
            if ui
                .add_enabled(enabled && !panel.primary, Button::new(label))
                .clicked()
            {
                request = LayoutSelection::relative(current, LayoutEdit::Primary(panel.id));
            }
        }
    }
    request
}

#[test]
fn d4_display_grouped_selection_preserves_basis() {
    use crate::rdp_resize::{Decision, Planner};
    let mut planner = Planner::default();
    let mut settled = |bounds, time: f64| {
        let current = (1024, 768);
        assert_eq!(planner.observe(bounds, current, time - 0.5), Decision::Wait);
        let Decision::Send(w, h) = planner.observe(bounds, current, time) else {
            panic!("expected a settled viewport");
        };
        (w, h)
    };
    let quad = Plan::new(Grid::Quad, 3, Scale::ALL).unwrap().layout();
    let first = settled((402, 401), 1.0);
    let grouped = fit_request(quad, Some(first));
    let separate = fit_request(quad, None);
    let (w, h) = settled((1280, 800), 6.0);
    assert_eq!(grouped.target().size(), first);
    assert_eq!(grouped.basis, quad);
    assert_eq!(separate.viewport, None);
    let target = grouped.basis.resize_to(w, h).unwrap();
    assert_eq!(target.bounds(), (-640, -400, 639, 399));
    assert_eq!(target, separate.basis.resize_to(w, h).unwrap());
    assert_eq!(target.at(640, 400).unwrap().panel, 4);
}

#[test]
fn d4_display_click_and_resize_in_one_frame() {
    use crate::rdp_view::Desktop;
    use eframe::egui::{self, Event, Pos2, Rect, Vec2};
    use ptsr_model::Command;
    use ptsr_model::rdp::{DisplayAction, Screen};
    let ctx = egui::Context::default();
    ctx.enable_accesskit();
    let screen = Screen::default();
    screen.replace_layout(Layout::default()).unwrap();
    assert!(screen.update(1024, 768, &[12, 34, 56, 255].repeat(1024 * 768)));
    let mut view = Desktop::default();
    view.attach_queued(screen.clone());
    let mut command = None;
    let mut draw = |time, events| {
        let input = egui::RawInput {
            time: Some(time),
            events,
            ..Default::default()
        };
        ctx.run_ui(input, |ui| {
            let choice = ui
                .horizontal_wrapped(|ui| controls(ui, Language::En, view.current_layout(), true))
                .inner;
            let rect = Rect::from_min_size(Pos2::new(0.0, 80.0), Vec2::new(402.0, 401.0));
            let mut canvas = ui.new_child(egui::UiBuilder::new().max_rect(rect));
            let shown = view.show(&mut canvas, 1, Language::En, true);
            if let Some(layout) = choice {
                let selection = fit_request(layout, shown.resize);
                command = Some(selection.command(1, view.screen_id().unwrap()));
            }
        })
    };
    let update = draw(0.5, vec![]).platform_output.accesskit_update.unwrap();
    let rect = update
        .nodes
        .iter()
        .find(|(_, n)| n.label() == Some("4 · bottom-right primary"))
        .unwrap()
        .1
        .bounds()
        .unwrap();
    let pos = Pos2::new(
        ((rect.x0 + rect.x1) / 2.0) as f32,
        ((rect.y0 + rect.y1) / 2.0) as f32,
    );
    let button = |pressed| Event::PointerButton {
        pos,
        button: egui::PointerButton::Primary,
        pressed,
        modifiers: egui::Modifiers::NONE,
    };
    let _ = draw(0.8, vec![Event::PointerMoved(pos), button(true)]);
    let _ = draw(1.0, vec![button(false)]);
    let Some(Command::RdpDisplay {
        pane: 1,
        screen: id,
        action: DisplayAction::Layout(selection),
    }) = command
    else {
        panic!("expected one screen-bound layout");
    };
    assert!(id == screen.id());
    assert_eq!(selection.viewport, Some((402, 401)));
    assert_eq!(
        selection.basis,
        Plan::new(Grid::Quad, 3, Scale::ALL).unwrap().layout()
    );
    assert_eq!(selection.target().size(), (402, 401));
    assert_eq!(screen.layout(), Some(Layout::default()));
}

#[test]
fn d4_display_live_choices() {
    use eframe::egui::{Context, Event, Modifiers, PointerButton, Pos2, RawInput};
    let ctx = Context::default();
    ctx.enable_accesskit();
    let click = |layout, label: &str, enabled| {
        let mut result = None;
        let mut draw = |events| {
            ctx.run_ui(
                RawInput {
                    events,
                    ..Default::default()
                },
                |ui| {
                    ui.horizontal_wrapped(|ui| {
                        if let Some(selected) = controls(ui, Language::En, layout, enabled) {
                            result = Some(selected);
                        }
                    });
                },
            )
        };
        let output = draw(vec![]);
        let update = output.platform_output.accesskit_update.unwrap();
        let rect = update
            .nodes
            .iter()
            .find(|(_, n)| n.label() == Some(label))
            .unwrap()
            .1
            .bounds()
            .unwrap();
        let pos = Pos2::new(
            ((rect.x0 + rect.x1) / 2.0) as f32,
            ((rect.y0 + rect.y1) / 2.0) as f32,
        );
        let button = |pressed| Event::PointerButton {
            pos,
            button: PointerButton::Primary,
            pressed,
            modifiers: Modifiers::NONE,
        };
        let _ = draw(vec![Event::PointerMoved(pos), button(true)]);
        let _ = draw(vec![button(false)]);
        result
    };
    let pair = click(Layout::default(), "2", true).unwrap().target();
    assert_eq!(pair.len(), 2);
    let preset = click(pair, "4 · bottom-right primary", true).unwrap();
    assert_eq!(preset.edit, None);
    let quad = preset.target();
    assert_eq!(quad.bounds(), (-1024, -768, 1023, 767));
    assert_eq!(quad.primary().unwrap().id, 4);
    let fitted = fit_request(quad, Some((1280, 800))).target();
    assert_eq!(fitted.size(), (1280, 800));
    assert_eq!(fitted.primary().unwrap().scale, 200);
    assert!(click(fitted, "#2 · 125%", false).is_none());
    let choice = click(fitted, "#2 · 125%", true).unwrap();
    assert_eq!(choice.edit, Some(LayoutEdit::Primary(2)));
    let switched = choice.target();
    assert_eq!(switched.primary().unwrap().id, 2);
    assert_eq!(switched.at(640, 400).unwrap().panel, 4);
    let single = click(switched, "1", true).unwrap();
    assert_eq!(single.target().len(), 1);
    assert_eq!(single.edit, Some(LayoutEdit::Single));
    assert!(single.replaces_grid());
    assert_eq!(single.target().size(), switched.size());
}
