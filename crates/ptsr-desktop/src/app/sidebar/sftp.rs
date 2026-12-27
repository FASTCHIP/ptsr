//! File listing and transfer controls, separate from the connection book.
use super::*;
use crate::state::{compact_size, progress_label};
use ptsr_model::{TransferKind, TransferState};

/// Bound the displayed suffix without changing the path used by the transfer.
fn sync_tail(path: &str, limit: usize) -> String {
    let (mut text, suffix) = match path.char_indices().rev().nth(limit) {
        Some((i, c)) => (String::from("…"), &path[i + c.len_utf8()..]),
        None => (String::new(), path),
    };
    text.extend(suffix.chars().map(|c| {
        if c.is_control() || matches!(c, '\u{061c}' | '\u{200e}' | '\u{200f}' | '\u{2028}'..='\u{202e}' | '\u{2066}'..='\u{2069}') {
            char::REPLACEMENT_CHARACTER
        } else {
            c
        }
    }));
    text
}
impl PtsrApp {
    pub(in crate::app) fn sftp(&mut self, ui: &mut Ui, lang: Language) {
        let t = |a, b| lang.text(a, b);
        ui.add_space(4.0);
        let Some(pane) = self
            .ws
            .active
            .filter(|id| self.ws.tab(*id).is_some_and(Tab::connected_ssh))
        else {
            ui.label(t(
                "Откройте подключённую SSH-сессию для просмотра файлов.",
                "Open a connected SSH session to browse its files.",
            ));
            return;
        };
        let Some(tab) = self.ws.tab_mut(pane) else {
            return;
        };
        let remote = &mut tab.sftp;
        let delete_marked = ui.horizontal(|ui| {
            ui.strong("SFTP");
            let count = remote.marked.len();
            let title = format!("{} ({count})", t("Удалить", "Delete"));
            let button = ui.add_enabled(count > 0 && remote.listing_ready() && remote.removing.is_none(), Button::new(title).truncate());
            button.on_hover_text(t("Ctrl — выбрать по одному, Shift — диапазон. Delete — удалить после подтверждения.", "Ctrl toggles a row, Shift selects a range. Delete asks for confirmation.")).clicked()
        }).inner;
        let mut pull: Option<(String, String, std::path::PathBuf)> = None;
        let mut request = None;
        let address_rect = ui
            .horizontal(|ui| {
                if square(
                    ui,
                    "↑",
                    t("Родительская папка", "Parent directory"),
                    !remote.path.is_empty(),
                )
                .clicked()
                {
                    request = Some(remote_parent(&remote.path));
                }
                let mut address = ui.add(
                    egui::TextEdit::singleline(&mut remote.address)
                        .desired_width((ui.available_width() - 29.0).max(20.0)),
                );
                ui.ctx().accesskit_node_builder(address.id, |node| {
                    node.set_label(t("Путь к папке SFTP", "SFTP directory path"));
                });
                crate::forms::plain_text_value(ui, &mut address, &mut remote.address);
                if address.changed() {
                    remote.edit_address();
                    request = None;
                }
                let refresh = square(
                    ui,
                    "↻",
                    t("Открыть путь / обновить", "Open path / refresh"),
                    true,
                )
                .clicked();
                if refresh || (address.lost_focus() && fresh_plain_key(ui, Key::Enter)) {
                    request = Some(remote.address.clone());
                }
                address.rect
            })
            .inner;
        if remote.pending.is_some() {
            ui.small(t("Запрос каталога…", "Directory requested…"));
        }
        if !remote.list_error.is_empty() {
            crate::forms::warning(ui, &remote.list_error);
        }
        if !remote.message.is_empty() {
            // Bound even a long server path. A multi-line status must not
            // push the file list out of a compact sidebar.
            ui.add(egui::Label::new(&remote.message).truncate())
                .on_hover_text(&remote.message);
        }
        let path = remote.path.clone();
        let enable_transfer = remote.listing_ready();
        let mut transfer = None;
        #[cfg(windows)]
        let mut prepare = false;
        let mut cancel = None;
        let mut pause = None;
        let mut list = Listing {
            pane,
            action: delete_marked.then_some(FileAction::Delete(None)),
            ..Default::default()
        };
        let mut compare = None;
        ui.horizontal_wrapped(|ui| {
            if ui
                .add_enabled(
                    enable_transfer && remote.marked.len() < 2,
                    raised(t("↑ Загрузить", "↑ Upload")),
                )
                .clicked()
            {
                let dir = remote
                    .selection
                    .as_ref()
                    .map_or_else(|| path.clone(), |(d, _)| d.clone());
                transfer = Some((dir, None));
            }
            if ui
                .add_enabled(
                    enable_transfer && remote.selection.as_ref().is_some_and(|(_, n)| n.is_some()),
                    raised(t("↓ Скачать", "↓ Download")),
                )
                .clicked()
            {
                transfer = remote.selection.clone();
            }
            if ui
                .add_enabled(
                    enable_transfer && remote.selection.as_ref().is_some_and(|(_, n)| n.is_some()),
                    raised(t("Редактировать", "Edit text")),
                )
                .clicked()
                && let Some((dir, Some(name))) = &remote.selection
            {
                list.action = Some(FileAction::Edit(remote_join(dir, name)));
            }
        });
        #[cfg(windows)]
        if let Some(export) = &mut remote.export {
            if !export.show(ui, lang, &remote.transfers, &mut cancel) {
                remote.export = None;
            }
        } else {
            // Keep the row and its widget id stable when a file becomes
            // selected. Inserting a control on selection steals list focus.
            let can_prepare = enable_transfer
                && remote
                    .selection
                    .as_ref()
                    .is_some_and(|(_, name)| name.is_some());
            prepare = ui.add_enabled(can_prepare, raised(t("Для Проводника", "Prepare for Explorer")))
                .on_hover_text(t("Скачать временную копию, затем перетащить её в Проводник. Оригинал останется на сервере.", "Download a temporary copy, then drag it to Explorer. The original stays on the server."))
                .clicked();
        }
        // Rows come only from lane events: the button asks for a cancel and the
        // row changes when the lane confirms it, never optimistically.
        if !remote.transfers.is_empty() {
            ui.separator();
            ui.small(t("Передачи", "Transfers"));
            let max_height = (ui.available_height() * 0.32).clamp(44.0, 148.0);
            ScrollArea::vertical()
                .id_salt(("transfers", pane))
                .max_height(max_height)
                .stick_to_bottom(true)
                .show(ui, |ui| {
                    for row in &remote.transfers {
                        ui.push_id(row.id, |ui| {
                            ui.horizontal(|ui| {
                                let arrow = match row.kind {
                                    TransferKind::Upload => "↑",
                                    TransferKind::Download => "↓",
                                };
                                let state = match row.state {
                                    TransferState::Queued => t("в очереди", "queued"),
                                    TransferState::Running => t("идёт", "running"),
                                    TransferState::Paused => t("пауза", "paused"),
                                    TransferState::Done => t("готово", "done"),
                                    TransferState::AlreadyExists => t("уже есть", "exists"),
                                    TransferState::Failed => t("ошибка", "failed"),
                                    TransferState::Cancelled => t("отменено", "cancelled"),
                                    TransferState::Unconfirmed => t("проверьте файл", "check file"),
                                };
                                // Reserve space for the action before truncating a long name.
                                if matches!(
                                    row.state,
                                    TransferState::Running | TransferState::Paused
                                ) {
                                    let held = row.state == TransferState::Paused;
                                    let label = if held {
                                        t("Далее", "Resume")
                                    } else {
                                        t("Пауза", "Pause")
                                    };
                                    let hint = if held {
                                        t("Продолжить передачу", "Resume this transfer")
                                    } else {
                                        t(
                                            "Приостановить после текущего блока",
                                            "Pause after the current chunk",
                                        )
                                    };
                                    if ui.small_button(label).on_hover_text(hint).clicked() {
                                        pause = Some((row.id, !held));
                                    }
                                }
                                if row.state.active()
                                    && ui
                                        .small_button(t("Отменить", "Cancel"))
                                        .on_hover_text(t(
                                            "Остановить эту передачу",
                                            "Stop this transfer",
                                        ))
                                        .clicked()
                                {
                                    cancel = Some(row.id);
                                }
                                let label = egui::RichText::new(format!("{arrow} {state} · {}", row.name));
                                let label = match row.state {
                                    TransferState::AlreadyExists | TransferState::Unconfirmed => label.color(ui.visuals().warn_fg_color),
                                    TransferState::Failed => label.color(ui.visuals().error_fg_color),
                                    _=>label,
                                };
                                let result=ui.add(egui::Label::new(label).truncate());
                                if row.state==TransferState::AlreadyExists {
                                    result.on_hover_text(format!("{}: {}",t("Не скопировано — файл уже существует. Оригинал не изменён", "Not copied — file already exists. Original unchanged"),row.name));
                                }else{result.on_hover_text(&row.name);}
                            });
                            // Bytes, rate and time left under the row; the
                            // pane only shows what the transport reported.
                            if let Some(progress) = &row.progress {
                                ui.small(progress_label(progress, row.state, lang));
                            }
                        });
                    }
                });
        }
        ui.separator();
        let listing_height = if self.narrow { 180. } else { f32::INFINITY };
        let listing = ScrollArea::vertical()
            .auto_shrink([false, true])
            .max_height(listing_height)
            .id_salt(("sftp", pane))
            .show(ui, |ui| {
                file_rows(ui, remote, &path, &remote.entries, 0, lang, &mut list);
                if enable_transfer && remote.entries.is_empty() {
                    ui.small(t("Пустая папка", "Empty directory"));
                }
                if matches!(list.action, None | Some(FileAction::Select(..))) {
                    // Enter also counts as a click on a focused row, so it may
                    // already have produced a selection; opening replaces it.
                    if let Some(action) = file_keys(ui, remote, &list.nav) {
                        list.action = Some(action);
                    }
                }
            });
        ui.separator();
        let local_zone_top = ui.cursor().top();
        ui.strong(t("Локальная папка", "Local folder"));
        {
            let local = &mut remote.local;
            let mut edited = false;
            let mut read = false;
            let mut up = false;
            ui.horizontal(|ui| {
                if square(
                    ui,
                    "↑",
                    t("Родительская папка", "Parent directory"),
                    local.folder.is_some(),
                )
                .clicked()
                {
                    up = true;
                }
                let field = ui.add(
                    egui::TextEdit::singleline(&mut local.address)
                        .hint_text(t("Абсолютный путь к папке", "Absolute folder path"))
                        .desired_width((ui.available_width() - 29.0).max(20.0)),
                );
                edited = field.changed();
                if edited {
                    local.clear_listing();
                }
                let refresh = square(
                    ui,
                    "↻",
                    t("Открыть папку / обновить", "Open folder / refresh"),
                    true,
                )
                .clicked();
                if refresh || (field.lost_focus() && fresh_plain_key(ui, Key::Enter)) {
                    read = true;
                }
            });
            if up {
                local.up(lang);
            }
            if read {
                local.refresh(lang);
            }
            if !local.error.is_empty() {
                crate::forms::warning(ui, &local.error);
            } else if local.folder.is_none() {
                ui.small(t(
                    "Введите путь к папке и нажмите Enter.",
                    "Type a folder path and press Enter.",
                ));
            }
            if local.truncated {
                ui.small(t(
                    "Показаны первые 4096 записей.",
                    "Only the first 4096 entries are shown.",
                ));
            }
            if local.skipped > 0 {
                ui.small(format!(
                    "{}: {}",
                    t("Пропущено записей", "Skipped entries"),
                    local.skipped
                ));
            }
            // Rows are read once per folder; a click only selects, so a slow
            // disk is never touched by moving the pointer.
            let mut pick = None;
            let mut enter = None;
            if local.folder.is_some() {
                let max_height = (ui.available_height() * 0.35).clamp(56.0, 200.0);
                ScrollArea::vertical()
                    .id_salt(("local", pane))
                    .max_height(max_height)
                    .show(ui, |ui| {
                        for entry in &local.entries {
                            let selected = local.selected.as_deref() == Some(entry.name.as_str());
                            let shown = if entry.is_dir || entry.is_link {
                                let mut text = egui::RichText::new(&entry.name);
                                if entry.is_dir {
                                    text = text.strong();
                                }
                                if entry.is_link {
                                    text = text.italics();
                                }
                                ui.selectable_label(selected, text)
                            } else {
                                file_button(
                                    ui,
                                    &entry.name,
                                    entry.size,
                                    selected,
                                    lang,
                                    Sense::click(),
                                )
                            };
                            if shown.clicked() {
                                pick = Some(entry.name.clone());
                            }
                            if shown.double_clicked() && entry.is_dir && !entry.is_link {
                                enter = Some(entry.name.clone());
                            }
                        }
                        if local.entries.is_empty() && local.error.is_empty() {
                            ui.small(t("Пустая папка", "Empty folder"));
                        }
                    });
            }
            if let Some(name) = pick {
                local.select(&name);
            }
            if let Some(name) = enter.as_deref()
                && let Some(folder) = local.folder.as_deref()
                && let Some(target) = crate::state::local_child(folder, name)
            {
                local.open(&target.to_string_lossy(), lang);
            }
            // A refresh can change the contents even at the same path. A
            // failed read must not leave the previous folder's offers active.
            if edited || up || read || enter.is_some() {
                remote.invalidate_comparison();
            }
        }
        // Pulling a file row down: the local folder pane is the drop target and
        // only proposes the destination. The transfer dialog still asks, so a
        // released drag never sends bytes by itself.
        let zone_rect = Rect::from_min_max(
            egui::pos2(ui.min_rect().left(), local_zone_top),
            egui::pos2(ui.max_rect().right(), ui.cursor().top()),
        );
        let zone = ui.interact(
            zone_rect,
            ui.id().with(("sftp-local-drop", pane)),
            Sense::hover(),
        );
        // The drag can outlive a tab switch, navigation or branch collapse.
        // Match a file in this frame's tree, not the current selection.
        if enable_transfer
            && ui.is_enabled()
            && self.dialog.is_none()
            && request.is_none()
            && list.action.is_none()
            && let Some(DragNode::RemoteFile {
                pane: source,
                root,
                folder,
                dir,
                name,
            }) = zone.dnd_hover_payload::<DragNode>().as_deref()
            && *source == pane
            && root == &path
            && remote.local.folder.as_ref() == Some(folder)
            && list.nav.iter().any(|(_, _, row)| {
                matches!(row,
                FileRow::File { dir: d, name: n } if d == dir && n == name)
            })
        {
            ui.painter().rect_stroke(
                zone_rect,
                3.0,
                Stroke::new(1.5, ui.visuals().selection.stroke.color),
                StrokeKind::Inside,
            );
            if zone.dnd_release_payload::<DragNode>().is_some()
                && let Some(target) = remote.local.save_target(name)
            {
                pull = Some((dir.clone(), name.clone(), target));
            }
        }
        // Read-only comparison of the remote folder with the local one. The
        // button is the only way to start it; the result stays visible until
        // either folder changes, so a shown conflict never disappears on its own.
        ui.separator();
        {
            let local_folder = remote.local.folder.clone();
            let mut start = false;
            ui.horizontal(|ui| {
                let ready = local_folder.is_some() && remote.comparison_ready() && enable_transfer;
                start = ui
                    .add_enabled(ready, raised(t("⇄ Сравнить", "⇄ Compare")))
                    .on_hover_text(t(
                        "Сравнить удалённый каталог с локальной папкой. Только чтение: ничего не копируется и не удаляется.",
                        "Compare the remote directory with the local folder. Read only: nothing is copied or deleted.",
                    ))
                    .clicked();
                if remote.compare_pending.is_some() {
                    ui.small(t("Сравнение…", "Comparing…"));
                } else if let Some(view) = &remote.compare {
                    ui.small(format!(
                        "{}: {} · {}: {}",
                        t("конфликтов", "conflicts"),
                        view.conflicts(),
                        t("пропущено", "skipped"),
                        view.skipped
                    ));
                }
            });
            if start && let Some(folder) = local_folder {
                compare = Some(folder);
            }
        }
        // Confirmed synchronisation: the only names that can be offered are the
        // ones a finished comparison reported as existing only locally. The
        // dialog still lists every name, so a click never sends anything.
        if remote.sync_pending.is_some() {
            if let Some((target, count)) = &remote.sync_target {
                ui.small(format!(
                    "{} {count} → {}",
                    t("Синхр.", "Sync"),
                    sync_tail(target, 12)
                ))
                .on_hover_ui(|ui| {
                    ui.label(format!(
                        "{}: {count}",
                        t("Выбрано элементов", "Selected items")
                    ));
                    ui.label(sync_tail(target, 256));
                });
            } else {
                ui.small(t("Синхронизация…", "Synchronising…"));
            }
        } else if let Some(view) = &remote.compare {
            let offered = view
                .lines
                .iter()
                .filter(|l| l.verdict == ptsr_model::compare::Verdict::OnlyLocal);
            let count = offered.clone().count();
            if count > 0 {
                let mut open = false;
                ui.horizontal(|ui| {
                    open = ui
                        .add_enabled(
                            remote.sync_offer(view.request).is_some(),
                            raised(t("⇧ Отправить локальные…", "⇧ Send local…")),
                        )
                        .on_hover_text(t(
                            "Отправить выбранные имена на сервер. Существующие записи не перезаписываются и не удаляются; имя, появившееся на сервере после сравнения, будет отклонено.",
                            "Send the chosen names to the server. Existing entries are neither replaced nor deleted; a name the server gained after the comparison is refused.",
                        ))
                        .clicked();
                    ui.small(format!("{}: {count}", t("только локально", "only local")));
                });
                if open {
                    self.dialog = Some(Dialog::Sync {
                        pane,
                        comparison: view.request,
                        path: view.path.clone(),
                        local: std::path::PathBuf::from(view.local.clone()),
                        rows: offered.map(|line| (line.name.clone(), true)).collect(),
                    });
                }
            }
        }
        let mut check_pair = None;
        let can_download = remote.compare.as_ref().is_some_and(|view| {
            remote.sync_offer(view.request).is_some()
                && remote.local.folder.as_deref() == Some(std::path::Path::new(&view.local))
        });
        if let Some(view) = &mut remote.compare {
            let mut only = view.only_conflicts;
            ui.add_enabled(
                !view.checking(),
                egui::Checkbox::new(&mut only, t("Только конфликты", "Only conflicts")),
            );
            view.only_conflicts = only;
            if can_download
                && !view.checking()
                && view.pair_choices().next().is_some()
                && ui
                    .push_id(("check-pairs", pane, view.request), |ui| {
                        ui.small_button(t("Выбрать пары…", "Select pairs…"))
                    })
                    .inner
                    .clicked()
            {
                self.dialog = Some(Dialog::CheckPairs {
                    pane,
                    comparison: view.request,
                    dir: view.path.clone(),
                    local: view.local.clone(),
                    rows: view
                        .pair_choices()
                        .map(|(name, len)| (name.to_owned(), len, false))
                        .collect(),
                });
            }
            if view.bytes.batch {
                if view.checking() {
                    ui.horizontal_wrapped(|ui| {
                        ui.small(format!(
                            "{}: {} / {}",
                            t("Готово", "Finished"),
                            view.bytes.finished(),
                            view.bytes.rows.len()
                        ));
                        if ui
                            .push_id(("stop-pairs", pane, view.request), |ui| {
                                ui.small_button(t("Остановить очередь", "Stop queue"))
                            })
                            .inner
                            .on_hover_text(t(
                                "Текущее чтение может завершиться. Остальные не начнутся.",
                                "The current read may finish. No more will start.",
                            ))
                            .clicked()
                        {
                            view.bytes.stop();
                        }
                    });
                }
                if view.bytes.stopped {
                    ui.small(t("Остановлено", "Stopped"));
                }
                let (same, different, unknown) = view.bytes.counts();
                ui.small(format!(
                    "{}: {same} · {}: {different} · {}: {unknown}",
                    t("Совпали", "Match"),
                    t("Различаются", "Differ"),
                    t("Не проверено", "Not verified")
                ));
            }
            if can_download
                && view.download_choices().next().is_some()
                && ui
                    .push_id(("selection", pane, view.request), |ui| {
                        ui.small_button(t("Выбрать файлы…", "Select files…"))
                    })
                    .inner
                    .clicked()
            {
                let retry = remote
                    .selection_retry
                    .take()
                    .filter(|(id, _)| *id == view.request);
                self.dialog = Some(Dialog::DownloadSelection {
                    pane,
                    comparison: view.request,
                    dir: view.path.clone(),
                    folder: view.local.clone().into(),
                    rows: view
                        .download_choices()
                        .map(|name| {
                            (
                                name.to_owned(),
                                retry
                                    .as_ref()
                                    .is_some_and(|(_, names)| names.iter().any(|n| n == name)),
                            )
                        })
                        .collect(),
                });
            }
            let unknown = view.count(ptsr_model::compare::Verdict::Unverifiable);
            ui.small(format!(
                "{} {} · {} {} · {} {} · {} {}",
                t("Только локально", "Only local"),
                view.count(ptsr_model::compare::Verdict::OnlyLocal),
                t("только на сервере", "only remote"),
                view.count(ptsr_model::compare::Verdict::OnlyRemote),
                t("совпало по метаданным", "metadata equal"),
                view.count(ptsr_model::compare::Verdict::Same),
                t("не проверить", "unverifiable"),
                unknown,
            ));
            if unknown > 0 || view.skipped > 0 {
                ui.small(t(
                    "Сравнение неполное: часть имён пропущена или не проверена. Сводка учитывает только метаданные.",
                    "Incomplete comparison: some names were skipped or could not be checked. Summary based on metadata only.",
                ));
            } else if view.conflicts() == 0 {
                ui.small(t(
                    "Конфликтов нет по метаданным. Байты сверяются отдельно.",
                    "No conflicts. This summary covers metadata only. Check bytes separately.",
                ));
            }
            let max_height = (ui.available_height() * 0.35).clamp(56.0, 200.0);
            ScrollArea::vertical()
                .id_salt(("compare", pane))
                .max_height(max_height)
                .show(ui, |ui| {
                    for line in view.visible() {
                        let mut label = format!("{}  {}", line.verdict.badge(), line.name);
                        if line.verdict == ptsr_model::compare::Verdict::SizeDiffers {
                            let size = |v: Option<u64>| {
                                v.map_or_else(
                                    || t("неизвестно", "unknown").to_owned(),
                                    |b| compact_size(b, lang),
                                )
                            };
                            label = format!(
                                "{label}  ·  {} ≠ {}",
                                size(line.local_size),
                                size(line.remote_size)
                            );
                        }
                        let text = egui::RichText::new(label);
                        let text = if line.verdict.is_conflict() {
                            text.strong()
                        } else {
                            text
                        };
                        let label = egui::Label::new(text).truncate();
                        if can_download
                            && line.pair_length().is_some()
                            && crate::state::local_child(
                                std::path::Path::new(&view.local),
                                &line.name,
                            )
                            .is_some()
                        {
                            use crate::state::ByteCheck;
                            ui.push_id(("pair", pane, view.request, &line.name), |ui| {
                                ui.horizontal(|ui| {
                                    if ui
                                        .add_enabled(
                                            !view.checking(),
                                            egui::Button::new(t("Сверить байты", "Check bytes"))
                                                .small(),
                                        )
                                        .clicked()
                                    {
                                        check_pair = Some((view.request, line.name.clone()));
                                    }
                                    ui.add(label).on_hover_text(&line.name);
                                });
                                if let Some((_, _, status)) = view
                                    .bytes
                                    .rows
                                    .iter()
                                    .find(|(name, _, _)| name == &line.name)
                                {
                                    ui.small(match status {
                                        ByteCheck::Waiting => t("В очереди", "Queued"),
                                        ByteCheck::Pending(_) => t("Сверяем…", "Checking…"),
                                        ByteCheck::Finished(Some(true)) => {
                                            t("Байты совпали", "Bytes match")
                                        }
                                        ByteCheck::Finished(Some(false)) => {
                                            t("Байты различаются", "Bytes differ")
                                        }
                                        ByteCheck::Finished(None) => {
                                            t("Не проверено", "Not verified")
                                        }
                                    });
                                }
                            });
                        } else if can_download
                            && (line.downloadable() || line.downloadable_folder())
                            && let Some(local) = crate::state::local_child(
                                std::path::Path::new(&view.local),
                                &line.name,
                            )
                        {
                            let folder = line.downloadable_folder();
                            let action = if folder {
                                t("Скачать папку…", "Download folder…")
                            } else {
                                t("Скачать…", "Download…")
                            };
                            ui.push_id((pane, view.request, &line.name, folder), |ui| {
                                ui.horizontal(|ui| {
                                    if ui.small_button(action).clicked() {
                                        self.dialog = Some(Dialog::ComparedDownload {
                                            folder,
                                            pane,
                                            comparison: view.request,
                                            dir: view.path.clone(),
                                            name: line.name.clone(),
                                            local,
                                        });
                                    }
                                    ui.add(label).on_hover_text(&line.name);
                                });
                            });
                        } else {
                            ui.add(label).on_hover_text(&line.name);
                        }
                    }
                    if view.visible().next().is_none() {
                        ui.small(t("Нечего показать.", "Nothing to show."));
                    }
                });
        }
        // Both path helpers may read disk. Only resolve the requested side
        // on a button click, never on a repaint or during a drag.
        let transfer = transfer.filter(|_| enable_transfer).map(|(dir, name)| {
            let local = match &name {
                Some(leaf) => remote
                    .local
                    .save_target(leaf)
                    .map(|p| crate::picker::Selection::suggest(&p)),
                None => remote
                    .local
                    .selected_file()
                    .map(crate::picker::Selection::chosen),
            }
            .unwrap_or_default();
            Dialog::Transfer {
                pane,
                dir,
                name,
                local,
            }
        });
        #[cfg(windows)]
        let export_source = if prepare
            && ui.is_enabled()
            && self.dialog.is_none()
            && request.is_none()
            && list.action.is_none()
            && let Some((dir, Some(name))) = &remote.selection
            && list.nav.iter().any(|(_, _, row)| {
                matches!(row,
                FileRow::File { dir: d, name: n } if d == dir && n == name)
            }) {
            Some((dir.clone(), name.clone()))
        } else {
            None
        };
        #[cfg(windows)]
        let external = list.external.filter(|_| {
            enable_transfer
                && ui.is_enabled()
                && self.dialog.is_none()
                && request.is_none()
                && list.action.is_none()
                && remote
                    .export
                    .as_ref()
                    .is_none_or(crate::explorer::Export::replaceable)
        });
        match list.action {
            Some(FileAction::Select(path, mods)) => mark_row(remote, &list.nav, path, mods),
            Some(FileAction::Open(dir)) => request = Some(dir),
            Some(FileAction::Edit(path)) => self.ws.open_editor(pane, path),
            Some(FileAction::Toggle(dir, name)) => self.ws.toggle_branch(pane, dir, name),
            Some(FileAction::Delete(clicked))
                if request.is_none() && remote.listing_ready() && remote.removing.is_none() =>
            {
                let single;
                let paths = match clicked {
                    Some(path) if !remote.marked.contains(&path) => {
                        single = std::collections::BTreeSet::from([path]);
                        &single
                    }
                    _ => &remote.marked,
                };
                let targets = remote.visible_targets(paths);
                if targets.len() != paths.len() || targets.is_empty() {
                    remote.message = t(
                        "Выберите файлы или папки заново.",
                        "Select files or folders again.",
                    )
                    .into();
                } else if let Some(listing) = remote.listing {
                    // A single file needs the very same listing and row checks as
                    // a folder or a group, including after the command is queued.
                    let selection = ptsr_model::RemovalSelection {
                        root: remote.path.clone(),
                        listing,
                        targets,
                    };
                    self.dialog = Some(Dialog::RemoveSelection { pane, selection });
                }
            }
            Some(FileAction::Delete(_)) => {}
            Some(FileAction::Mode(dir, name, shown)) => {
                self.dialog = Some(Dialog::Mode {
                    pane,
                    dir,
                    name,
                    shown,
                    input: format!("{:03o}", shown & ptsr_model::mode::PERMISSIONS),
                })
            }
            None => {}
        }
        #[cfg(windows)]
        if let Some((dir, name, size)) = external {
            if let Some(mut export) = crate::explorer::Export::new(&dir, &name) {
                export.direct(ui, self.ws.export_sender(), pane, dir, name, size);
                if let Some(tab) = self.ws.tab_mut(pane) {
                    tab.sftp.export = Some(export);
                }
            } else if let Some(tab) = self.ws.tab_mut(pane) {
                tab.sftp.message = t(
                    "Нельзя передать это имя файла в Windows.",
                    "Cannot export this filename to Windows.",
                )
                .into();
            }
        } else if let Some((dir, name)) = export_source {
            if let Some(export) = crate::explorer::Export::new(&dir, &name) {
                if self.ws.send(Command::Download {
                    pane,
                    dir,
                    name,
                    local: export.local.clone(),
                }) && let Some(tab) = self.ws.tab_mut(pane)
                {
                    tab.sftp.export = Some(export);
                }
            } else if let Some(tab) = self.ws.tab_mut(pane) {
                tab.sftp.message = t(
                    "Не удалось подготовить временный путь.",
                    "Cannot prepare a temporary path.",
                )
                .into();
            }
        }
        if let Some(addr) = request {
            self.ws.list(pane, addr);
        }
        if let Some(folder) = compare {
            self.ws.compare_dirs(pane, folder);
        } else if let Some((comparison, name)) = check_pair {
            self.ws.check_pair(pane, comparison, name);
        }
        if let Some((transfer, paused)) = pause {
            self.ws.send(Command::PauseTransfer {
                pane,
                transfer,
                paused,
            });
        }
        if let Some(transfer) = cancel {
            self.ws.send(Command::CancelTransfer { pane, transfer });
        }
        if let Some(dialog) = transfer {
            self.dialog = Some(dialog);
        }
        // A drop has no position of its own. Never authorize it from egui's
        // persistent pointer: it may belong to another pane or an old layout.
        let viewport = listing.inner_rect.intersect(ui.clip_rect());
        let (hovering, dropping, point) = ui.input(|i| {
            if i.raw.hovered_files.is_empty() && i.raw.dropped_files.is_empty() {
                return (false, false, None);
            }
            // Windows sends no more moves while the cursor is still. Retain the
            // hover decoration on idle repaints, never the authority to upload.
            let mut point = if i.raw.dropped_files.is_empty() && i.raw.events.is_empty() {
                i.pointer.hover_pos()
            } else {
                None
            };
            for event in &i.raw.events {
                match event {
                    egui::Event::PointerMoved(p) => point = Some(*p),
                    egui::Event::PointerGone => point = None,
                    egui::Event::MouseWheel { .. }
                    | egui::Event::Key {
                        key: Key::Escape,
                        pressed: true,
                        ..
                    } => {
                        point = None;
                        break;
                    }
                    _ => {}
                }
            }
            (
                !i.raw.hovered_files.is_empty(),
                !i.raw.dropped_files.is_empty(),
                point,
            )
        });
        let point = point.filter(|&p| viewport.contains(p) && ui.rect_contains_pointer(viewport));
        // Raw input bypasses disabled widgets. Recheck the listing after this
        // frame's navigation, and never accept files behind a modal.
        let allow_drop = ui.is_enabled()
            && self.dialog.is_none()
            && !self.ws.exchange.opened()
            && self
                .ws
                .tab(pane)
                .is_some_and(|tab| tab.sftp.listing_ready());
        // Escape cancels the gesture, not the command in the terminal behind it.
        if allow_drop && (hovering || dropping) {
            ui.input_mut(|input| {
                input.events.retain(|e| {
                    !matches!(
                        e,
                        egui::Event::Key {
                            key: Key::Escape,
                            ..
                        }
                    )
                })
            });
        }
        // Keep only a veto across hover frames, never a fallback destination.
        let id = egui::Id::new("sftp-external-hover");
        #[derive(Clone)]
        struct Hover {
            pane: PaneId,
            path: String,
            dir: String,
            offset: Vec2,
            viewport: Rect,
            at: Pos2,
        }
        // A file is never a replacement target. In an expanded branch its
        // containing directory differs from the root of the listing.
        let file_dir = |p: Pos2| {
            list.nav.iter().rev().find_map(|(_, rect, row)| match row {
                FileRow::File { dir, .. } if rect.contains(p) => Some(dir.as_str()),
                _ => None,
            })
        };
        let destination = |p| {
            file_dir(p)
                .map(str::to_owned)
                .unwrap_or_else(|| drop_dir(&list.targets, p, &path))
        };
        let target = point
            .filter(|_| allow_drop && (hovering || dropping))
            .map(|at| Hover {
                pane,
                path: path.clone(),
                dir: destination(at),
                offset: listing.state.offset,
                viewport,
                at,
            });
        let unchanged = ui.ctx().data_mut(|data| {
            let prior = data.get_temp::<Hover>(id);
            let same_view = prior.as_ref().is_none_or(|old| {
                old.pane == pane
                    && old.path == path
                    && old.offset == listing.state.offset
                    && old.viewport == viewport
            });
            if hovering && !dropping {
                if same_view && let Some(current) = &target {
                    data.insert_temp(id, current.clone());
                }
            } else if prior.is_some() {
                data.remove::<Hover>(id);
            }
            // The final OLE move can arrive with Drop, with no intermediate
            // hover frame. Require a positive file hit and recheck the prior
            // location; never reinterpret a vanished folder as background.
            same_view
                && prior
                    .as_ref()
                    .zip(target.as_ref())
                    .is_none_or(|(old, new)| {
                        old.dir == new.dir
                            || (old.at != new.at
                                && file_dir(new.at).is_some()
                                && destination(old.at) == old.dir)
                    })
        });
        if hovering && let Some(Hover { at: p, dir, .. }) = &target {
            // Paint within existing bounds: don't cover the next name or
            // resize the listing as the pointer crosses different rows.
            let color = ui.visuals().selection.stroke.color;
            let highlight = list
                .targets
                .iter()
                .rev()
                .find(|(rect, _)| rect.contains(*p))
                .map_or(viewport, |(r, _)| *r);
            ui.painter().with_clip_rect(viewport).rect_stroke(
                highlight,
                3.,
                Stroke::new(1.5, color),
                StrokeKind::Inside,
            );
            let paint = ui.painter().with_clip_rect(address_rect);
            paint.rect_filled(address_rect, 3., ui.visuals().extreme_bg_color);
            paint.text(
                address_rect.left_center() + Vec2::new(4., 0.),
                Align2::LEFT_CENTER,
                format!(
                    "↓ {}",
                    sync_tail(dir, ((address_rect.width() - 18.) / 8.).max(4.) as usize)
                ),
                FontId::proportional(12.),
                color,
            );
        }
        if allow_drop && dropping {
            let Some(Hover { dir, .. }) = target.filter(|_| unchanged) else {
                self.ws.notice = t(
                    "Отправка отменена. Откройте нужную папку и нажмите «Загрузить».",
                    "Drop cancelled. Open the destination folder and click Upload.",
                )
                .into();
                return;
            };
            let dropped: Vec<std::path::PathBuf> = ui.ctx().input(|i| {
                i.raw
                    .dropped_files
                    .iter()
                    .filter_map(|f| f.path.clone())
                    .collect()
            });

            for local in dropped {
                // A drag that ends back over PTSR must not upload its
                // own temporary copy to this or another SSH connection.
                #[cfg(windows)]
                if crate::explorer::is_staged(&local) {
                    continue;
                }
                if crate::app::dialogs::check_upload(&local).is_err() {
                    continue;
                }
                if !self.ws.send(Command::Upload {
                    pane,
                    dir: dir.clone(),
                    local,
                }) {
                    break;
                }
            }
        }
        if let Some((dir, name, target)) = pull {
            self.dialog = Some(Dialog::Transfer {
                pane,
                dir,
                name: Some(name),
                local: crate::picker::Selection::suggest(&target),
            });
        }
    }
}
#[derive(Default)]
struct Listing {
    pane: PaneId,
    action: Option<FileAction>,
    #[cfg(windows)]
    external: Option<(String, String, Option<u64>)>,
    targets: Vec<(Rect, String)>,
    nav: Vec<(egui::Id, Rect, FileRow)>,
}
/// One rendered listing row, in display order.
enum FileRow {
    Dir { parent: String, name: String },
    File { dir: String, name: String },
}
impl FileRow {
    fn full_path(&self) -> String {
        match self {
            Self::File { dir, name } | Self::Dir { parent: dir, name } => remote_join(dir, name),
        }
    }
}

