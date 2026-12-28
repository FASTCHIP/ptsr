//! Protocol-specific RDP pages. The outer form owns Save and Cancel.
use super::*;
mod display;
#[cfg(test)]
mod nla;

#[cfg(test)]
#[test]
fn rd_gateway_user_is_mandatory_even_after_valid_pin() {
    use ptsr_model::rdp::gateway::Gateway;
    let mut form = ProfileForm::new(None, String::new());
    form.draft.protocol = Protocol::Rdp;
    let mut route = Gateway::try_from(format!("gw.invalid:443 {}", "35".repeat(32))).unwrap();
    for required in [false, true] {
        route.set_required(required);
        form.draft.rdp_options.rd_gateway = Some(route);
        assert!(
            !form.rd_gateway_valid(),
            "empty gateway username must block Save"
        );
    }
    assert!(route.set_identity("synthetic-edge"));
    form.draft.rdp_options.rd_gateway = Some(route);
    assert!(form.rd_gateway_valid());
    assert!(!route.set_identity("bad name"));
    form.draft.rdp_options.rd_gateway = Some(route);
    assert!(!form.rd_gateway_valid());
    form.draft.rdp_options.rd_gateway = None;
    assert!(form.rd_gateway_valid());
}

#[cfg(test)]
#[test]
fn rd_gateway_edit_and_cancel_preserve_required_authentication() {
    use ptsr_model::rdp::gateway::Gateway;
    let mut saved = Gateway::try_from(format!("gw.invalid:443 {}", "35".repeat(32))).unwrap();
    assert!(saved.set_identity("synthetic-edge"));
    let mut edit = saved;
    ProfileForm::edit_rd_gateway(&mut edit, "bad\n");
    assert!(edit.parts().is_none() && edit.requires_login());
    ProfileForm::edit_rd_gateway(&mut edit, saved.as_str());
    assert_eq!(edit, saved);
    edit.set_required(false);
    assert!(edit.identity().is_empty());
    assert_ne!(saved, edit);
    assert!(saved.requires_login());
    assert_eq!(saved.identity(), "synthetic-edge");
}

#[cfg(test)]
#[test]
fn rd_gateway_is_opt_in_and_cannot_be_removed_by_import() {
    use ptsr_model::rdp::{file, gateway::Gateway};
    let mut form = ProfileForm::new(None, String::new());
    form.draft.protocol = Protocol::Rdp;
    assert!(form.draft.rdp_options.rd_gateway.is_none());
    let route = Gateway::try_from(format!("gw.invalid:443 {}", "12".repeat(32))).unwrap();
    form.draft.rdp_options.rd_gateway = Some(route);
    form.apply_import(file::parse(b"full address:s:node.invalid").unwrap());
    assert_eq!(form.draft.rdp_options.rd_gateway, Some(route));
    assert_ne!(form.original_rd_gateway.as_deref(), Some(&route));
}

#[cfg(test)]
#[test]
fn incomplete_rd_gateway_blocks_save_until_complete() {
    let mut form = ProfileForm::new(None, String::new());
    form.draft.protocol = Protocol::Rdp;
    form.draft.name = "s".into();
    form.draft.host = "node.invalid".into();
    form.draft.username = "u".into();
    form.port = "3389".into();
    assert!(form.rd_gateway_valid());
    form.draft.rdp_options.rd_gateway = Some(Default::default());
    assert!(!form.rd_gateway_valid());
    let route =
        ptsr_model::rdp::gateway::Gateway::try_from(format!("gw.invalid:443 {}", "ab".repeat(32)))
            .unwrap();
    assert!(route.is_complete());
    let mut route = route;
    assert!(route.set_identity("synthetic-edge"));
    form.draft.rdp_options.rd_gateway = Some(route);
    assert!(form.rd_gateway_valid());
}

