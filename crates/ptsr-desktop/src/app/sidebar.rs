use super::*;
mod drag;
mod index;
mod sftp;
use eframe::egui::{Align, Align2, FontId, Pos2, Rect, StrokeKind};
pub(super) use index::{HomeIndex, TreeIndex};

/// Drag payload for moving a saved connection or a whole folder in the tree,
/// and for pulling one remote file down into the local folder pane.
#[derive(Clone)]
pub(super) enum DragNode {
    Profile(String),
    Folder(String),
    /// A file row of the remote listing: pulling it to the local pane proposes
    /// a download, and the transfer dialog still asks before anything is sent.
    RemoteFile {
        pane: PaneId,
        root: String,
        folder: std::path::PathBuf,
        dir: String,
        name: String,
    },
}

/// What a rendered row stands for, in display order, so arrow keys can move
/// between exactly the rows the user can see.
#[derive(Clone)]
enum TreeItem {
    Folder(String),
    Profile { id: String, folder: String },
}
type TreeNav = Vec<(egui::Id, Rect, TreeItem)>;

impl PtsrApp {
    pub(super) fn sidebar_ui(&mut self, ui: &mut Ui, lang: Language, p: Palette) {
        let t = |a, b| lang.text(a, b);
        let can_files = self.ws.active_tab().is_some_and(Tab::connected_ssh);
        ui.horizontal_top(|ui| {
            let h = ui.available_height();
            if self.ws.snapshot.settings.interface != ptsr_model::Interface::Workspace
                || self.narrow
            {
                Frame::new()
                    .fill(rgb(p.toolbar_bg))
                    .inner_margin(3)
                    .show(ui, |ui| {
                        ui.set_min_height((h - 6.0).max(0.0));
                        ui.vertical(|ui| {
                            if ui
                                .add_sized([28.0, 28.0], Button::new("▤").selected(!self.files))
                                .on_hover_text(t("Сессии", "Sessions"))
                                .clicked()
                            {
                                self.files = false;
                            }
                            if can_files
                                && ui
                                    .add_sized([28.0, 28.0], Button::new("⇅").selected(self.files))
                                    .on_hover_text("SFTP")
                                    .clicked()
                            {
                                self.open_files();
                            }
                        });
                    });
            }
            ui.vertical(|ui| {
                ui.set_min_width(ui.available_width());
                if self.files && can_files {
                    self.sftp(ui, lang);
                } else {
                    self.tree(ui, lang, p);
                }
            });
        });
    }
    fn group_menu(&mut self, ui: &mut Ui, lang: Language) {
        use crate::forms::protocol_name;
        let t = |a, b| lang.text(a, b);
        let groups = &self.ws.snapshot.dynamic_groups;
        if self
            .active_group
            .as_ref()
            .is_some_and(|g| !groups.contains(g))
        {
            self.active_group = None;
        }
        let mut remove = None;
        ui.menu_button(t("Группы", "Groups"), |ui| {
            if ui.button(t("Без группы", "No group filter")).clicked() {
                self.active_group = None;
                ui.close();
            }
            ScrollArea::vertical().max_height(180.).show(ui, |ui| {
                for g in groups {
                    let label = format!("{} · {} #{}", g.name, protocol_name(g.protocol), g.tag);
                    if ui
                        .selectable_label(self.active_group.as_ref() == Some(g), label)
                        .clicked()
                    {
                        self.active_group = Some(g.clone());
                        ui.close();
                    }
                }
            });
            ui.separator();
            if ui
                .add_enabled(
                    groups.len() < ptsr_model::DynamicGroup::LIMIT && self.group_draft.is_none(),
                    Button::new(t("Создать группу", "Create group")),
                )
                .clicked()
            {
                self.group_draft = Some(Default::default());
                ui.close();
            }
            if let Some(g) = &self.active_group
                && ui
                    .button(t("Удалить группу", "Delete group"))
                    .on_hover_text(t(
                        "Подключения останутся в книге",
                        "Keep all saved sessions",
                    ))
                    .clicked()
            {
                remove = Some(g.clone());
                ui.close();
            }
        });
        if let Some(group) = remove {
            self.ws.send(Command::RemoveDynamicGroup(group));
        }
    }

