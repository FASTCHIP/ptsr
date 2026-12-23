use super::{Language, egui};
use ptsr_model::rdp::Resolution;
use ptsr_model::rdp::display::{Grid, Layout, Plan, Scale};

fn label(grid: Grid) -> String {
    let (cols, rows, w, h) = grid.shape();
    format!("{cols} × {rows}  ·  {w} × {h} px")
}

fn preset(grid: Grid, layout: Layout, previous: Plan) -> Plan {
    let mut scales = previous.scales();
    let mut primary = 0;
    for panel in layout.panels() {
        let index = panel.id - 1;
        if panel.primary && usize::from(index) < grid.count() {
            primary = index;
        }
        if let Some(scale) = Scale::ALL.into_iter().find(|s| s.percent() == panel.scale) {
            scales[usize::from(index)] = scale;
        }
    }
    Plan::new(grid, primary, scales).expect("primary belongs to the chosen grid")
}

pub(super) fn edit(ui: &mut egui::Ui, lang: Language, resolution: &mut Resolution) {
    let old = resolution.plan();
    let current = resolution.layout();
    let custom = current != old.layout();
    ui.label(lang.text(
        "Столбцы × строки · размер экрана",
        "Columns × rows · panel size",
    ));
    let choices = |ui: &mut egui::Ui| {
        for choice in Grid::ALL {
            if ui
                .selectable_label(!custom && choice == old.grid(), label(choice))
                .clicked()
            {
                *resolution = resolution.with_plan(preset(choice, current, old));
            }
        }
    };
    if custom {
        ui.collapsing(
            lang.text(
                "Своя схема · заменить сеткой",
                "Custom layout · replace with grid",
            ),
            choices,
        );
    } else {
        egui::ComboBox::from_id_salt("monitor-grid")
            .selected_text(label(old.grid()))
            .show_ui(ui, choices);
    }
    let layout = resolution.layout();
    let mut edited = layout;
    let (w, h) = layout.size();
    let title = lang.text("Основной · масштаб DPI", "Primary · DPI scale");
    ui.strong(format!("{w} × {h}   {title}"));
    for panel in layout.panels() {
        ui.horizontal_wrapped(|ui| {
            if ui.radio(panel.primary, format!("#{}", panel.id)).clicked()
                && !panel.primary
                && let Ok(next) = edited.with_primary(panel.id)
            {
                edited = next;
            }
            for choice in Scale::ALL {
                if ui
                    .selectable_label(
                        panel.scale == choice.percent(),
                        format!("{}%", choice.percent()),
                    )
                    .clicked()
                    && let Ok(next) = edited.with_scale(panel.id, choice)
                {
                    edited = next;
                }
            }
            if !Scale::ALL.iter().any(|s| s.percent() == panel.scale) {
                ui.strong(format!("{}%", panel.scale));
            }
        });
    }
    if edited != layout {
        let plan = preset(resolution.plan().grid(), edited, resolution.plan());
        *resolution = if plan.layout() == edited {
            resolution.with_plan(plan)
        } else {
            resolution.with_layout(edited)
        };
    }
    let layout = resolution.layout();
    ui.horizontal_wrapped(|ui| {
        for panel in layout.panels() {
            ui.small(format!("#{} ({}, {})", panel.id, panel.left, panel.top));
        }
    });
    let remove = layout.top_left().and_then(|id| layout.remove(id).ok());
    let swap = {
        let panels = layout.panels();
        (panels.len() >= 2)
            .then(|| layout.swap_identities(panels[0].id, panels[1].id).ok())
            .flatten()
    };
    let mut chosen = None;
    ui.horizontal_wrapped(|ui| {
        if let Some(candidate) = remove
            && ui
                .button(lang.text("Убрать верхнюю левую", "Remove top-left"))
                .clicked()
        {
            chosen = Some(candidate);
        }
        if let Some(candidate) = swap
            && ui
                .button(lang.text("Переставить панели", "Swap panels"))
                .clicked()
        {
            chosen = Some(candidate);
        }
    });
    if let Some(layout) = chosen {
        *resolution = resolution.with_layout(layout);
    }
}

#[test]
fn p7_display_form_consent_choice_and_revoke() {
    use super::{ProfileForm, Protocol, RdpPage};
    use egui::{Context, Event, Pos2, RawInput, Rect, Shape};

    fn locate(shape: &Shape, label: &str) -> Option<Pos2> {
        match shape {
            Shape::Vec(items) => items.iter().find_map(|s| locate(s, label)),
            Shape::Text(t) if t.galley.job.text == label => {
                Some(t.galley.rect.translate(t.pos.to_vec2()).center())
            }
            _ => None,
        }
    }

    for lang in [Language::En, Language::Ru] {
        let ctx = Context::default();
        let mut form = ProfileForm::new(None, String::new());
        form.draft.protocol = Protocol::Rdp;
        form.draft.resolution = Resolution::FullHd;
        form.rdp_page = RdpPage::Display;
        let click = |form: &mut ProfileForm, text: &str| {
            let mut draw = |events| {
                ctx.run_ui(
                    RawInput {
                        screen_rect: Some(Rect::from_min_size(Pos2::ZERO, egui::vec2(820., 840.))),
                        events,
                        ..Default::default()
                    },
                    |ui| {
                        form.rdp_options_ui(ui, lang, &Default::default(), &Default::default());
                    },
                )
            };
            draw(vec![]);
            let out = draw(vec![]);
            let pos = out
                .shapes
                .iter()
                .find_map(|s| locate(&s.shape, text))
                .unwrap_or_else(|| panic!("missing control: {text}"));
            for pressed in [true, false] {
                draw(vec![
                    Event::PointerMoved(pos),
                    Event::PointerButton {
                        pos,
                        button: egui::PointerButton::Primary,
                        pressed,
                        modifiers: Default::default(),
                    },
                ]);
            }
        };
        let consent = lang.text(
            "Запрашивать несколько виртуальных мониторов",
            "Request multiple virtual monitors",
        );
        assert!(!form.draft.rdp_options.dual_monitor);
        click(&mut form, consent);
        assert!(form.draft.rdp_options.dual_monitor);
        click(&mut form, &label(Grid::Across));
        click(&mut form, &label(Grid::Quad));
        click(&mut form, "#4");
        click(&mut form, "150%");
        let plan = form.draft.resolution.plan();
        assert_eq!(plan.grid(), Grid::Quad);
        assert_eq!(plan.primary(), 3);
        assert_eq!(plan.scales()[0], Scale::Large);
        click(&mut form, consent);
        assert_eq!(form.draft.resolution, Resolution::FullHd);
        assert_eq!(form.draft.rdp_options, Default::default());
    }
}