#[cfg(test)]
#[test]
fn rd_gateway_d8_diagnostics_full_route_both_modes() {
    use ptsr_model::rdp::gateway::Gateway;
    let mut form = ProfileForm::new(None, String::new());
    form.draft.protocol = Protocol::Rdp;
    let mut route = Gateway::try_from(format!("gw.invalid:443 {}", "35".repeat(32))).unwrap();
    for required in [false, true] {
        route.set_required(required);
        form.draft.rdp_options.rd_gateway = Some(route);
        assert!(route.is_complete());
        assert!(!form.rd_gateway_valid());
        for lang in [Language::Ru, Language::En] {
            let text = form.rd_gateway_warning(lang).unwrap();
            assert!(text.contains(ptsr_model::rdp::gateway::pin_consent_limitation(lang)));
            assert!(
                !text.contains(lang.text("отсутствует", "No installed dependency")),
                "{text}"
            );
            assert!(text.contains(lang.text("закреплённый отпечаток", "pinned fingerprint")));
            assert!(text.contains(lang.text("запрос согласия", "consent request")));
            assert!(text.contains(lang.text("до входа", "before sign-in")));
            assert!(text.contains(lang.text("прямого подключения не будет", "no direct fallback")));
        }
    }
    assert!(route.set_identity("synthetic-edge"));
    form.draft.rdp_options.rd_gateway = Some(route);
    assert!(form.rd_gateway_warning(Language::Ru).is_none());
    form.draft.rdp_options.rd_gateway = None;
    assert!(form.rd_gateway_warning(Language::En).is_none());
}

impl ProfileForm {
    fn rd_gateway_warning(&self, lang: Language) -> Option<String> {
        let route = self.draft.rdp_options.rd_gateway.as_ref()?;
        if route.requires_login() && !route.identity().is_empty() {
            return None;
        }
        let reason = ptsr_model::rdp::gateway::pin_consent_limitation(lang);
        let outcome = lang.text(
            "Заполните имя до входа. Без него сохранить профиль нельзя; прямого подключения не будет.",
            "Enter the name before sign-in. Saving requires it; no direct fallback.",
        );
        Some(format!("{reason} {outcome}"))
    }

    fn edit_rd_gateway(route: &mut ptsr_model::rdp::gateway::Gateway, value: &str) {
        route.edit_endpoint(value);
    }