fn mark_row(
    tree: &mut crate::state::Sftp,
    nav: &[(egui::Id, Rect, FileRow)],
    path: String,
    mods: crate::state::ClickMods,
) {
    // Use this frame's complete flattened order, including expanded children.
    if mods.extend
        && let Some(anchor) = &tree.anchor
    {
        let mut range = Vec::new();
        let mut inside = false;
        for (_, _, row) in nav {
            let current = row.full_path();
            let endpoint = current == path || &current == anchor;
            if inside || endpoint {
                range.push(current);
            }
            if endpoint {
                if inside || *anchor == path {
                    if !mods.toggle {
                        tree.marked.clear();
                    }
                    tree.marked.extend(range);
                    tree.sync_single();
                    return;
                }
                inside = true;
            }
        }
    }
    if !mods.toggle {
        tree.marked.clear();
    }
    if mods.toggle && tree.marked.remove(&path) {
        if tree.anchor.as_ref() == Some(&path) {
            tree.anchor = tree.marked.last().cloned();
        }
    } else {
        tree.marked.insert(path.clone());
        tree.anchor = Some(path);
    }
    tree.sync_single();
}

fn pointer_mods(ui: &Ui) -> crate::state::ClickMods {
    ui.input(|input| {
        let mods = input
            .events
            .iter()
            .rev()
            .find_map(|e| match e {
                egui::Event::PointerButton {
                    button: egui::PointerButton::Primary,
                    pressed: false,
                    modifiers,
                    ..
                } => Some(*modifiers),
                _ => None,
            })
            .unwrap_or(input.modifiers);
        crate::state::ClickMods {
            toggle: mods.ctrl || mods.command,
            extend: mods.shift,
        }
    })
}
/// Keyboard movement inside the SFTP listing: arrows select the neighbouring
/// row, Right/Left expand or collapse a folder (or step to its parent), Enter
/// opens a folder or the text editor. No key, no command.
fn file_keys(
    ui: &mut Ui,
    tree: &mut crate::state::Sftp,
    nav: &[(egui::Id, Rect, FileRow)],
) -> Option<FileAction> {
    let index = nav
        .iter()
        .position(|(id, ..)| ui.memory(|m| m.has_focus(*id)))?;
    if !ui.memory(|m| m.is_above_modal_layer(ui.layer_id())) {
        return None;
    }
    let press = |ui: &mut Ui, key: Key| consume_plain_key(ui, key, true);
    // egui moves keyboard focus geometrically on arrow keys; keep it on the row.
    let keep = |ui: &mut Ui, id: egui::Id| {
        ui.memory_mut(|m| {
            m.request_focus(id);
            m.move_focus(egui::FocusDirection::None);
        });
    };
    let row_id = nav[index].0;
    if let FileRow::Dir { parent, name } = &nav[index].2 {
        let child = remote_join(parent, name);
        // Toggle also cancels a pending expansion, so only Left may issue it again.
        let open_or_loading = tree.branches.contains_key(&child)
            || tree
                .branch_pending
                .as_ref()
                .is_some_and(|(_, path, _)| path == &child);
        if press(ui, Key::ArrowRight) {
            keep(ui, row_id);
            return (!open_or_loading).then(|| FileAction::Toggle(parent.clone(), name.clone()));
        }
        if open_or_loading && press(ui, Key::ArrowLeft) {
            keep(ui, row_id);
            return Some(FileAction::Toggle(parent.clone(), name.clone()));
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
        file_parent(nav, &nav[index].2)
    } else {
        None
    };
    if let Some(target) = target.filter(|t| *t != index) {
        let (id, rect, row) = &nav[target];
        ui.scroll_to_rect(*rect, Some(Align::Center));
        keep(ui, *id);
        return Some(FileAction::Select(row.full_path(), Default::default()));
    }
    if !fresh_plain_key(ui, Key::Enter) {
        return None;
    }
    Some(match &nav[index].2 {
        FileRow::Dir { parent, name } => FileAction::Open(remote_join(parent, name)),
        FileRow::File { dir, name } => FileAction::Edit(remote_join(dir, name)),
    })
}
/// The row a Left arrow steps to inside the listing: the folder that holds it.
fn file_parent(nav: &[(egui::Id, Rect, FileRow)], item: &FileRow) -> Option<usize> {
    let wanted = match item {
        FileRow::Dir { parent, .. } => parent.clone(),
        FileRow::File { dir, .. } => dir.clone(),
    };
    nav.iter().position(|(_, _, row)| match row {
        FileRow::Dir { parent, name } => remote_join(parent, name) == wanted,
        FileRow::File { .. } => false,
    })
}
enum FileAction {
    Toggle(String, String),
    Select(String, crate::state::ClickMods),
    Open(String),
    Edit(String),
    Delete(Option<String>),
    /// Open the permission dialog for one row: `shown` is the mode that row
    /// carried, so the transport can refuse when the server moved on.
    Mode(String, String, u32),
}
/// Keep both columns in one focus and pointer target. Lay out the size first
/// so only the name is shortened, even deep in an expanded branch.
fn file_button(
    ui: &mut Ui,
    name: &str,
    bytes: Option<u64>,
    selected: bool,
    lang: Language,
    sense: Sense,
) -> egui::Response {
    let size = bytes.map_or_else(|| "—".into(), |n| compact_size(n, lang));
    let value = ui.painter().layout_no_wrap(
        size,
        egui::TextStyle::Button.resolve(ui.style()),
        egui::Color32::PLACEHOLDER,
    );
    ui.add_sized(
        [ui.available_width(), ui.spacing().interact_size.y],
        Button::selectable(selected, (name, egui::Atom::grow(), value))
            .truncate()
            .sense(sense),
    )
    .on_hover_ui(|ui| {
        ui.label(name);
        if let Some(n) = bytes {
            ui.label(format!("{n} {}", lang.text("Б", "B")));
        }
    })
}
fn file_rows(
    ui: &mut Ui,
    tree: &crate::state::Sftp,
    parent: &str,
    entries: &[ptsr_model::Entry],
    depth: usize,
    lang: Language,
    list: &mut Listing,
) {
    let t = |a, b| lang.text(a, b);
    for e in entries.iter().filter(|e| remote_basename(&e.name)) {
        let child = remote_join(parent, &e.name);
        let expanded = e.is_dir && tree.branches.contains_key(&child);
        let loading = tree
            .branch_pending
            .as_ref()
            .is_some_and(|(_, p, _)| p == &child);
        let row = ui.push_id((&child, e.is_dir), |ui| {
            ui.horizontal(|ui| {
                indent(ui, depth);
                if e.is_dir {
                    let tip = if loading {
                        t("Отменить раскрытие", "Cancel expansion")
                    } else if expanded {
                        t("Свернуть папку", "Collapse folder")
                    } else {
                        t("Раскрыть папку", "Expand folder")
                    };
                    if square(
                        ui,
                        if loading {
                            "…"
                        } else if expanded {
                            "−"
                        } else {
                            "+"
                        },
                        tip,
                        expanded || loading || tree.room_for_branch(depth),
                    )
                    .clicked()
                    {
                        list.action = Some(FileAction::Toggle(parent.into(), e.name.clone()));
                    }
                }
                let selected = tree.marked.contains(&child) || tree.selection.as_ref().is_some_and(|(d, n)| {
                    if e.is_dir {
                        n.is_none() && d == &child
                    } else {
                        d == parent && n.as_deref() == Some(e.name.as_str())
                    }
                });
                let r = if e.is_dir {
                    ui.selectable_label(selected, format!("▱ {}", e.name))
                } else {
                    file_button(ui, &e.name, e.size, selected, lang, Sense::click_and_drag())
                };
                if !e.is_dir && ui.input(|i|i.key_pressed(egui::Key::Escape)
                    && i.pointer.primary_down() && i.pointer.press_origin().is_some_and(|p|r.interact_rect.contains(p))) {
                    ui.input_mut(|i| i.events.retain(|e| !matches!(e,egui::Event::Key{key:egui::Key::Escape,..})));
                    egui::DragAndDrop::clear_payload(ui.ctx());
                    ui.ctx().stop_dragging();
                } else {
                #[cfg(windows)]
                if !e.is_dir && tree.listing_ready() && r.dragged_by(egui::PointerButton::Primary)
                    && ui.input(|i|i.pointer.primary_down() && !i.key_pressed(egui::Key::Escape)) {
                    // With a local pane, preserve internal drag until the pointer
                    // leaves this window. Otherwise the file row is a native source.
                    let local=tree.local.folder.as_ref();
                    let outside=ui.input(|i|i.pointer.interact_pos().is_some_and(|p|!i.content_rect().contains(p)));
                    let existing=egui::DragAndDrop::payload::<DragNode>(ui.ctx());
                    let same=matches!(existing.as_deref(),Some(DragNode::RemoteFile{pane,root,folder,dir,name}) if *pane==list.pane && *root==tree.path && Some(folder)==local && dir==parent && *name==e.name);
                    if (r.drag_started() && local.is_none()) || (outside && (same || r.drag_started())) {
                        list.external=Some((parent.to_owned(),e.name.clone(),e.size));
                    }
                }
                if !e.is_dir
                    && r.drag_started_by(egui::PointerButton::Primary)
                    && tree.listing_ready()
                    && let Some(folder) = &tree.local.folder
                {
                    r.dnd_set_drag_payload(DragNode::RemoteFile {
                        pane: list.pane,
                        root: tree.path.clone(),
                        folder: folder.clone(),
                        dir: parent.to_owned(),
                        name: e.name.clone(),
                    });
                }
                }
                list.nav.push((
                    r.id,
                    r.rect,
                    if e.is_dir {
                        FileRow::Dir {
                            parent: parent.into(),
                            name: e.name.clone(),
                        }
                    } else {
                        FileRow::File {
                            dir: parent.into(),
                            name: e.name.clone(),
                        }
                    },
                ));
                let remove = || FileAction::Delete(Some(child.clone()));
                r.context_menu(|ui| {
                    if ui
                        .button(if e.is_dir {
                            t("Открыть папку", "Open folder")
                        } else {
                            t("Редактировать", "Edit")
                        })
                        .clicked()
                    {
                        list.action = Some(if e.is_dir {
                            FileAction::Open(child.clone())
                        } else {
                            FileAction::Edit(child.clone())
                        });
                        ui.close();
                    }
                    let shown_mode = e.mode;
                    if ui
                        .add_enabled(
                            shown_mode.is_some(),
                            Button::new(t("Права…", "Permissions…")),
                        )
                        .on_disabled_hover_text(t(
                            "Сервер не сообщил режим для этой строки",
                            "The server did not report a mode for this row",
                        ))
                        .clicked()
                        && let Some(shown) = shown_mode
                    {
                        list.action = Some(FileAction::Mode(parent.into(), e.name.clone(), shown));
                        ui.close();
                    }
                    if ui.button(t("Удалить…", "Delete…")).clicked() {
                        list.action = Some(remove());
                        ui.close();
                    }
                });
                if row_key(ui, &r, Key::Delete) {
                    if !tree.marked.is_empty() {
                        list.action = Some(FileAction::Delete(None));
                    }
                } else if r.clicked() {
                    let mods = pointer_mods(ui);
                    if r.double_clicked() && !mods.extend && !mods.toggle {
                        list.action = Some(if e.is_dir {
                            FileAction::Open(child.clone())
                        } else {
                            FileAction::Edit(child.clone())
                        });
                    } else {
                        r.request_focus();
                        list.action = Some(FileAction::Select(child.clone(), mods));
                    }
                }
                // Delete is available via the row menu and keyboard, with confirmation.
            })
        });
        if e.is_dir {
            list.targets.push((row.response.rect, child.clone()));
        }
        if let Some(children) = tree.branches.get(&child).filter(|_| expanded) {
            if children.is_empty() {
                ui.horizontal(|ui| {
                    indent(ui, depth + 1);
                    ui.small(t("Пустая папка", "Empty directory"));
                });
            } else {
                file_rows(ui, tree, &child, children, depth + 1, lang, list);
            }
        }
    }
}

#[cfg(test)]
mod sftp125 {
    use super::*;
    #[test]
    fn hover_paints_file_without_selecting_it() {
        let ctx = egui::Context::default();
        let frame = |pos: egui::Pos2| {
            let mut row = Rect::NOTHING;
            let mut hovered = false;
            let out = ctx.run_ui(
                egui::RawInput {
                    events: vec![egui::Event::PointerMoved(pos)],
                    ..Default::default()
                },
                |ui| {
                    let r = file_button(
                        ui,
                        "report.bin",
                        Some(125),
                        false,
                        Language::En,
                        Sense::click_and_drag(),
                    );
                    row = r.rect;
                    hovered = r.hovered();
                    assert!(!r.clicked());
                },
            );
            let painted=out.shapes.iter().any(|s|matches!(&s.shape,egui::Shape::Rect(r) if r.rect.contains(row.center()) && r.rect.height()<=row.height()+6. && r.fill!=egui::Color32::TRANSPARENT));
            (row, hovered, painted)
        };
        let away = egui::pos2(5., 200.);
        let (row, _, _) = frame(away);
        let (_, over, paint) = frame(row.center());
        assert!(over && paint);
        let (_, over, paint) = frame(away);
        assert!(!over && !paint);
    }
}
