//! Start page and its independent, virtualized session lists.
use super::*;
impl PtsrApp {
    pub(super) fn home(&mut self, ui: &mut Ui, lang: Language, p: Palette) {
        let t = |a, b| lang.text(a, b);
        let edit = self.ws.ready && !self.ws.offline;
        let changed = ui
            .horizontal(|ui| {
                let search = t("Быстрый поиск…", "Quick search…");
                let field = ui.add(
                    egui::TextEdit::singleline(&mut self.home_query)
                        .id(egui::Id::new("home-filter"))
                        .desired_width((ui.available_width() - 44.).max(40.))
                        .hint_text(search),
                );
                ui.ctx()
                    .accesskit_node_builder(field.id, |node| node.set_label(search));
                field.clone().on_hover_text(t(
                    "Имя, узел, логин, папка, #метка; протокол:ssh порт:22",
                    "Name, host, user, folder, #tag; proto:ssh port:22",
                ));
                let clear = t("Очистить поиск", "Clear search");
                let button = ui
                    .add_enabled(!self.home_query.is_empty(), Button::new("×"))
                    .on_hover_text(clear);
                ui.ctx()
                    .accesskit_node_builder(button.id, |node| node.set_label(clear));
                if button.clicked() {
                    self.home_query.clear();
                    field.request_focus();
                    true
                } else {
                    field.changed()
                }
            })
            .inner;
        let mut index = std::mem::take(&mut self.home_index);
        index.refresh(&self.ws, &self.home_query);
        let searching = !self.home_query.trim().is_empty();
        let compact = ui.available_width() < 500. || ui.available_height() < 370.;
        let mut scroll = ScrollArea::vertical().id_salt("home");
        if changed {
            scroll = scroll.vertical_scroll_offset(0.);
        }
        scroll.show(ui, |ui| {
            Frame::new()
                .inner_margin(if compact || searching {
                    egui::Margin::same(5)
                } else {
                    egui::Margin::symmetric(24, 12)
                })
                .show(ui, |ui| {
                    if !searching && !compact {
                        ui.horizontal(|ui| {
                            let logo = ui
                                .ctx()
                                .data_mut(|d| {
                                    d.get_temp::<egui::TextureHandle>(egui::Id::new("ptsr-logo"))
                                })
                                .unwrap_or_else(|| {
                                    let icon = crate::app_icon();
                                    let texture = ui.ctx().load_texture(
                                        "ptsr",
                                        egui::ColorImage::from_rgba_unmultiplied(
                                            [icon.width as usize, icon.height as usize],
                                            &icon.rgba,
                                        ),
                                        Default::default(),
                                    );
                                    ui.ctx().data_mut(|d| {
                                        d.insert_temp(egui::Id::new("ptsr-logo"), texture.clone())
                                    });
                                    texture
                                });
                            ui.image((logo.id(), egui::vec2(44., 44.)));
                            ui.label(RichText::new("PTSR").size(30.).strong());
                        });
                        ui.label(
                            RichText::new(t(
                                "ПТСР · Персональный Терминал Сессий и Ресурсов",
                                "Personal Terminal for Sessions and Resources",
                            ))
                            .color(rgb(p.muted)),
                        );
                        ui.label(t(
                            "PTSR — всё под контролем. Почти.",
                            "Keep calm and reconnect.",
                        ));
                        ui.add_space(8.0);
                    }
                    if !searching || self.ws.snapshot.profiles.is_empty() {
                        ui.horizontal_wrapped(|ui| {
                            if ui
                                .add_enabled(
                                    !self.ws.offline,
                                    Button::new(t(
                                        "▣ Локальный терминал",
                                        "▣ Start local terminal",
                                    ))
                                    .min_size([155.0, 34.0].into()),
                                )
                                .clicked()
                            {
                                self.ws.local();
                            }
                            if ui
                                .add_enabled(
                                    edit,
                                    Button::new(t("Новая сессия", "New session"))
                                        .min_size([105.0, 34.0].into()),
                                )
                                .clicked()
                            {
                                self.new_profile();
                            }
                            if ui
                                .add_enabled(
                                    edit,
                                    Button::new(t("Сменить тему", "Switch theme"))
                                        .min_size([105.0, 34.0].into()),
                                )
                                .clicked()
                            {
                                self.set_theme();
                            }
                        });
                        ui.add_space(8.0);
                    }
                    for (section, heading, rows) in [
                        (
                            "recent",
                            t("Недавние сессии", "Recent sessions"),
                            &index.recent,
                        ),
                        (
                            "favorites",
                            t("Избранные сессии", "Favorite sessions"),
                            &index.favorites,
                        ),
                        (
                            "saved",
                            t("Сохранённые сессии", "Saved sessions"),
                            &index.saved,
                        ),
                    ] {
                        if rows.is_empty() {
                            continue;
                        }
                        ui.strong(heading);
                        visible::rows(ui, rows.len(), None, |ui, i| {
                            let row = self.ws.snapshot.profiles[rows[i]].clone();
                            ui.push_id((section, &row.id), |ui| self.home_row(ui, &row, lang));
                        });
                        ui.add_space(8.);
                    }
                    if self.ws.snapshot.profiles.is_empty() {
                        ui.label(t(
                            "Создайте сессию через «Новая сессия»",
                            "Create a session with ‘New session’",
                        ));
                    } else if index.saved.is_empty() {
                        ui.label(t("Нет совпадений", "No matches"));
                    }
                });
        });
        self.home_index = index;
    }
    fn home_row(&mut self, ui: &mut Ui, p: &ProfileMeta, lang: Language) {
        let mut label = format!("{}    {}@{}:{}", p.name, p.username, p.host, p.port);
        if let Some(ms) = self.ws.durations.get(&p.id) {
            // Last-known session length, from the moment the session connected.
            label.push_str("    ");
            label.push_str(&crate::state::human_duration(ms, lang));
        }
        if ui
            .add_enabled(
                !self.ws.offline,
                crate::session_icons::row(ui, p.icon, p.protocol, &label).frame(false),
            )
            .on_disabled_hover_text(lang.text("Служба отключена", "Backend disconnected"))
            .clicked()
        {
            self.pick_profile(&p.id, true);
        }
    }
}