    pub(super) fn rdp_options_ui(
        &mut self,
        ui: &mut egui::Ui,
        lang: Language,
        share: &crate::state::RdpShare,
        drive: &crate::state::RdpDrive,
    ) {
        let t = |a, b| lang.text(a, b);
        if self.rdp_page == RdpPage::Display {
            ui.checkbox(
                &mut self.draft.rdp_options.dual_monitor,
                t(
                    "Запрашивать несколько виртуальных мониторов",
                    "Request multiple virtual monitors",
                ),
            );
            if self.draft.rdp_options.dual_monitor {
                display::edit(ui, lang, &mut self.draft.resolution);
                ui.small(t(
                    "Без подтверждения схемы вход отменяется. Сервер может изменить DPI.",
                    "Login stops without layout confirmation. The server may override DPI.",
                ));
            } else {
                self.draft.resolution = self.draft.resolution.single();
                ui.strong(t(
                    "Разрешение удалённого рабочего стола",
                    "Remote desktop resolution",
                ));
                egui::ComboBox::from_id_salt("rdp-resolution")
                    .selected_text(self.draft.resolution.label())
                    .show_ui(ui, |ui| {
                        for r in ptsr_model::rdp::Resolution::ALL {
                            ui.selectable_value(&mut self.draft.resolution, r, r.label());
                        }
                    });
            }
            use ptsr_model::rdp::Depth::*;
            ui.label(t("Глубина цвета", "Color depth"));
            ui.horizontal(|ui| {
                for (d, label) in [
                    (Auto, t("Авто", "Auto")),
                    (Bpp16, "16 bpp"),
                    (Bpp24, "24 bpp"),
                    (Bpp32, "32 bpp"),
                ] {
                    ui.selectable_value(&mut self.draft.rdp_options.depth, d, label);
                }
            });
            ui.small(t("Запрашивается у сервера при следующем входе. Масштаб открытой вкладки не меняется.","Requested from the server at the next login. Does not change the zoom of the open tab."));
        } else if self.rdp_page == RdpPage::Experience {
            let o = &mut self.draft.rdp_options;
            use ptsr_model::rdp::LinkProfile;
            ui.strong(t("Канал при следующем входе", "Connection on next login"));
            ui.horizontal_wrapped(|ui| {
                for (mode, label) in [
                    (LinkProfile::Manual, t("Вручную", "Manual")),
                    (LinkProfile::Low, t("Экономный", "Low bandwidth")),
                    (LinkProfile::Lan, t("Локальная сеть", "LAN")),
                ] {
                    ui.selectable_value(&mut o.link, mode, label);
                }
            });
            let mut preview = o.effective();
            let manual = o.link == LinkProfile::Manual;
            ui.add_enabled_ui(manual, |ui| {
                let o = if manual { &mut *o } else { &mut preview };
                for (flag, ru, en) in [
                    (&mut o.wallpaper, "Фон рабочего стола", "Desktop background"),
                    (
                        &mut o.dragging,
                        "Содержимое окна при перетаскивании",
                        "Window contents while dragging",
                    ),
                    (&mut o.animations, "Анимация меню", "Menu animations"),
                    (&mut o.styles, "Визуальные стили", "Visual styles"),
                    (&mut o.smoothing, "Сглаживание шрифтов", "Font smoothing"),
                    (
                        &mut o.composition,
                        "Композиция рабочего стола",
                        "Desktop composition",
                    ),
                ] {
                    ui.checkbox(flag, t(ru, en));
                }
            });
            ui.small(t(
                "Сервер может ограничить эффекты своей политикой.",
                "Server policy may restrict effects.",
            ));
            ui.separator();
            ui.strong(t("Обмен текстом", "Text sharing"));
            ui.checkbox(
                &mut o.clipboard.to_remote,
                t(
                    "Из системного буфера в сеанс",
                    "System clipboard to session",
                ),
            );
            ui.checkbox(
                &mut o.clipboard.to_local,
                t("Из сеанса в системный буфер", "Session to system clipboard"),
            );
            use ptsr_model::rdp::clipboard::Caution;
            let note = match o.clipboard.caution() {
                Some(Caution::NotAdvertised) => t("Канал выключен", "Channel off"),
                Some(Caution::LocalPasteBlocked) => t("Только в сеанс", "To session only"),
                Some(Caution::RemotePasteBlocked) => t("Только из сеанса", "From session only"),
                None => t("Оба направления", "Both directions"),
            };
            ui.small(note);
            ui.small(t(
                    "В выбранных направлениях текст до 256 КиБ передаётся автоматически, без запроса. Входящий текст заменяет содержимое системного буфера.",
                    "Text up to 256 KiB transfers automatically in the selected directions without asking. Incoming text replaces the system clipboard contents.",
                ));
            ui.small(t(
                    "Текущий сеанс не изменится. При переподключении действуют новые запреты. Чтобы расширить доступ, войдите вручную.",
                    "The current session is unchanged. Reconnecting applies new restrictions. To allow more access, sign in manually.",
                ));
        } else if self.rdp_page == RdpPage::Share {
            ui.strong(t("Доступ к файлу или папке", "File or folder access"));
            let drive_name = ptsr_model::rdp::RDP_SHARE_DOS_NAME;
            ui.label(t(
                    "Текущий сеанс не изменится. Автоподключение только ограничивает доступ. Чтобы дать больше прав или сменить файл или папку, войдите вручную.",
                    "The current session is unchanged. Automatic retries can only restrict access. To grant more access or switch files or folders, sign in manually.",
                ));
            match self.draft.id.clone() {
                None => {
                    ui.small(t(
                        "Сначала сохраните профиль: согласие привязано к его идентификатору.",
                        "Save the profile first: the grant belongs to its identifier.",
                    ));
                }
                Some(id) => {
                    // A grant can change under this page: another window
                    // revokes the folder or picks another one, and the next
                    // read comes back different. That is named instead of
                    // quietly swapping what is on screen, so nobody believes
                    // the folder they chose is still shared. The answer to
                    // this page's own write is not somebody else's change.
                    let read_refused = self.share.refused == Some(ShareDispatch::Read);
                    let answered = share.describes(&id);
                    let known = !read_refused && answered && !share.unknown();
                    let mut changed: Option<(&'static str, &'static str)> = None;
                    if known {
                        if self.share.written.as_deref() == Some(id.as_str()) {
                            self.share.written = None;
                        } else if let Some((_, before, access)) = self
                            .share
                            .shown
                            .as_ref()
                            .filter(|(profile, _, _)| profile == &id)
                            && (before.as_ref() != share.root() || *access != share.access)
                        {
                            changed = Some(match (before.is_some(), share.root()) {
                                (true, None) => (
                                    "Согласие отозвано в другом окне: папка больше не передаётся.",
                                    "The grant was revoked in another window: the folder is no longer shared.",
                                ),
                                (true, Some(_)) => (
                                    "Согласие изменено в другом окне: показана папка, которую хранит хранилище.",
                                    "The grant was changed in another window: the folder shown is the one the store holds.",
                                ),
                                _ => (
                                    "Папка выдана в другом окне: показана та, что записана в согласии.",
                                    "The folder was granted in another window: the one shown is the granted folder.",
                                ),
                            });
                        }
                        self.share.shown = Some((id.clone(), share.root().cloned(), share.access));
                    }
                    if self.share.refused == Some(ShareDispatch::Write) {
                        warning(
                            ui,
                            t(
                                "Изменение не отправлено. Повторите действие.",
                                "Change not sent. Try again.",
                            ),
                        );
                    }
                    if read_refused {
                        warning(
                            ui,
                            t(
                                "Запрос папки не отправлен. Нажмите «Обновить».",
                                "Folder request not sent. Click Refresh.",
                            ),
                        );
                        if let Some(root) = share.root().filter(|_| answered) {
                            ui.label(t("Последняя известная папка:", "Last known folder:"));
                            ui.monospace(root.display().to_string());
                        }
                    } else if !answered {
                        // The page waits for the store either way, but says which
                        // operation it is waiting for: a write is not a read.
                        let saving = self.share.written.as_deref() == Some(id.as_str());
                        ui.horizontal(|ui| {
                            ui.spinner();
                            ui.label(if saving {
                                t("Сохранение согласия…", "Saving the grant…")
                            } else {
                                t("Чтение согласия…", "Reading the grant…")
                            });
                        });
                    } else if !known {
                        ui.label(t("Статус папки неизвестен.", "Folder status unknown."));
                        if let Some(root) = share.root() {
                            ui.label(t("Последняя известная папка:", "Last known folder:"));
                            ui.monospace(root.display().to_string());
                        }
                        if let Some(error) = share.error() {
                            warning(ui, error);
                        }
                    } else {
                        match share.root() {
                            Some(root) => {
                                if share.access == Some(DriveAccess::ReadOnlyFolder) {
                                    ui.strong(t(
                                        "Разрешена папка, только чтение",
                                        "Folder shared, read only",
                                    ));
                                } else if share.access == Some(DriveAccess::WritableFolder) {
                                    ui.strong(t(
                                        "Разрешена папка, чтение и запись",
                                        "Folder shared, read and write",
                                    ));
                                } else if share.access == Some(DriveAccess::SingleFile) {
                                    ui.strong(t(
                                        "Разрешён один файл, только чтение",
                                        "One file shared, read only",
                                    ));
                                }
                                ui.horizontal(|ui| {
                                    ui.label(format!("{} {drive_name}", t("Диск", "Drive")));
                                    ui.monospace(root.display().to_string());
                                });
                            }
                            None => {
                                ui.label(t(
                                    "Диск не передаётся: папка не выбрана.",
                                    "No disk is shared: no folder is chosen.",
                                ));
                            }
                        }
                        if let Some(error) = share.error() {
                            ui.small(t("Без изменений.", "Unchanged."));
                            warning(ui, error);
                        }
                        // Said out loud, not implied: the folder changed
                        // while this page was open.
                        if let Some((ru, en)) = changed {
                            ui.small(t(ru, en));
                        }
                        // What the last session measured, never what the folder
                        // setting suggests: a grant and a confirmed channel are
                        // two different facts.
                        match drive.outcome(&id, share.root()) {
                            Some(crate::state::DriveOutcome::Attached) => {
                                let status = t(
                                    "Последний сеанс: сервер подтвердил канал диска, ресурс был доступен как диск",
                                    "Last session: the server confirmed the drive channel. The share was available as drive",
                                );
                                ui.small(format!("{status} {drive_name}."));
                            }
                            Some(crate::state::DriveOutcome::Unconfirmed(state)) => warning(
                                ui,
                                &format!(
                                    "{} [{state}]",
                                    t(
                                        "Последний сеанс: сервер не подтвердил канал диска, ресурс остался недоступным.",
                                        "Last session: the server did not confirm the drive channel, so the share stayed unavailable.",
                                    )
                                ),
                            ),
                            // Whether the channel was measured is only shown
                            // together with a folder the page can point at:
                            // after a revoke there is nothing to promise, and
                            // the line above already says no disk is shared.
                            None if share.root().is_some() => {
                                ui.small(t(
                                        "Состояние канала появится после первого сеанса с этим разрешением.",
                                        "The channel state appears after the first session with this grant.",
                                    ));
                            }
                            None => {}
                        }
                    }
                    let folder = DriveAccess::WritableFolder;
                    let file = DriveAccess::SingleFile;
                    let read_only = DriveAccess::ReadOnlyFolder;
                    if self.share.choosing == folder {
                        ui.horizontal_wrapped(|ui| {
                            for (mode, label) in [
                                (file, t("Один файл (только чтение)", "One file (read only)")),
                                (read_only, t("Папка (только чтение)", "Folder (read only)")),
                            ] {
                                if ui
                                    .add_enabled(
                                        known && !self.share.pick.waiting(),
                                        Button::new(label),
                                    )
                                    .clicked()
                                {
                                    self.share.choosing = mode;
                                    self.share.pick = if mode == file {
                                        Default::default()
                                    } else {
                                        crate::picker::Selection::folder()
                                    };
                                }
                            }
                        });
                    }
                    let mode = self.share.choosing;
                    ui.label(match mode {
                        DriveAccess::SingleFile => t(
                            "Сервер сможет только читать этот файл, без доступа к папке.",
                            "The server can only read this file, not its folder.",
                        ),
                        DriveAccess::ReadOnlyFolder => t(
                            "Сервер сможет просматривать папку и читать файлы, но не изменять их.",
                            "The server can list the folder and read files but cannot change them.",
                        ),
                        DriveAccess::WritableFolder => {
                            t("Папка (чтение и запись)", "Folder (read and write)")
                        }
                    });
                    ui.add_enabled_ui(known, |ui| {
                        self.share.pick.ui(ui, lang, None, known);
                    });
                    let path = self.share.pick.path().filter(|_| known);
                    // The normal folder picker grants write access. Never promote
                    // a read-only grant on picker return or while typing a path.
                    let confirm = mode != folder
                        || matches!(
                            share.access,
                            Some(DriveAccess::ReadOnlyFolder | DriveAccess::SingleFile)
                        );
                    if confirm {
                        let label = match mode {
                            DriveAccess::SingleFile => t("Разрешить чтение", "Allow reading"),
                            DriveAccess::ReadOnlyFolder => {
                                t("Разрешить только чтение", "Allow read-only access")
                            }
                            DriveAccess::WritableFolder => {
                                t("Разрешить чтение и запись", "Allow reading and writing")
                            }
                        };
                        ui.horizontal(|ui| {
                            if ui.add_enabled(path.is_some(), Button::new(label)).clicked()
                                && let Some(root) = path
                            {
                                self.share.written = Some(id.clone());
                                self.pending = Some(Box::new(match mode {
                                    DriveAccess::SingleFile => Command::SetRdpFile {
                                        request: 0,
                                        profile: id.clone(),
                                        path: root,
                                    },
                                    DriveAccess::ReadOnlyFolder => Command::SetRdpReadOnlyFolder {
                                        request: 0,
                                        profile: id.clone(),
                                        root,
                                    },
                                    DriveAccess::WritableFolder => Command::SetRdpShare {
                                        request: 0,
                                        profile: id.clone(),
                                        root,
                                    },
                                }));
                            } else if !ui
                                .button(if mode == file {
                                    t("Отменить выбор файла", "Cancel file selection")
                                } else {
                                    t("Отменить выбор папки", "Cancel folder selection")
                                })
                                .clicked()
                            {
                                return;
                            }
                            self.share.pick = crate::picker::Selection::folder();
                            self.share.choosing = folder;
                        });
                    } else if let Some(root) = path {
                        self.share.pick = crate::picker::Selection::folder();
                        if !same_folder(share.root().map(PathBuf::as_path), &root) {
                            self.share.written = Some(id.clone());
                            self.pending = Some(Box::new(Command::SetRdpShare {
                                request: 0,
                                profile: id.clone(),
                                root,
                            }));
                        }
                    }
                    ui.horizontal(|ui| {
                        let has_folder = share.root().is_some();
                        let dialog_running = self.share.pick.waiting();
                        let refresh = refresh_offered(
                            answered || read_refused,
                            dialog_running,
                            self.pending.is_some(),
                        );
                        if ui
                            .add_enabled(
                                revoke_offered(
                                    known,
                                    has_folder,
                                    dialog_running,
                                    self.pending.is_some(),
                                ),
                                Button::new(t("Отозвать", "Revoke")),
                            )
                            .clicked()
                        {
                            self.share.written = Some(id.clone());
                            self.share.pick = crate::picker::Selection::folder();
                            self.share.choosing = folder;
                            self.pending = Some(Box::new(Command::ClearRdpShare {
                                request: 0, // Assigned by Workspace on dispatch.
                                profile: id.clone(),
                            }));
                        }
                        if ui
                            .add_enabled(refresh, Button::new(t("Обновить", "Refresh")))
                            .clicked()
                        {
                            self.share.pick = crate::picker::Selection::folder();
                            self.share.choosing = folder;
                            self.share.asked = None;
                        }
                    });
                    // Said out loud instead of leaving a grey button without a
                    // reason: the revoke is unavailable only while the system
                    // dialog of this very page is running.
                    if self.share.pick.waiting() && share.root().is_some() {
                        ui.small(t(
                                "Пока открыт системный диалог выбора, отзыв недоступен: сначала отмените или завершите выбор.",
                                "The grant cannot be revoked while the system folder dialog is open: cancel or finish the choice first.",
                            ));
                    }
                    // The same honesty for the only read on this page: a
                    // refresh during a choice or a write would hide the
                    // folder the person just picked. With an answer on
                    // screen this is exactly the gate's negation.
                    if known && (self.share.pick.waiting() || self.pending.is_some()) {
                        ui.small(t(
                                "«Обновить» недоступно, пока идёт выбор папки или не завершена запись согласия: повторное чтение скрыло бы выбранное.",
                                "Refresh is unavailable while a folder is being chosen or the grant write has not finished: a second read would hide the folder you picked.",
                            ));
                    }
                }
            }
            ui.small(t(
                    "Разрешение сохраняется в профиле до замены или отзыва и касается только выбранного файла или папки.",
                    "The profile keeps this grant until replaced or revoked. It covers only the selected file or folder.",
                ));
        } else if self.rdp_page == RdpPage::Export {
            if self.draft.rdp_options.rd_gateway.is_some() {
                ui.label(t(
                    "Для профиля с RD Gateway обмен через .rdp отключён: файл не сохраняет маршрут.",
                    "Import and export are disabled because .rdp would not preserve this route.",
                ));
                return;
            }
            if let Some(params) = self.import.ui(ui, lang) {
                self.apply_import(params);
            }
            ui.small(t(
                "Параметры оформления из файла переключают профиль канала на «Вручную».",
                "Importing visual effects switches the connection preset to Manual.",
            ));
            ui.separator();
            self.export.ui(
                ui,
                lang,
                &self.draft.host,
                &self.port,
                &self.draft.username,
                (self.draft.resolution, self.draft.rdp_options),
            );
        } else {
            ui.strong(t("Проверка сервера", "Server verification"));
            let route = &mut self.draft.rdp_options.rd_gateway;
            let mut enabled = route.is_some();
            if ui
                .checkbox(
                    &mut enabled,
                    t("Только через RD Gateway", "Require RD Gateway"),
                )
                .changed()
            {
                *route = enabled.then(|| {
                    let mut gateway = ptsr_model::rdp::gateway::Gateway::default();
                    gateway.set_required(true);
                    gateway
                });
            }
            if let Some(route) = route {
                let address_label = ui.label(t(
                    "Шлюз: имя:порт и отдельный SHA-256 через пробел",
                    "Gateway: host:port and separate SHA-256 separated by a space",
                ));
                let mut value = route.as_str().to_owned();
                if ui
                    .add(
                        egui::TextEdit::singleline(&mut value)
                            .id_salt("rd-gateway-endpoint")
                            .char_limit(331)
                            .hint_text("gateway.example:443 SHA256:…"),
                    )
                    .labelled_by(address_label.id)
                    .changed()
                {
                    Self::edit_rd_gateway(route, &value);
                }
                if route.parts().is_none() {
                    warning(
                        ui,
                        t(
                            "Нужны адрес и 64 шестнадцатеричные цифры отпечатка.",
                            "Enter an address and 64 hex fingerprint digits.",
                        ),
                    );
                }
                let identity_label = ui.label(t("Пользователь RD Gateway", "RD Gateway username"));
                let mut name = route.identity().to_owned();
                if ui
                    .add(egui::TextEdit::singleline(&mut name).id_salt("rd-gateway-user"))
                    .labelled_by(identity_label.id)
                    .changed()
                    && !route.set_identity(&name)
                {
                    warning(
                        ui,
                        t(
                            "Недопустимое имя пользователя шлюза.",
                            "Invalid gateway username.",
                        ),
                    );
                }
                ui.small(t(
                    "Имя сохраняется: DOMAIN\\user или user@domain, до 128 символов ASCII. Пароль шлюза запрашивается отдельно при каждом входе.",
                    "Saved name: DOMAIN\\user or user@domain, up to 128 ASCII characters. A separate gateway password is requested each time.",
                ));
                if cfg!(target_os = "linux") || route.system_http() {
                    gateway_kerberos_ui(ui, lang, route);
                }
            }
            if let Some(message) = self.rd_gateway_warning(lang) {
                warning(ui, &message);
            }
            ui.radio_value(
                &mut self.draft.rdp_options.strict_name,
                false,
                t(
                    "Предупреждать при несовпадении IP и разрешать доверие по отпечатку",
                    "Warn on IP mismatch and allow fingerprint approval",
                ),
            );
            ui.radio_value(
                &mut self.draft.rdp_options.strict_name,
                true,
                t(
                    "Требовать совпадения имени или IP",
                    "Require a matching name or IP",
                ),
            );
            ui.label(t("При первом входе сверьте SHA-256 сертификата. Изменившийся сертификат блокирует подключение до отправки пароля.","Verify the certificate SHA-256 on first use. A changed certificate blocks the connection before credentials are sent."));
            ui.small(t("Нужен сертификат RSA.", "RSA certificate required."));
            ui.separator();
            nla_ui(ui, lang, &mut self.draft.rdp_options.nla);
        }
    }
}