    fn group_form(&mut self, ui: &mut Ui, lang: Language) {
        let t = |a, b| lang.text(a, b);
        if let Some(g) = &self.active_group {
            ui.label(format!(
                "{} · {} #{}",
                g.name,
                crate::forms::protocol_name(g.protocol),
                g.tag
            ));
        }
        let Some(draft) = &mut self.group_draft else {
            return;
        };
        ui.label(t("Имя группы", "Group name"));
        ui.add(
            egui::TextEdit::singleline(&mut draft.name)
                .id_salt("group-name")
                .desired_width(f32::INFINITY)
                .char_limit(48),
        );
        ui.label(t("Метка", "Tag"));
        ui.add(
            egui::TextEdit::singleline(&mut draft.tag)
                .id_salt("group-tag")
                .desired_width(f32::INFINITY),
        );
        ui.horizontal_wrapped(|ui| {
            for protocol in [Protocol::Ssh, Protocol::Rdp, Protocol::Telnet] {
                ui.selectable_value(
                    &mut draft.protocol,
                    protocol,
                    crate::forms::protocol_name(protocol),
                );
            }
        });
        let group = ptsr_model::DynamicGroup {
            name: draft.name.trim().to_owned(),
            tag: draft
                .tag
                .trim()
                .trim_start_matches('#')
                .trim_start()
                .to_lowercase(),
            protocol: draft.protocol,
        };
        let valid = group.can_add_to(&self.ws.snapshot.dynamic_groups);
        if !valid && !group.name.is_empty() && !group.tag.is_empty() {
            ui.label(t(
                "Нужно уникальное имя и метка до 24 знаков",
                "Use a unique name and a tag up to 24 characters",
            ));
        }
        ui.horizontal_wrapped(|ui| {
            if ui
                .add_enabled(valid, Button::new(t("Сохранить группу", "Save group")))
                .clicked()
                && self.ws.send(Command::AddDynamicGroup(group))
                || ui.button(t("Отмена", "Cancel")).clicked()
            {
                self.group_draft = None;
            }
        });
    }