fn gateway_kerberos_ui(
    ui: &mut egui::Ui,
    lang: Language,
    route: &mut ptsr_model::rdp::gateway::Gateway,
) {
    let mut enabled = route.system_http();
    if ui
        .checkbox(
            &mut enabled,
            lang.text(
                "Шлюз: только Kerberos · MIT GSSAPI (HTTP OUT и IN)",
                "Gateway: Kerberos only · MIT GSSAPI (HTTP OUT and IN)",
            ),
        )
        .changed()
    {
        route.set_system_http(enabled);
    }
    if enabled {
        ui.small(lang.text(
            "Linux: выберите также Kerberos для NLA. Нужны полное DNS-имя шлюза и отдельное имя пользователь@ДОМЕН. Системный KDC, проверка обоих TLS. Без NTLM и прямого подключения.",
            "Linux: also select Kerberos for NLA. Use the gateway DNS FQDN and a separate user@REALM. System KDC, both TLS connections verified. No NTLM or direct fallback.",
        ));
        if !route.is_complete() {
            warning(
                ui,
                lang.text(
                    "Проверьте FQDN, отпечаток и UPN шлюза.",
                    "Check the gateway FQDN, fingerprint and UPN.",
                ),
            );
        }
    }
}

fn nla_ui(ui: &mut egui::Ui, lang: Language, mode: &mut ptsr_model::rdp::Nla) {
    use ptsr_model::rdp::Nla;
    let t = |a, b| lang.text(a, b);
    ui.strong("NLA / CredSSP");
    ui.radio_value(
        mode,
        Nla::ConfirmNtlm,
        t(
            "Спрашивать разрешение на NTLM при каждом входе",
            "Ask before using NTLM on every login",
        ),
    );
    ui.radio_value(mode, Nla::Ntlm, "NLA / NTLM");
    if cfg!(any(windows, target_os = "linux")) || *mode == Nla::SystemKerberosOnly {
        ui.radio_value(
            mode,
            Nla::SystemKerberosOnly,
            if cfg!(target_os = "linux") {
                t("Только Kerberos · MIT GSSAPI", "Kerberos only · MIT GSSAPI")
            } else {
                t(
                    "Только Kerberos · Windows SSPI",
                    "Kerberos only · Windows SSPI",
                )
            },
        );
    }
    if *mode == Nla::SystemKerberosOnly && cfg!(target_os = "linux") {
        ui.small(t(
            "Укажите полное DNS-имя и пользователь@ДОМЕН. KDC выбирает система. Для каждого входа нужен новый ввод пароля для CredSSP. Для шлюза отдельно включите Kerberos HTTP. Без NTLM.",
            "Use a DNS FQDN and user@REALM. The system selects the KDC. Enter a password for CredSSP on each login. For a gateway, separately enable HTTP Kerberos. No NTLM fallback.",
        ));
    } else if *mode == Nla::SystemKerberosOnly {
        ui.small(t(
            "Требуется Windows. KDC выбирает система. Нужны полное DNS-имя и пользователь@ДОМЕН. Без перехода на NTLM.",
            "Requires Windows. The system selects the KDC. Use a DNS FQDN and user@REALM. No NTLM fallback.",
        ));
    }
    if let Nla::KerberosOnly { kdc_port } = mode {
        warning(
            ui,
            t(
                "Вход недоступен: в профиле выбран режим «Только Kerberos» с локальным KDC.",
                "Sign-in unavailable: this profile uses Kerberos only with a local KDC.",
            ),
        );
        ui.label(t(
            "Системный провайдер Kerberos недоступен для этого KDC. Перехода на NTLM не будет.",
            "The system Kerberos provider is unavailable for this KDC. No NTLM fallback.",
        ));
        ui.horizontal(|ui| {
            ui.label("KDC TCP 127.0.0.1:");
            ui.add_enabled(false, egui::DragValue::new(kdc_port));
        });
        ui.small(t(
            "Порт KDC сохранён для совместимости. Запросы к локальному KDC не отправляются. Для отказа от изменений нажмите «Отмена».",
            "The KDC port is retained for compatibility. No request goes to the local KDC. Cancel to discard changes.",
        ));
    }
}