    fn tree(&mut self, ui: &mut Ui, lang: Language, p: Palette) {
        let t = |a, b| lang.text(a, b);
        ui.add_space(4.0);
        let heading = ui
            .horizontal_wrapped(|ui| {
                let rect = ui.strong(t("Сессии пользователя", "User sessions")).rect;
                ui.toggle_value(&mut self.favorites_only, t("Избранное", "Favorites"))
                    .on_hover_text(t(
                        "Только избранные. Добавить через меню подключения",
                        "Show favorites only. Add from the session menu",
                    ));
                self.group_menu(ui, lang);
                rect
            })
            .inner;
        self.group_form(ui, lang);
        let mut collapse = false;
        ui.horizontal(|ui| {
            let mut filter = ui
                .add(
                    egui::TextEdit::singleline(&mut self.query)
                        .id(egui::Id::new("session-filter"))
                        .hint_text(t("Фильтр сессий…", "Filter sessions…"))
                        .desired_width((ui.available_width() - 62.0).max(35.0)),
                )
                .on_hover_text(t(
                    "Имя, узел, логин, папка, #метка; протокол:ssh порт:22",
                    "Name, host, user, folder, #tag; proto:ssh port:22",
                ));
            ui.ctx().accesskit_node_builder(filter.id, |node| {
                node.set_label(t("Фильтр сессий", "Filter sessions"));
            });
            crate::forms::plain_text_value(ui, &mut filter, &mut self.query);
            if square(ui, "+", t("Раскрыть все", "Expand all"), true).clicked() {
                self.folded.clear();
            }
            if square(ui, "−", t("Свернуть все", "Collapse all"), true).clicked() {
                collapse = true;
            }
        });
        ui.separator();
        let query = self.query.trim().to_lowercase();
        let mut index = std::mem::take(&mut self.book_index);
        index.refresh(
            self.ws.book_epoch,
            &self.ws.snapshot,
            query,
            self.favorites_only.then_some(&self.ws.snapshot.favorites),
            self.active_group.as_ref(),
        );
        if collapse {
            self.folded.clone_from(&index.paths);
        }
        let list = &index.list;
        let root_profiles = &index.root_profiles;
        let mut nav: TreeNav = Vec::new();
        let scroll = ScrollArea::vertical()
            .auto_shrink([false, false])
            .id_salt("session-tree")
            .max_height((ui.available_height() - 72.0).max(22.0))
            .show(ui, |ui| {
                ui.spacing_mut().item_spacing.y = 0.0;
                let rows = TreeRows {
                    query: &index.query,
                    profiles: list,
                    children: &index.children,
                    lang,
                };
                for f in &index.roots {
                    self.folder_row(ui, f, 0, &rows, &mut nav);
                }
                self.profile_group(ui, root_profiles, 0, lang, &mut nav);
                if root_profiles.is_empty() && list.values().all(Vec::is_empty) {
                    ui.label(
                        RichText::new(t("Нет подходящих сессий", "No matching sessions"))
                            .color(rgb(p.muted)),
                    );
                }
                // Rows are all laid out now: arrow keys can walk this exact list.
                self.tree_keys(ui, &nav);
            });
        self.book_index = index;
        self.tree_drag(ui, lang, p, &nav, heading, scroll);
        self.tree_keys(ui, &nav);
        if let Some((id, mods)) = self.pending_click.take() {
            // nav contains only rendered widgets. Resolve a range against the
            // filtered index instead; Ctrl toggles never need the full order.
            let visible = if mods.extend && !mods.toggle {
                let filtered = self.favorites_only
                    || self.active_group.is_some()
                    || !self.book_index.query.is_empty();
                self.book_index.selection_order(
                    &self.ws.snapshot.profiles,
                    (!filtered).then_some(&self.folded),
                )
            } else {
                Vec::new()
            };
            self.ws.pick_click(&visible, &id, mods);
        }
        ui.separator();
        if self.ws.selection.len() >= 2 {
            let label = format!(
                "{} ({})",
                t("Групповая правка", "Group edit"),
                self.ws.selection.len()
            );
            if ui
                .add_enabled(self.ws.ready && !self.ws.offline, Button::new(label))
                .on_hover_text(t(
                    "Изменить папку, метки, порт или шлюз у выделенных сессий",
                    "Change folder, tags, port or gateway of the selected sessions",
                ))
                .clicked()
            {
                self.open_group_edit();
            }
        }
        ui.horizontal_wrapped(|ui| {
            if ui
                .add_enabled(
                    self.ws.ready && !self.ws.offline,
                    Button::new(t("+ Папка", "+ Folder")),
                )
                .clicked()
            {
                self.dialog = Some(Dialog::Folder(if self.folder.is_empty() {
                    String::new()
                } else {
                    format!("{}/", self.folder)
                }));
            }
            if let Some(p) = self.ws.profile().filter(|_| !self.ws.offline).cloned() {
                if ui.button(t("Правка", "Edit")).clicked() {
                    self.dialog = Some(Dialog::Profile(ProfileForm::new(
                        Some(p.clone()),
                        String::new(),
                    )));
                }
                if ui.button(t("Удалить", "Delete")).clicked() {
                    self.dialog = Some(Dialog::DeleteProfile(p));
                }
            } else if !self.folder.is_empty() {
                // The same two actions as the folder context menu, for discoverability.
                if ui
                    .add_enabled(
                        self.ws.ready && !self.ws.offline,
                        Button::new(t("Правка", "Edit")),
                    )
                    .clicked()
                {
                    self.dialog = Some(Dialog::RenameFolder {
                        path: self.folder.clone(),
                        name: self
                            .folder
                            .rsplit('/')
                            .next()
                            .unwrap_or(&self.folder)
                            .to_owned(),
                    });
                }
                if ui
                    .add_enabled(
                        self.ws.ready && !self.ws.offline,
                        Button::new(t("Удалить", "Delete")),
                    )
                    .clicked()
                {
                    self.dialog = Some(Dialog::delete_folder(&self.ws.snapshot, &self.folder));
                }
            }
        });
        ui.small(format!(
            "{}: {}",
            t("Сессии", "Sessions"),
            self.ws.snapshot.profiles.len()
        ));
    }
    /// Open the batch editor for the current multi-selection. Needs at least two
    /// rows: a single connection has the full editor already.
    fn open_group_edit(&mut self) {
        if self.ws.selection.is_empty() {
            return;
        }
        let selected: Vec<ProfileMeta> = self.ws.selected_profiles().into_iter().cloned().collect();
        if selected.len() < 2 {
            return;
        }
        self.dialog = Some(Dialog::GroupEdit(crate::forms::GroupEditForm::new(
            &selected,
            &self.ws.snapshot.profiles,
        )));
    }
    /// Move one connection to `folder` (empty = root). A no-op drop sends
    /// nothing; a name already present in the target folder is refused here
    /// with a readable message and the store enforces the same rule.
    fn drop_profile(&mut self, id: &str, folder: &str, lang: Language) {
        let Some(p) = self
            .ws
            .snapshot
            .profiles
            .iter()
            .find(|p| p.id == id)
            .cloned()
        else {
            return;
        };
        if p.folder == folder {
            return;
        }
        let clash = self
            .ws
            .snapshot
            .profiles
            .iter()
            .any(|o| o.id != id && o.folder == folder && o.name == p.name);
        if clash {
            let target = if folder.is_empty() {
                lang.text("Корень", "Root")
            } else {
                folder
            };
            self.ws.notice = match lang {
                Language::Ru => format!(
                    "В папке «{target}» уже есть подключение «{}». Переименуйте одно из них.",
                    p.name
                ),
                Language::En => format!(
                    "The folder “{target}” already has a connection named “{}”. Rename one of them.",
                    p.name
                ),
            };
            return;
        }
        if self.ws.send(Command::MoveProfile {
            id: id.into(),
            folder: folder.into(),
        }) {
            self.ws.pick(id);
            self.folded.remove(folder);
            self.folder = folder.into();
        }
    }
    /// Drop a dragged folder onto another folder (or the tree root). The store
    /// refuses a move into its own subtree or onto a taken name; those refusals
    /// are shown here without sending a command that could not succeed.
    pub(super) fn drop_folder(&mut self, from: &str, parent: &str, lang: Language) {
        if from.is_empty() || self.ws.offline {
            return;
        }
        let name = from.rsplit('/').next().unwrap_or(from);
        let current = from.rsplit_once('/').map_or("", |(p, _)| p);
        if current == parent {
            return;
        }
        let target = if parent.is_empty() {
            name.to_owned()
        } else {
            format!("{parent}/{name}")
        };
        let notice = if parent == from
            || parent
                .strip_prefix(from)
                .is_some_and(|rest| rest.starts_with('/'))
        {
            Some(match lang {
                Language::Ru => "Папку нельзя переместить внутрь неё самой.".to_owned(),
                Language::En => "A folder cannot be moved inside itself.".to_owned(),
            })
        } else if self.ws.snapshot.folders.iter().any(|f| f == &target)
            || self.ws.snapshot.folders.iter().any(|f| {
                f.strip_prefix(&format!("{target}/"))
                    .is_some_and(|rest| !rest.is_empty())
            })
        {
            Some(match lang {
                Language::Ru => {
                    format!("Папка «{target}» уже существует. Переименуйте одну из них.")
                }
                Language::En => {
                    format!("The folder “{target}” already exists. Rename one of them.")
                }
            })
        } else {
            None
        };
        if let Some(text) = notice {
            self.ws.notice = text;
            return;
        }
        if self.ws.send(Command::MoveFolder {
            path: from.into(),
            parent: parent.into(),
        }) {
            // The selection follows the moved subtree instead of pointing at a
            // path that no longer exists.
            let follow = |path: &str| -> String {
                if path == from || path.strip_prefix(from).is_some_and(|r| r.starts_with('/')) {
                    format!("{target}{}", &path[from.len()..])
                } else {
                    path.to_owned()
                }
            };
            let folder = follow(&self.folder);
            self.folder = folder;
            self.folded = self.folded.iter().map(|p| follow(p)).collect();
        }
    }
    /// Arrow keys walk exactly the rows drawn this frame. Moving selects the row
    /// like a click does and never connects; Right/Left expand or collapse a
    /// folder, and Left on an already collapsed row steps to its parent folder.
    fn tree_keys(&mut self, ui: &mut Ui, nav: &TreeNav) {
        let Some(index) = nav
            .iter()
            .position(|(id, ..)| ui.memory(|m| m.has_focus(*id)))
        else {
            return;
        };
        if !ui.memory(|m| m.is_above_modal_layer(ui.layer_id())) {
            return;
        }
        let press = |ui: &mut Ui, key: Key| consume_plain_key(ui, key, true);
        // egui moves keyboard focus geometrically on arrow keys; keep it here.
        let keep = |ui: &mut Ui, id: egui::Id| {
            ui.memory_mut(|m| {
                m.request_focus(id);
                m.move_focus(egui::FocusDirection::None);
            });
        };
        let row_id = nav[index].0;
        let filtered =
            self.favorites_only || self.active_group.is_some() || !self.query.trim().is_empty();
        if let TreeItem::Folder(path) = &nav[index].2
            && !filtered
        {
            if press(ui, Key::ArrowRight) {
                self.folded.remove(path);
                keep(ui, row_id);
                return;
            }
            if !self.folded.contains(path) && press(ui, Key::ArrowLeft) {
                self.folded.insert(path.clone());
                keep(ui, row_id);
                return;
            }
        }
        let target = if press(ui, Key::ArrowDown) {
            Some((index + 1).min(nav.len() - 1))
        } else if press(ui, Key::ArrowUp) {
            Some(index.saturating_sub(1))
        } else if press(ui, Key::Home) {
            Some(0)
        } else if press(ui, Key::End) {
            Some(nav.len() - 1)
        } else if press(ui, Key::ArrowLeft) {
            tree_parent(nav, &nav[index].2)
        } else {
            None
        };
        let Some(target) = target.filter(|t| *t != index) else {
            return;
        };
        let (id, rect, item) = &nav[target];
        ui.scroll_to_rect_animation(
            *rect,
            Some(Align::Center),
            egui::style::ScrollAnimation::none(),
        );
        keep(ui, *id);
        match item {
            TreeItem::Folder(path) => {
                self.folder.clone_from(path);
                self.ws.unpick();
            }
            TreeItem::Profile { id, folder } => {
                self.folder.clone_from(folder);
                self.ws.pick(id);
            }
        }
    }
    fn folder_row(
        &mut self,
        ui: &mut Ui,
        path: &str,
        depth: usize,
        rows: &TreeRows<'_>,
        nav: &mut TreeNav,
    ) {
        let TreeRows {
            query,
            profiles,
            children,
            lang,
        } = *rows;
        let filtered = self.favorites_only || self.active_group.is_some() || !query.is_empty();
        let expanded = filtered || !self.folded.contains(path);
        ui.push_id(path, |ui| {
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 3.;
                if depth != 0 {
                    indent(ui, depth);
                }
                if square(
                    ui,
                    if expanded { "−" } else { "+" },
                    if expanded {
                        lang.text("Свернуть", "Collapse")
                    } else {
                        lang.text("Раскрыть", "Expand")
                    },
                    !filtered,
                )
                .clicked()
                {
                    if expanded {
                        self.folded.insert(path.into());
                    } else {
                        self.folded.remove(path);
                    }
                }
                let name = path.rsplit('/').next().unwrap_or(path);
                let selected = self.folder == path && self.ws.selected.is_none();
                let response = tree_button(ui, format!("▱ {name}"), selected);
                response.dnd_set_drag_payload(DragNode::Folder(path.into()));
                nav.push((response.id, response.rect, TreeItem::Folder(path.into())));
                let editable = self.ws.ready && !self.ws.offline;
                response.context_menu(|ui| {
                    if ui
                        .add_enabled(
                            editable,
                            Button::new(lang.text("Новая папка внутри", "New folder inside")),
                        )
                        .clicked()
                    {
                        self.dialog = Some(Dialog::Folder(format!("{path}/")));
                        ui.close();
                    }
                    if ui
                        .add_enabled(
                            editable,
                            Button::new(lang.text("Переименовать…", "Rename…")),
                        )
                        .clicked()
                    {
                        self.dialog = Some(Dialog::RenameFolder {
                            path: path.into(),
                            name: name.into(),
                        });
                        ui.close();
                    }
                    if ui
                        .add_enabled(
                            editable,
                            Button::new(lang.text("Метки папки…", "Folder tags…")),
                        )
                        .clicked()
                    {
                        let tags = self.ws.snapshot.folder_tags.get(path);
                        self.dialog = Some(Dialog::FolderTags {
                            path: path.into(),
                            text: tags.map(|t| t.join(", ")).unwrap_or_default(),
                        });
                        ui.close();
                    }
                    // Copies the folder, its subfolders and connections beside the
                    // original under a free "… (copy)" name; the source is untouched.
                    if ui
                        .add_enabled(
                            editable,
                            Button::new(lang.text("Дублировать папку", "Duplicate folder")),
                        )
                        .clicked()
                    {
                        self.ws.send(Command::DuplicateFolder(path.into()));
                        ui.close();
                    }
                    if ui
                        .add_enabled(
                            editable,
                            Button::new(lang.text("Удалить папку…", "Delete folder…")),
                        )
                        .clicked()
                    {
                        self.dialog = Some(Dialog::delete_folder(&self.ws.snapshot, path));
                        ui.close();
                    }
                });
                if !filtered && row_key(ui, &response, Key::Enter) {
                    if expanded {
                        self.folded.insert(path.into());
                    } else {
                        self.folded.remove(path);
                    }
                }
                if editable && row_key(ui, &response, Key::F2) {
                    self.dialog = Some(Dialog::RenameFolder {
                        path: path.into(),
                        name: name.into(),
                    });
                }
                if editable && row_key(ui, &response, Key::Delete) {
                    self.dialog = Some(Dialog::delete_folder(&self.ws.snapshot, path));
                }
                if response.clicked() || response.secondary_clicked() {
                    if response.clicked() {
                        response.request_focus();
                    }
                    self.folder = path.into();
                    self.ws.unpick();
                }
            })
        });
        if expanded {
            if let Some(folders) = children.get(path) {
                for child in folders {
                    self.folder_row(ui, child, depth + 1, rows, nav);
                }
            }
            if let Some(profiles) = profiles.get(path) {
                self.profile_group(ui, profiles, depth + 1, lang, nav);
            }
        }
    }
    fn profile_group(
        &mut self,
        ui: &mut Ui,
        indices: &[usize],
        depth: usize,
        lang: Language,
        nav: &mut TreeNav,
    ) {
        let selected = self.ws.selected.as_ref().and_then(|id| {
            indices
                .iter()
                .position(|&i| self.ws.snapshot.profiles[i].id == *id)
        });
        visible::rows(ui, indices.len(), selected, |ui, i| {
            let p = self.ws.snapshot.profiles[indices[i]].clone();
            self.profile_row(ui, &p, depth, lang, nav);
        });
    }
    fn profile_row(
        &mut self,
        ui: &mut Ui,
        p: &ProfileMeta,
        depth: usize,
        lang: Language,
        nav: &mut TreeNav,
    ) {
        use crate::forms::protocol_name;
        ui.push_id(&p.id, |ui| {
            // A row can be dragged onto a folder row (or the empty tree area)
            // to move the connection; a plain click still selects it.

            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x=3.;
                if depth!=0 {indent(ui,depth);}
                ui.add_space(18.0);
                let target = format!(
                    "{} · {}@{}:{}",
                    protocol_name(p.protocol),
                    p.username,
                    p.host,
                    p.port
                );
                let is_selected = self.ws.selection.contains(&p.id);
                let response=ui.add(crate::session_icons::row(ui,p.icon,p.protocol,&p.name).selected(is_selected).frame_when_inactive(is_selected).sense(Sense::click_and_drag())).on_hover_text(target);
                if self.ws.snapshot.favorites.contains(&p.id) {
                    ui.painter().text(
                        response.rect.left_center() - egui::vec2(10.0, 0.0),
                        egui::Align2::CENTER_CENTER,
                        "★",
                        egui::FontId::proportional(14.0),
                        ui.visuals().text_color(),
                    );
                }
                response.dnd_set_drag_payload(DragNode::Profile(p.id.clone()));
                nav.push((
                    response.id,
                    response.rect,
                    TreeItem::Profile {
                        id: p.id.clone(),
                        folder: p.folder.clone(),
                    },
                ));
                let enter = response.enabled() && response.has_focus() && ui.input_mut(|input| {
                    let initial_press = input.events.iter().any(|event| matches!(event,
                        egui::Event::Key { key: Key::Enter, pressed: true, repeat: false, modifiers, .. }
                            if *modifiers == egui::Modifiers::NONE));
                    if initial_press { input.consume_key(egui::Modifiers::NONE, Key::Enter); }
                    initial_press
                });
                if response.double_clicked() || enter || response.clicked() {
                    response.request_focus();
                    self.folder.clone_from(&p.folder);
                    let mods = ui.input(|i| crate::state::ClickMods {
                        toggle: i.modifiers.command || i.modifiers.ctrl,
                        extend: i.modifiers.shift,
                    });
                    if (mods.toggle || mods.extend) && !response.double_clicked() && !enter {
                        // The full drawn row order is only known once the tree is
                        // laid out; resolve the range at the end of this frame.
                        self.pending_click = Some((p.id.clone(), mods));
                    } else {
                        self.pick_profile(&p.id, response.double_clicked() || enter);
                    }
                }
                response.context_menu(|ui| {
                    if ui
                        .add_enabled(
                            !self.ws.offline,
                            Button::new(lang.text("Подключить", "Connect")),
                        )
                        .clicked()
                    {
                        self.pick_profile(&p.id, true);
                        ui.close();
                    }
                    if ui
                        .add_enabled(
                            !self.ws.offline,
                            Button::new(lang.text("Редактировать", "Edit")),
                        )
                        .clicked()
                    {
                        self.dialog = Some(Dialog::Profile(ProfileForm::new(
                            Some(p.clone()),
                            String::new(),
                        )));
                        ui.close();
                    }
                    let favorite = self.ws.snapshot.favorites.contains(&p.id);
                    let action = if favorite {
                        lang.text("Убрать из избранного", "Remove from favorites")
                    } else {
                        lang.text("В избранное", "Add to favorites")
                    };
                    if ui
                        .add_enabled(self.ws.ready && !self.ws.offline, Button::new(action))
                        .clicked()
                    {
                        self.ws.send(Command::SetFavorite {
                            id: p.id.clone(),
                            enabled: !favorite,
                        });
                        ui.close();
                    }
                    // A copy keeps its own saved password (re-bound inside the
                    // store) and lands under a free "… (copy)" name.
                    if ui
                        .add_enabled(
                            !self.ws.offline,
                            Button::new(lang.text("Дублировать", "Duplicate")),
                        )
                        .clicked()
                    {
                        self.ws.send(Command::DuplicateProfile(p.id.clone()));
                        ui.close();
                    }
                    // A template copies the settings, not the destination: the
                    // new profile starts with an empty name, host and password.
                    if ui
                        .add_enabled(
                            !self.ws.offline,
                            Button::new(lang.text("Создать по образцу", "New from template")),
                        )
                        .clicked()
                    {
                        self.dialog = Some(Dialog::Profile(ProfileForm::from_template(p)));
                        ui.close();
                    }
                    if ui
                        .add_enabled(
                            !self.ws.offline,
                            Button::new(lang.text("Удалить", "Delete")),
                        )
                        .clicked()
                    {
                        self.dialog = Some(Dialog::DeleteProfile(p.clone()));
                        ui.close();
                    }
                });
                // The same two keys the folder rows already honour work on a
                // connection row, including one the arrows just moved to.
                let editable = self.ws.ready && !self.ws.offline;
                if editable && row_key(ui, &response, Key::F2) {
                    self.dialog = Some(Dialog::Profile(ProfileForm::new(
                        Some(p.clone()),
                        String::new(),
                    )));
                }
                if editable && row_key(ui, &response, Key::Delete) {
                    self.dialog = Some(Dialog::DeleteProfile(p.clone()));
                }
            });
        });
    }
}
struct TreeRows<'a> {
    query: &'a str,
    profiles: &'a BTreeMap<String, Vec<usize>>,
    children: &'a BTreeMap<String, Vec<String>>,
    lang: Language,
}
fn indent(ui: &mut Ui, depth: usize) {
    ui.add_space((depth.min(12) * 10) as f32);
}
fn fresh_plain_key(ui: &mut Ui, key: Key) -> bool {
    consume_plain_key(ui, key, false)
}
fn consume_plain_key(ui: &mut Ui, key: Key, allow_repeat: bool) -> bool {
    ui.input_mut(|input| {
        let before = input.events.len();
        input.events.retain(|event| {
            !matches!(
                event,
                egui::Event::Key { key: k, pressed: true, repeat, modifiers, .. }
                    if *k == key && *modifiers == egui::Modifiers::NONE && (allow_repeat || !repeat)
            )
        });
        input.events.len() != before
    })
}
fn row_key(ui: &mut Ui, r: &egui::Response, key: Key) -> bool {
    r.enabled()
        && r.has_focus()
        && ui.memory(|m| m.is_above_modal_layer(ui.layer_id()))
        && fresh_plain_key(ui, key)
}
fn tree_button(ui: &mut Ui, label: String, selected: bool) -> egui::Response {
    ui.add_sized(
        [ui.available_width().max(18.0), 24.0],
        Button::new((label, egui::Atom::grow()))
            .selected(selected)
            .frame(false)
            .truncate()
            // A folder row can be dragged onto another folder (or the empty area)
            // exactly like a connection row; a plain click still only selects.
            .sense(Sense::click_and_drag()),
    )
}
fn square(ui: &mut Ui, label: &str, tip: &str, enabled: bool) -> egui::Response {
    ui.add_enabled(
        enabled,
        Button::new(label)
            .min_size([17.0, 17.0].into())
            .corner_radius(0),
    )
    .on_hover_text(tip)
}
fn folder_paths(folders: &[String], profiles: &[ProfileMeta]) -> (HashSet<String>, Vec<String>) {
    let mut paths = HashSet::new();
    for path in folders
        .iter()
        .map(String::as_str)
        .chain(profiles.iter().map(|p| p.folder.as_str()))
    {
        let mut partial = String::new();
        for part in path.split('/').filter(|x| !x.is_empty()).take(32) {
            if !partial.is_empty() {
                partial.push('/');
            }
            partial.push_str(part);
            paths.insert(partial.clone());
        }
    }
    let mut roots = paths
        .iter()
        .filter(|p| !p.contains('/'))
        .cloned()
        .collect::<Vec<_>>();
    roots.sort();
    (paths, roots)
}
/// Number of stored sessions and folders inside `path` (the folder itself counts).
pub(super) fn folder_usage(
    folders: &[String],
    profiles: &[ProfileMeta],
    path: &str,
) -> (usize, usize) {
    let (paths, _) = folder_paths(folders, profiles);
    (
        profiles
            .iter()
            .filter(|p| folder_within(&p.folder, path))
            .count(),
        paths.iter().filter(|p| folder_within(p, path)).count(),
    )
}
/// `path` equals `parent` or lies below it; both are `/`-joined, no trailing slash.
pub(super) fn folder_within(path: &str, parent: &str) -> bool {
    path == parent
        || path
            .strip_prefix(parent)
            .is_some_and(|rest| rest.starts_with('/'))
}
/// Where the selection moves when `from` is renamed to its last segment `name`.
pub(super) fn folder_after_rename(path: &str, from: &str, name: &str) -> String {
    if !folder_within(path, from) {
        return path.into();
    }
    let parent = from.rsplit_once('/').map_or("", |(p, _)| p);
    let to = if parent.is_empty() {
        name.into()
    } else {
        format!("{parent}/{name}")
    };
    format!("{to}{}", &path[from.len()..])
}
/// Where the selection moves when the `gone` subtree is deleted: to its parent.
pub(super) fn folder_after_delete(path: &str, gone: &str) -> String {
    if !folder_within(path, gone) {
        return path.into();
    }
    gone.rsplit_once('/')
        .map_or_else(String::new, |(p, _)| p.into())
}
fn remote_basename(name: &str) -> bool {
    !matches!(name, "" | "." | "..")
        && !name.contains(['/', '\\'])
        && !name.chars().any(char::is_control)
}
pub(super) fn remote_join(path: &str, name: &str) -> String {
    format!("{}/{name}", path.trim_end_matches('/'))
}
fn remote_parent(path: &str) -> String {
    match path.trim_end_matches('/').rsplit_once('/') {
        Some(("", _)) => "/".into(),
        Some((p, _)) => p.into(),
        None if path.starts_with('/') => "/".into(),
        None => "..".into(),
    }
}
/// Where a drop lands: the innermost folder row under the pointer, else the
/// directory the listing currently shows. A row drawn on top (nested branch)
/// wins over the row drawn before it.
pub(super) fn drop_dir(targets: &[(Rect, String)], pointer: Pos2, listed: &str) -> String {
    targets
        .iter()
        .rev()
        .find(|(r, _)| r.contains(pointer))
        .map(|(_, d)| d.clone())
        .unwrap_or_else(|| listed.to_owned())
}

/// The row a Left arrow steps to: the folder that contains `item`.
fn tree_parent(nav: &TreeNav, item: &TreeItem) -> Option<usize> {
    let parent = match item {
        TreeItem::Folder(path) => path.rsplit_once('/').map(|(p, _)| p.to_owned())?,
        TreeItem::Profile { folder, .. } if !folder.is_empty() => folder.clone(),
        TreeItem::Profile { .. } => return None,
    };
    nav.iter()
        .position(|(_, _, row)| matches!(row, TreeItem::Folder(p) if p == &parent))
}
