//! Explicit one-session consent; login and reader forwarding are independent.
use super::{Language, ProfileMeta, Protocol, Ui, dialogs::security_clicked, egui};
use crate::state::RdpOnce;
use ptsr_model::rdp::{
    Nla,
    card::{Control, SignIn, Slot, State, ordinary_target},
};
use std::{
    sync::{
        atomic::{AtomicU64, Ordering},
        mpsc,
    },
    time::{Duration, Instant},
};

type Rows = Option<Vec<Slot>>;
static NEXT: AtomicU64 = AtomicU64::new(1);
struct Pending {
    start: Instant,
    rx: mpsc::Receiver<Rows>,
}
pub(crate) struct Choice {
    profile: ProfileMeta,
    epoch: u64,
    id: u64,
    revision: u64,
    scan: fn() -> Rows,
    ordinary: bool,
    windows: bool,
    all_cards: bool,
    login: bool,
    share: bool,
    selected: Option<usize>,
    pending: Option<Pending>,
    rows: Rows,
    failed: bool,
}
impl Choice {
    pub(super) fn new(profile: ProfileMeta, epoch: u64, scan: fn() -> Rows) -> Self {
        Self {
            profile,
            epoch,
            id: NEXT.fetch_add(1, Ordering::Relaxed),
            revision: 0,
            scan,
            ordinary: false,
            windows: false,
            all_cards: false,
            login: false,
            share: false,
            selected: None,
            pending: None,
            rows: None,
            failed: false,
        }
    }
    // Returning to the same combination must not resurrect its old submit
    // button. Keep the scan and keyboard focus intact while making a choice.
    pub(super) fn confirmation_id(&self) -> (u64, u64) {
        (self.id, self.revision)
    }
    pub(super) fn clear(&mut self) {
        self.id = NEXT.fetch_add(1, Ordering::Relaxed);
        self.selected = None;
        self.pending = None;
        self.rows = None;
        self.failed = false;
    }
    fn refresh(&mut self) {
        self.clear();
        let scan = self.scan;
        let (tx, rx) = mpsc::sync_channel(1);
        if std::thread::Builder::new()
            .name("pt-card-list".into())
            .spawn(move || {
                let _ = tx.send(scan());
            })
            .is_ok()
        {
            self.pending = Some(Pending {
                start: Instant::now(),
                rx,
            });
        } else {
            self.failed = true;
        }
    }
    fn poll(&mut self) {
        let Some(pending) = self.pending.as_ref() else {
            return;
        };
        self.rows = if pending.start.elapsed() >= Duration::from_secs(8) {
            None
        } else {
            match pending.rx.try_recv() {
                Err(mpsc::TryRecvError::Empty) => return,
                Ok(rows) => rows.filter(|v| {
                    v.len() <= 128
                        && v.iter().enumerate().all(|(i, r)| {
                            !v[..i]
                                .iter()
                                .any(|other| other.name().eq_ignore_ascii_case(r.name()))
                        })
                }),
                _ => None,
            }
        };
        self.failed = self.rows.is_none();
        self.pending = None;
    }
    fn can_login(&self) -> bool {
        !matches!(self.profile.rdp_options.nla, Nla::KerberosOnly { .. })
            && Nla::SystemKerberosOnly.valid_for(&self.profile.host, &self.profile.username)
    }
    fn selected(&self) -> Option<&Slot> {
        self.rows.as_ref()?.get(self.selected?)
    }
    fn valid(&self, epoch: u64) -> bool {
        if self.windows || self.all_cards {
            return self.windows
                && self.all_cards
                && !self.ordinary
                && !self.login
                && !self.share
                && self.epoch == epoch
                && cfg!(all(windows, target_arch = "x86_64"))
                && ptsr_model::rdp::card::windows_target(&self.profile);
        }
        if self.ordinary {
            return self.epoch == epoch
                && cfg!(all(windows, target_arch = "x86_64"))
                && !self.login
                && !self.share
                && ordinary_target(&self.profile)
                && self.selected().is_some();
        }
        self.profile.protocol == Protocol::Rdp
            && self.profile.gateway.is_none()
            && !self.profile.username.trim().is_empty()
            && self.epoch == epoch
            && (self.login || self.share)
            && (!self.login || self.can_login())
            && (!self.share || self.selected().is_some())
    }
    pub(super) fn take(self, epoch: u64) -> Option<(ProfileMeta, RdpOnce)> {
        if !self.valid(epoch) {
            return None;
        }
        if self.windows {
            return Some((
                self.profile,
                RdpOnce::WindowsSession {
                    mode: self.windows,
                    cards: self.all_cards,
                },
            ));
        }
        if self.ordinary {
            let local = self.selected()?.clone();
            return Some((self.profile, RdpOnce::OrdinaryCertificate(local)));
        }
        let slot = if self.share {
            Some(self.selected()?.clone())
        } else {
            None
        };
        Some((
            self.profile,
            RdpOnce::WindowsCard {
                login: self.login,
                slot,
            },
        ))
    }
    pub(super) fn pick_only(&mut self, ui: &mut Ui, lang: Language) -> Option<Slot> {
        self.readers(ui, lang);
        self.selected().cloned()
    }
    fn readers(&mut self, ui: &mut Ui, lang: Language) {
        let t = |a, b| lang.text(a, b);
        if ui
            .add_enabled(
                self.pending.is_none(),
                egui::Button::new(t("Найти карты на этом ПК", "Scan this PC for cards")),
            )
            .clicked()
        {
            self.refresh();
        }
        // Dropping this receiver cancels only the wait, not an OS operation.
        // Handle an explicit cancellation before accepting an already queued reply.
        if self.pending.is_some()
            && security_clicked(&ui.button(t("Не ждать ответа", "Stop waiting")))
        {
            self.clear();
            ui.ctx().request_repaint();
            return;
        }
        self.poll();
        if self.pending.is_some() {
            ui.ctx().request_repaint_after(Duration::from_millis(100));
            ui.label(t("Проверка…", "Checking…"));
        } else if self.failed {
            ui.label(t(
                "Считыватели недоступны. Повторите поиск.",
                "Cannot list readers. Scan again.",
            ));
        } else if let Some(rows) = &self.rows {
            if rows.is_empty() {
                ui.label(t(
                    "Нет считывателей с картой.",
                    "No readers with a card inserted.",
                ));
            }
            // A row must never inherit the ID of “Stop waiting” or a previous scan.
            ui.push_id(("card-readers", self.id), |ui| {
                for (index, row) in rows.iter().enumerate() {
                    if security_clicked(&ui.radio(self.selected == Some(index), row.name()))
                        && self.selected != Some(index)
                    {
                        self.selected = Some(index);
                        self.revision += 1;
                    }
                }
            });
        }
    }
    fn windows_choice(&mut self, ui: &mut Ui, lang: Language) -> bool {
        let t = |a, b| lang.text(a, b);
        if !cfg!(all(windows, target_arch = "x86_64"))
            || !ptsr_model::rdp::card::windows_target(&self.profile)
        {
            return false;
        }
        if ui
            .add_enabled(
                !self.login && !self.share && !self.ordinary,
                egui::Checkbox::new(
                    &mut self.windows,
                    t(
                        "Обычный вход Windows по смарт-карте",
                        "Standard Windows smart-card sign-in",
                    ),
                ),
            )
            .changed()
        {
            self.all_cards = false;
            self.clear();
        }
        if !self.windows {
            return false;
        }
        ui.label(t("Окно PTSR с компонентом Windows 11 24H2+. В системном запросе выберите смарт-карту и проверьте имя пользователя. PIN вводите только в Windows.","PTSR window with the Windows 11 24H2+ control. Select your smart card and check the account in the Windows prompt. Only enter the PIN in Windows."));
        ui.small(t("Windows проверяет сертификат сервера. CredSSP: Windows может выбрать NTLM; окно не ограничено картой. Без Restricted Admin и автоповтора. Профили с закреплённым сертификатом сервера не поддерживаются.","Windows validates the server. CredSSP may negotiate NTLM; the prompt can offer other methods. No Restricted Admin or automatic retry. A saved server pin is not supported."));
        ui.separator();
        if ui
            .checkbox(
                &mut self.all_cards,
                t(
                    "Разрешить этому серверу доступ ко ВСЕМ смарт-картам на время сеанса",
                    "Allow this server to access ALL smart cards for this session",
                ),
            )
            .changed()
        {
            self.revision += 1;
        }
        ui.small(t("Это не выбор одного считывателя. Приложения сеанса смогут обращаться и к картам, добавленным позднее. Отзыв закроет сеанс.","This is not a single-reader grant. Session apps may also access cards inserted later. Revoking closes this session."));
        true
    }
    fn local_check(&mut self, ui: &mut Ui, lang: Language) -> bool {
        let t = |a, b| lang.text(a, b);
        let local = cfg!(all(windows, target_arch = "x86_64")) && ordinary_target(&self.profile);
        if ui
            .add_enabled(
                local && !self.login && !self.share,
                egui::Checkbox::new(
                    &mut self.ordinary,
                    t(
                        "Обычный вход по смарт-карте: локальная проверка",
                        "Standard smart-card sign-in: local check",
                    ),
                ),
            )
            .changed()
        {
            // A scan for login can never become consent to redirect, or vice versa.
            self.clear();
        }
        if self.ordinary {
            ui.label(t(
                "Здесь только проверка, без делегирования через CredSSP. Можно проверить наличие TSSSP и выбрать сертификат в Windows. Без подключения, пароля и перенаправления карты.",
                "Local check only; no CredSSP delegation. You can check for TSSSP and select a certificate in Windows. No connection, password or card forwarding.",
            ));
            ui.small(t(
                "Выберите карту только для этой проверки. Разрешение действует 90 секунд после подтверждения.",
                "Choose a card for this check only. Consent expires 90 seconds after confirmation.",
            ));
            self.readers(ui, lang);
        } else if !local {
            ui.small(t(
                "Для проверки нужны Windows x64, прямой маршрут, полное DNS-имя, пользователь@домен и выбор системного Kerberos в профиле.",
                "Checking requires Windows x64, direct RDP, FQDN, user@domain and system Kerberos selected in the profile.",
            ));
        }
        self.ordinary
    }

    pub(super) fn ui(
        &mut self,
        ui: &mut Ui,
        lang: Language,
        profile: Option<&ProfileMeta>,
        epoch: u64,
        ready: bool,
    ) -> bool {
        let t = |a, b| lang.text(a, b);
        ui.heading(t("Смарт-карты Windows • RDP", "Windows smart cards • RDP"));
        if !ready || self.epoch != epoch || profile != Some(&self.profile) {
            self.clear();
            self.ordinary = false;
            self.windows = false;
            self.all_cards = false;
            self.login = false;
            self.share = false;
            ui.label(t(
                "Подключение изменилось или недоступно. Откройте окно заново.",
                "Connection changed or unavailable. Reopen this dialog.",
            ));
            return false;
        }
        ui.push_id(self.id,|ui|{
            let height=(ui.ctx().content_rect().height()-190.).clamp(72.,465.);
            egui::ScrollArea::vertical().max_height(height).show(ui,|ui|{
                let p=&self.profile;
                ui.strong(&p.name);ui.label(format!("{}:{} · {}",p.host,p.port,p.username));
                if let Some(g)=p.rdp_options.rd_gateway && let Some((host,port,_))=g.parts(){ui.label(format!("RD Gateway: {host}:{port} · {}",g.identity()));}
                ui.separator();
                ui.label(t("Одна попытка. Без диска, буфера обмена и автоповтора. Профиль не изменится.","One attempt. No drive, clipboard or automatic retry. Profile stays unchanged."));
                if self.windows_choice(ui,lang) || self.local_check(ui, lang) {
                    return;
                }
                let can_login=self.can_login();
                if ui.add_enabled(can_login,egui::Checkbox::new(&mut self.login,t("Restricted Admin: сертификат карты Windows","Restricted Admin: Windows card certificate"))).changed(){self.revision+=1;}
                ui.small(t("Для Restricted Admin нужны полное DNS-имя, пользователь@домен, системный Kerberos и права администратора сервера.","Restricted Admin requires FQDN, user@domain, system Kerberos and server administrator rights."));
                if self.login{ui.label(t("В окне Windows выберите сертификат карты. На пароль не переключаемся.","Select a card certificate in Windows. No password fallback."));}
                else{ui.label(t("Вход — как в профиле.","Sign-in follows the saved profile."));}
                ui.separator();
                if ui.checkbox(&mut self.share,t("Разрешить удалённым приложениям доступ к карте","Allow remote applications to use a card")).changed(){self.clear();}
                if self.share{
                    ui.label(t("Разрешайте только доверенному серверу. Программы сеанса смогут обращаться к карте, в том числе для подписи. Выберите один считыватель отдельно от входа.","Only allow a trusted server. Session applications can use the card, including for signing. Select one reader independently of sign-in."));
                    ui.small(t("Для ЭЦП нужен токен PC/SC. Подписывайте документ в удалённой программе. PIN в PTSR не вводите.","For signing use a PC/SC token in the remote app. Do not enter a PIN in PTSR."));
                    self.readers(ui,lang);
                }
            });
            ui.separator();
            if self.ordinary && let Some(slot)=self.selected(){ui.label(format!("{}: {}",t("Только локально","Local only"),slot.name()));}
            if self.share && let Some(slot)=self.selected(){ui.label(format!("{}: {}",t("Доступ","Forward"),slot.name()));}
            ui.push_id(("card-confirm",self.confirmation_id()),|ui|{
                let action=if self.windows {t("Войти через Windows один раз","Connect via Windows once")} else if self.ordinary {t("Разово проверить и выбрать сертификат","Check once and select certificate")} else if self.login {t("Разово: Restricted Admin","Connect once: Restricted Admin")} else {t("Подключиться один раз","Connect once")};
                let button=ui.add_enabled(self.valid(epoch),egui::Button::new(action));
                security_clicked(&button)
            }).inner
        }).inner
    }
}

pub(super) fn status(ui: &mut Ui, lang: Language, control: &Control) {
    let t = |a, b| lang.text(a, b);
    match control.sign_in() {
        SignIn::Profile => (),
        SignIn::RestrictedAdmin => {
            ui.label(t(
                "Выбран Restricted Admin с сертификатом Windows.",
                "Restricted Admin with a Windows certificate selected.",
            ));
        }
        SignIn::OrdinaryCertificate if control.redirect() => {
            if control.state() == State::Requested {
                ui.label(t(
                    "Отдельное окно Windows RDP • разрешены все смарт-карты.",
                    "Windows RDP window • all smart cards allowed.",
                ));
                if security_clicked(&ui.button(t(
                    "Отозвать доступ и отключиться",
                    "Revoke access and disconnect",
                ))) {
                    control.stop();
                }
            } else {
                ui.label(t(
                    "Разрешение Windows отозвано.",
                    "Windows permission revoked.",
                ));
            }
            return;
        }
        SignIn::OrdinaryCertificate => {
            ui.label(t(
                "Обычный вход по сертификату недоступен. Повтора с паролем нет.",
                "Standard certificate sign-in is unavailable. No password retry.",
            ));
        }
    }
    if !control.redirect() {
        ui.label(t(
            "Доступ к карте в сеансе не запрошен.",
            "No card forwarding requested.",
        ));
        return;
    }
    let state = control.state();
    ui.label(match state {
        State::Requested => t("Карта: ожидание канала.", "Card: waiting for channel."),
        State::Announced => t(
            "Карта: ожидание ответа сервера.",
            "Card: waiting for server.",
        ),
        State::Accepted if control.exchanged() => t(
            "Обмен с картой состоялся. Подпись проверьте в удалённой программе.",
            "The card responded. Verify signatures in the remote application.",
        ),
        State::Accepted => t(
            "Сервер принял считыватель. Подпись проверяйте в удалённой программе.",
            "Server accepted the reader. Verify signatures in the remote application.",
        ),
        State::Removed => t(
            "Карта извлечена или недоступна.",
            "Card removed or unavailable.",
        ),
        State::Denied => t(
            "Канал карты отклонён или недоступен.",
            "Card channel declined or unavailable.",
        ),
        State::Closed => t("Доступ к карте закрыт.", "Card access closed."),
    });
    if matches!(state, State::Requested | State::Announced | State::Accepted)
        && security_clicked(&ui.button(t("Отозвать доступ к карте", "Revoke card access")))
    {
        control.stop();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::{
        PtsrApp,
        tests::{fixture, frame_at},
    };
    use crate::{ProviderPanel, ProviderTarget, forms::Dialog, state::Content};
    use egui::{
        Context, FullOutput,
        accesskit::{Action, ActionRequest, TreeId},
    };
    use ptsr_model::{Command, Event, Stage};
    use std::sync::atomic::AtomicU32;
    static SCANS: AtomicU32 = AtomicU32::new(0);
    fn synthetic() -> Rows {
        SCANS.fetch_add(1, Ordering::Relaxed);
        Some(vec![Slot::new("Reader A", 1)?, Slot::new("Reader B", 2)?])
    }
    struct Host;
    impl ProviderPanel for Host {
        fn card_catalog(&self) -> Option<fn() -> Rows> {
            Some(synthetic)
        }
        fn show(&mut self, _: &mut Ui, _: Language, _: ProviderTarget) -> bool {
            false
        }
        fn end_pass(&mut self) {}
    }
    fn press(out: &FullOutput, label: &str) -> egui::Event {
        let nodes = &out.platform_output.accesskit_update.as_ref().unwrap().nodes;
        let target_node = nodes
            .iter()
            .find_map(|(id, n)| {
                (n.label() == Some(label) && !n.is_disabled() && n.supports_action(Action::Click))
                    .then_some(*id)
            })
            .unwrap_or_else(|| {
                panic!(
                    "inactive {label} {:?}",
                    nodes
                        .iter()
                        .filter_map(|(_, n)| n.label())
                        .collect::<Vec<_>>()
                )
            });
        egui::Event::AccessKitActionRequest(ActionRequest {
            action: Action::Click,
            target_tree: TreeId::ROOT,
            target_node,
            data: None,
        })
    }
    #[test]
    #[cfg(all(windows, target_arch = "x86_64"))]
    fn windows_ordinary_ui_separates_mode_and_all_readers_without_scan() {
        use crate::app::tests::has_text;
        for lang in [Language::En, Language::Ru] {
            let t = |a, b| lang.text(a, b);
            let (mut app, _events, commands) = fixture();
            let ctx = Context::default();
            ctx.enable_accesskit();
            // Apply the fixture's initial snapshot before selecting its profile.
            let _ = frame_at(&mut app, &ctx, 0.05, vec![], egui::vec2(1100., 800.));
            let mut p = select(&mut app);
            p.host = "win.lab.invalid".into();
            p.rdp_options.rd_gateway = None;
            p.gateway = None;
            app.ws.snapshot.profiles[0] = p.clone();
            app.ws.snapshot.settings.language = lang;
            let epoch = app.ws.book_epoch;
            let mut choice =
                Choice::new(p.clone(), epoch, || panic!("mode selection must not scan"));
            let mut draw = |events| {
                ctx.run_ui(
                    egui::RawInput {
                        events,
                        ..Default::default()
                    },
                    |ui| {
                        let _ = choice.ui(ui, lang, Some(&p), epoch, true);
                    },
                )
            };
            let out = draw(vec![]);
            let mode = t(
                "Обычный вход Windows по смарт-карте",
                "Standard Windows smart-card sign-in",
            );
            draw(vec![press(&out, mode)]);
            let out = draw(vec![]);
            let grant = t(
                "Разрешить этому серверу доступ ко ВСЕМ смарт-картам на время сеанса",
                "Allow this server to access ALL smart cards for this session",
            );
            assert!(has_text(&out, grant));
            draw(vec![press(&out, grant)]);
            let _ = draw(vec![]);
            assert!(choice.valid(epoch) && !choice.valid(epoch + 1));
            let (target, once) = choice.take(epoch).unwrap();
            app.ws.confirm_rdp_once(target, once);
            let Command::ConnectWindowsCard {
                pane,
                target,
                mut grant,
                ..
            } = commands.try_recv().unwrap()
            else {
                panic!("no card command")
            };
            let Content::Desktop(view) = &app.ws.tab(pane).unwrap().content else {
                panic!()
            };
            let control = view.card.as_ref().unwrap();
            assert!(view.no_drive_or_text && control.redirect() && grant.is_windows_session());
            assert!(
                grant.slot().is_none() && !grant.announce() && grant.take_check(&target).is_none()
            );
            let permit = grant.take_windows(&target).unwrap();
            assert!(permit.live());
            control.stop();
            assert!(!permit.live());
            assert!(commands.try_recv().is_err());
        }
    }
    fn select(app: &mut PtsrApp) -> ProfileMeta {
        app.ws.snapshot.settings.language = Language::En;
        let p = &mut app.ws.snapshot.profiles[0];
        p.protocol = Protocol::Rdp;
        p.port = 3389;
        p.username = "qa@fixture.invalid".into();
        p.rdp_options.nla = Nla::ConfirmNtlm;
        let saved = p.clone();
        app.ws.pick(&saved.id);
        saved
    }

    #[cfg(all(windows, target_arch = "x86_64"))]
    fn select_ordinary(app: &mut PtsrApp) -> ProfileMeta {
        let mut p = select(app);
        assert!(!ordinary_target(&p));
        p.rdp_options.nla = Nla::SystemKerberosOnly;
        app.ws.snapshot.profiles[0] = p.clone();
        p
    }

    #[cfg(all(windows, target_arch = "x86_64"))]
    #[test]
    fn ordinary_certificate_consent_ru_en_is_local_and_single_use() {
        use crate::app::tests::has_text;
        struct LocalOnly;
        impl ProviderPanel for LocalOnly {
            fn card_catalog(&self) -> Option<fn() -> Rows> {
                Some(|| Some(vec![Slot::new("Synthetic local", 9)?]))
            }
            fn show(&mut self, _: &mut Ui, _: Language, _: ProviderTarget) -> bool {
                false
            }
            fn end_pass(&mut self) {}
        }
        for lang in [Language::En, Language::Ru] {
            let t = |a, b| lang.text(a, b);
            let (mut app, _events, commands) = fixture();
            let ctx = Context::default();
            ctx.enable_accesskit();
            let size = egui::vec2(1100., 800.);
            let mut time = 0.;
            let mut step = |app: &mut PtsrApp, events| {
                time += 0.05;
                frame_at(app, &ctx, time, events, size)
            };
            step(&mut app, vec![]);
            let saved = select_ordinary(&mut app);
            app.ws.snapshot.settings.language = lang;
            app.provider = Some(Box::new(LocalOnly));
            let menu = |app: &mut PtsrApp, events| {
                ctx.run_ui(
                    egui::RawInput {
                        events,
                        ..Default::default()
                    },
                    |ui| app.connection_menu(ui, lang),
                )
            };
            let out = menu(&mut app, vec![]);
            menu(
                &mut app,
                vec![press(
                    &out,
                    t("RDP: смарт-карты Windows…", "RDP: Windows smart cards…"),
                )],
            );
            for _ in 0..3 {
                step(&mut app, vec![]);
            }
            let out = step(&mut app, vec![]);
            let toggle = t(
                "Обычный вход по смарт-карте: локальная проверка",
                "Standard smart-card sign-in: local check",
            );
            step(&mut app, vec![press(&out, toggle)]);
            let out = step(&mut app, vec![]);
            assert!(has_text(&out, "TSSSP") && !has_text(&out, "Restricted Admin"));
            assert!(!has_text(
                &out,
                t(
                    "Разрешить удалённым приложениям",
                    "Allow remote applications"
                )
            ));
            assert!(
                matches!(&app.dialog,Some(Dialog::WindowsCard(c)) if c.ordinary && !c.valid(app.ws.book_epoch) && c.pending.is_none())
            );
            let scan = t("Найти карты на этом ПК", "Scan this PC for cards");
            let submit = t(
                "Разово проверить и выбрать сертификат",
                "Check once and select certificate",
            );
            let mut stale = None;
            for pass in 0..2 {
                let out = step(&mut app, vec![]);
                step(&mut app, vec![press(&out, scan)]);
                let deadline = Instant::now() + Duration::from_secs(3);
                while !matches!(&app.dialog, Some(Dialog::WindowsCard(c)) if c.rows.is_some()) {
                    assert!(Instant::now() < deadline);
                    std::thread::yield_now();
                    step(&mut app, vec![]);
                }
                let out = step(&mut app, vec![]);
                step(&mut app, vec![press(&out, "Synthetic local")]);
                let out = step(&mut app, vec![]);
                let confirm = press(&out, submit);
                assert!(commands.try_recv().is_err());
                if pass == 0 {
                    stale = Some(confirm);
                    step(&mut app, vec![press(&out, toggle)]);
                    assert!(
                        matches!(&app.dialog,Some(Dialog::WindowsCard(c)) if !c.ordinary && c.rows.is_none() && !c.share && !c.login)
                    );
                    let out = step(&mut app, vec![]);
                    step(&mut app, vec![press(&out, toggle)]);
                } else {
                    step(&mut app, vec![stale.take().unwrap()]);
                    assert!(commands.try_recv().is_err());
                    step(&mut app, vec![confirm]);
                }
            }
            let Command::ConnectWindowsCard {
                pane,
                target,
                mut grant,
                ..
            } = commands.try_recv().unwrap()
            else {
                panic!("expected a dedicated smart-card command");
            };
            assert!(target == saved && app.ws.profile() == Some(&saved));
            let Content::Desktop(view) = &app.ws.tab(pane).unwrap().content else {
                panic!()
            };
            let control = view.card.as_ref().unwrap();
            assert!(view.no_drive_or_text && !control.redirect() && !grant.announce());
            assert!(grant.sign_in() == SignIn::OrdinaryCertificate && grant.slot().is_none());
            let check = grant.take_check(&target).unwrap();
            assert!(
                check.live() && Some(check.insertion()) == Slot::new("Synthetic local", 9).as_ref()
            );
            assert_eq!(
                check.destination(),
                (saved.host.as_str(), saved.port, saved.username.as_str())
            );
            assert!(grant.take_check(&target).is_none());
            app.ws.cancel_rdp_login(pane);
            assert!(!check.live());
            app.ws.reconnect_rdp(pane);
            assert!(
                commands
                    .try_iter()
                    .all(|c| matches!(c, Command::Close(_) | Command::SaveLayout(_)))
            );
        }
    }

    #[cfg(all(windows, target_arch = "x86_64"))]
    #[test]
    fn ordinary_certificate_rejects_conflicting_intent_epoch_and_queued_target_change() {
        let (mut app, _events, commands) = fixture();
        let ctx = Context::default();
        frame_at(&mut app, &ctx, 0., vec![], egui::vec2(800., 500.));
        let mut p = select_ordinary(&mut app);
        let local = Slot::new("A", 1).unwrap();
        let mut choice = Choice::new(p.clone(), 42, || panic!("unexpected scan"));
        choice.ordinary = true;
        choice.rows = Some(vec![local.clone()]);
        choice.selected = Some(0);
        assert!(choice.valid(42) && !choice.valid(43));
        choice.login = true;
        assert!(!choice.valid(42));
        choice.login = false;
        choice.share = true;
        assert!(choice.take(42).is_none());
        app.ws
            .confirm_rdp_once(p.clone(), RdpOnce::OrdinaryCertificate(local));
        let Command::ConnectWindowsCard { mut grant, .. } = commands.try_recv().unwrap() else {
            panic!()
        };
        p.username = "changed@fixture.invalid".into();
        assert!(grant.take_check(&p).is_none() && grant.state() == State::Denied);
        assert!(grant.take_check(app.ws.profile().unwrap()).is_none());
    }
    #[test]
    fn d7_reader_consent_via_menu_is_single_session_and_never_implicit() {
        let (mut app, events, commands) = fixture();
        let ctx = Context::default();
        ctx.enable_accesskit();
        let size = egui::vec2(1100., 760.);
        let mut time = 0.;
        let mut step = |app: &mut PtsrApp, events| {
            time += 0.05;
            frame_at(app, &ctx, time, events, size)
        };
        step(&mut app, vec![]);
        let saved = select(&mut app);
        app.provider = Some(Box::new(Host));
        let menu = |app: &mut PtsrApp, events| {
            ctx.run_ui(
                egui::RawInput {
                    events,
                    screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, size)),
                    ..Default::default()
                },
                |ui| app.connection_menu(ui, Language::En),
            )
        };
        let out = menu(&mut app, vec![]);
        menu(&mut app, vec![press(&out, "RDP: Windows smart cards…")]);
        assert!(matches!(app.dialog, Some(Dialog::WindowsCard(_))));
        for _ in 0..3 {
            step(&mut app, vec![]);
        }
        let out = step(&mut app, vec![]);
        step(
            &mut app,
            vec![press(&out, "Allow remote applications to use a card")],
        );
        step(&mut app, vec![]);
        let out = step(&mut app, vec![]);
        assert_eq!(SCANS.load(Ordering::Acquire), 0);
        assert!(commands.try_recv().is_err());
        step(&mut app, vec![press(&out, "Scan this PC for cards")]);
        let deadline = Instant::now() + Duration::from_secs(3);
        while !matches!(&app.dialog,Some(Dialog::WindowsCard(choice)) if choice.rows.is_some()) {
            assert!(Instant::now() < deadline);
            std::thread::yield_now();
            step(&mut app, vec![]);
        }
        let out = step(&mut app, vec![]);
        assert!(
            matches!(&app.dialog,Some(Dialog::WindowsCard(choice)) if !choice.valid(app.ws.book_epoch))
        );
        step(&mut app, vec![press(&out, "Reader B")]);
        let out = step(&mut app, vec![]);
        assert!(commands.try_recv().is_err());
        step(&mut app, vec![press(&out, "Connect once")]);
        let Command::ConnectWindowsCard {
            pane,
            target,
            grant,
            ..
        } = commands.try_recv().unwrap()
        else {
            panic!("wrong command")
        };
        assert!(target == saved && app.ws.profile() == Some(&saved));
        assert!(!grant.card_login() && grant.live());
        assert!(grant.slot() == Slot::new("Reader B", 2).as_ref());
        assert_eq!(SCANS.load(Ordering::Acquire), 1);
        assert!(app.dialog.is_none());
        let Content::Desktop(view) = &app.ws.tab(pane).unwrap().content else {
            panic!()
        };
        assert!(view.no_drive_or_text && view.card.is_some());
        assert!(grant.announce());
        grant.confirm(true);
        let popup = |events| {
            ctx.run_ui(
                egui::RawInput {
                    events,
                    ..Default::default()
                },
                |ui| status(ui, Language::En, view.card.as_ref().unwrap()),
            )
        };
        let out = popup(vec![]);
        popup(vec![press(&out, "Revoke card access")]);
        assert!(!grant.live());
        events
            .send(Event::State {
                pane,
                stage: Stage::Failed,
                message: String::new(),
            })
            .unwrap();
        step(&mut app, vec![]);
        assert!(app.ws.tab(pane).unwrap().ended());
        app.ws.reconnect_rdp(pane);
        assert!(
            commands
                .try_iter()
                .all(|c| matches!(c, Command::SaveLayout(_)))
        );
    }
    #[test]
    fn d7_card_login_only_binds_saved_target_and_dies_with_pane() {
        for size in [egui::vec2(433., 300.), egui::vec2(1120., 720.)] {
            let (mut app, _events, commands) = fixture();
            let ctx = Context::default();
            ctx.enable_accesskit();
            let mut time = 0.;
            let mut step = |app: &mut PtsrApp, events| {
                time += 0.05;
                frame_at(app, &ctx, time, events, size)
            };
            step(&mut app, vec![]);
            let saved = select(&mut app);
            let epoch = app.ws.book_epoch;
            for stale in [true, false] {
                app.dialog = Some(Dialog::WindowsCard(Box::new(Choice::new(
                    saved.clone(),
                    epoch,
                    || None,
                ))));
                for _ in 0..4 {
                    step(&mut app, vec![]);
                }
                let out = step(&mut app, vec![]);
                let nodes = &out.platform_output.accesskit_update.as_ref().unwrap().nodes;
                assert!(nodes.iter().any(|(_, n)| {
                    n.label() == Some("Restricted Admin: Windows card certificate")
                        && n.supports_action(Action::Click)
                }));
                step(
                    &mut app,
                    vec![press(&out, "Restricted Admin: Windows card certificate")],
                );
                let out = step(&mut app, vec![]);
                let confirm = press(&out, "Connect once: Restricted Admin");
                if stale {
                    app.ws.snapshot.profiles[0].host = "other.invalid".into();
                }
                step(&mut app, vec![confirm]);
                if stale {
                    assert!(commands.try_recv().is_err());
                    app.ws.snapshot.profiles[0] = saved.clone();
                }
            }
            let Command::ConnectWindowsCard {
                pane,
                target,
                grant,
                ..
            } = commands.try_recv().unwrap()
            else {
                panic!("unexpected password command")
            };
            assert!(
                target == saved && grant.card_login() && grant.slot().is_none() && grant.live()
            );
            app.ws.close(pane);
            assert!(!grant.live());
        }
    }
    #[test]
    fn d7_queued_login_is_bound_before_the_worker_receives_it() {
        let (mut app, _events, commands) = fixture();
        let ctx = Context::default();
        frame_at(&mut app, &ctx, 0., vec![], egui::vec2(850., 600.));
        let mut target = select(&mut app);
        app.ws.confirm_rdp_once(
            target.clone(),
            RdpOnce::WindowsCard {
                login: true,
                slot: None,
            },
        );
        let Command::ConnectWindowsCard { grant, .. } = commands.try_recv().unwrap() else {
            panic!("expected a one-shot card command");
        };
        target.port += 1;
        assert!(!grant.bind_login(&target));
        assert!(grant.state() == State::Denied);
        target.port -= 1;
        assert!(!grant.bind_login(&target));
    }

    #[test]
    fn d7_resource_toggle_discards_old_card_confirmations() {
        struct Inventory;
        impl ProviderPanel for Inventory {
            fn card_catalog(&self) -> Option<fn() -> Rows> {
                Some(|| Some(vec![Slot::new("Reader test", 5)?]))
            }
            fn show(&mut self, _: &mut Ui, _: Language, _: ProviderTarget) -> bool {
                false
            }
            fn end_pass(&mut self) {}
        }
        let (mut app, _events, commands) = fixture();
        let ctx = Context::default();
        ctx.enable_accesskit();
        let size = egui::vec2(1100., 880.);
        frame_at(&mut app, &ctx, 0., vec![], size);
        select(&mut app);
        app.provider = Some(Box::new(Inventory));
        let mut draw = |events| {
            let mut ok = false;
            let output = ctx.run_ui(
                egui::RawInput {
                    screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, size)),
                    events,
                    ..Default::default()
                },
                |ui| {
                    if let Some(Dialog::LocalResources(mut form)) = app.dialog.take() {
                        ok |= form.ui(&mut app, ui, Language::En);
                        app.dialog = Some(Dialog::LocalResources(form));
                    } else {
                        app.resource_menu(ui, Language::En);
                    }
                },
            );
            (output, ok)
        };
        let menu = draw(vec![]).0;
        draw(vec![press(&menu, "RDP: local resources…")]);
        let toggle = "Access to one PC/SC card";
        let submit = "Connect once with selection";
        let out = draw(vec![]).0;
        let stale = press(&out, submit);
        let on = draw(vec![press(&out, toggle)]).0;
        assert!(!draw(vec![press(&on, toggle)]).1);
        let (current, submitted) = draw(vec![stale]);
        assert!(!submitted);
        assert!(draw(vec![press(&current, submit)]).1);
        assert!(commands.try_recv().is_err());
    }

    #[test]
    fn d7_ordinary_request_status_never_claims_admin_or_reader_consent() {
        use crate::app::tests::has_text;
        use ptsr_model::rdp::card::Grant;

        let ctx = Context::default();
        ctx.enable_accesskit();
        let (control, request) = Grant::ordinary_certificate();
        request.denied();
        for lang in [Language::Ru, Language::En] {
            let out = ctx.run_ui(Default::default(), |ui| status(ui, lang, &control));
            assert!(has_text(
                &out,
                lang.text(
                    "Обычный вход по сертификату недоступен",
                    "Standard certificate sign-in is unavailable"
                )
            ));
            assert!(!has_text(&out, "Restricted Admin"));
            assert!(has_text(
                &out,
                lang.text(
                    "Доступ к карте в сеансе не запрошен",
                    "No card forwarding requested"
                )
            ));
            let nodes = &out.platform_output.accesskit_update.as_ref().unwrap().nodes;
            assert!(
                !nodes
                    .iter()
                    .any(|(_, n)| n.role() == egui::accesskit::Role::Button)
            );
        }
    }

    #[test]
    fn d7_returning_to_a_prior_login_or_reader_requires_fresh_confirmation() {
        let (mut app, _events, commands) = fixture();
        let ctx = Context::default();
        frame_at(&mut app, &ctx, 0., vec![], egui::vec2(800., 500.));
        let profile = select(&mut app);
        ctx.enable_accesskit();
        for login in [false, true] {
            let mut choice = Choice::new(profile.clone(), 7, || panic!("unexpected scan"));
            choice.login = login;
            choice.share = true;
            choice.rows = Some(vec![
                Slot::new("Reader A", 1).unwrap(),
                Slot::new("Reader B", 2).unwrap(),
            ]);
            choice.selected = Some(0);
            let mut paint = |events| {
                let mut connect = false;
                let out = ctx.run_ui(
                    egui::RawInput {
                        events,
                        ..Default::default()
                    },
                    |ui| connect |= choice.ui(ui, Language::En, Some(&profile), 7, true),
                );
                (out, connect)
            };
            let submit = if login {
                "Connect once: Restricted Admin"
            } else {
                "Connect once"
            };
            let toggle = "Restricted Admin: Windows card certificate";
            for pair in [[toggle, toggle], ["Reader B", "Reader A"]] {
                let old = press(&paint(vec![]).0, submit);
                for label in pair {
                    let action = press(&paint(vec![]).0, label);
                    assert!(!paint(vec![action]).1);
                }
                let (current, connect) = paint(vec![old]);
                assert!(!connect, "stale confirmation accepted: {pair:?}");
                assert!(paint(vec![press(&current, submit)]).1);
            }
            assert!(choice.login == login && choice.selected == Some(0));
        }
        assert!(commands.try_recv().is_err());
    }

    #[test]
    fn d7_stop_waiting_rejects_late_and_already_queued_scans() {
        let (mut app, _events, commands) = fixture();
        let startup = Context::default();
        frame_at(&mut app, &startup, 0., vec![], egui::vec2(800., 500.));
        let profile = select(&mut app);
        for (lang, cancel) in [
            (Language::En, "Stop waiting"),
            (Language::Ru, "Не ждать ответа"),
        ] {
            for queued in [false, true] {
                let mut choice = Choice::new(profile.clone(), 7, || panic!("unexpected rescan"));
                choice.share = true;
                choice.login = true;
                let ctx = Context::default();
                ctx.enable_accesskit();
                let paint = |c: &mut Choice, events| {
                    ctx.run_ui(
                        egui::RawInput {
                            events,
                            screen_rect: Some(egui::Rect::from_min_size(
                                egui::Pos2::ZERO,
                                egui::vec2(433., 300.),
                            )),
                            ..Default::default()
                        },
                        |ui| c.readers(ui, lang),
                    )
                };
                let (tx, rx) = mpsc::channel();
                choice.pending = Some(Pending {
                    start: Instant::now(),
                    rx,
                });
                let id = choice.id;
                let _ = paint(&mut choice, vec![]);
                let out = paint(&mut choice, vec![]);
                let stop = press(&out, cancel);
                let rows = || Some(vec![Slot::new("Synthetic reader", 1).unwrap()]);
                if queued {
                    assert!(tx.send(rows()).is_ok());
                }
                let _ = paint(&mut choice, vec![stop]);
                assert_ne!(choice.id, id);
                assert!(choice.pending.is_none() && choice.rows.is_none());
                assert!(choice.share && choice.login && !choice.valid(7));
                assert!(!choice.failed && choice.selected.is_none());
                assert!(tx.send(rows()).is_err());
                // A new scan has its own channel. No reader is selected on arrival.
                let (next, rx) = mpsc::channel();
                choice.pending = Some(Pending {
                    start: Instant::now(),
                    rx,
                });
                assert!(next.send(rows()).is_ok());
                let _ = paint(&mut choice, vec![]);
                let out = paint(&mut choice, vec![]);
                assert!(!choice.valid(7));
                let _ = paint(&mut choice, vec![press(&out, "Synthetic reader")]);
                assert!(choice.valid(7));
                assert!(commands.try_recv().is_err());
            }
        }
    }
    #[test]
    fn d7_late_stop_waiting_cannot_select_a_reader_after_scan_completion() {
        let (mut app, _events, commands) = fixture();
        let startup = Context::default();
        frame_at(&mut app, &startup, 0., vec![], egui::vec2(800., 500.));
        let profile = select(&mut app);
        for pick_only in [false, true] {
            let ctx = Context::default();
            ctx.enable_accesskit();
            let paint = |c: &mut Choice, events| {
                ctx.run_ui(
                    egui::RawInput {
                        events,
                        ..Default::default()
                    },
                    |ui| {
                        if pick_only {
                            c.pick_only(ui, Language::En);
                        } else {
                            assert!(!c.ui(ui, Language::En, Some(&profile), 7, true));
                        }
                    },
                )
            };
            let mut choice = Choice::new(profile.clone(), 7, || panic!("unexpected rescan"));
            choice.share = true;
            let (tx, rx) = mpsc::channel();
            choice.pending = Some(Pending {
                start: Instant::now(),
                rx,
            });
            let waiting = paint(&mut choice, vec![]);
            let cancel = press(&waiting, "Stop waiting");
            let slot = Slot::new("Reader A", 1).unwrap();
            tx.send(Some(vec![slot.clone()])).unwrap();
            let _ = paint(&mut choice, vec![]);
            assert!(choice.pending.is_none());
            let ready = paint(&mut choice, vec![cancel]);
            assert!(choice.selected().is_none(), "late cancel selected a reader");
            assert!(!choice.valid(7));
            let _ = paint(&mut choice, vec![press(&ready, "Reader A")]);
            assert!(choice.selected() == Some(&slot) && choice.valid(7));
        }
        assert!(commands.try_recv().is_err());
    }
    #[test]
    fn d7_reader_timeout_discards_queued_scan_and_keeps_permissions_independent() {
        let (mut app, _events, commands) = fixture();
        let ctx = Context::default();
        frame_at(&mut app, &ctx, 0., vec![], egui::vec2(800., 500.));
        let profile = select(&mut app);
        for login in [false, true] {
            for share in [false, true] {
                let mut choice = Choice::new(profile.clone(), 7, || panic!("unexpected scan"));
                choice.login = login;
                choice.share = share;
                if share {
                    let (tx, rx) = mpsc::channel();
                    choice.pending = Some(Pending {
                        start: Instant::now() - Duration::from_secs(8),
                        rx,
                    });
                    tx.send(Some(vec![Slot::new("A", 1).unwrap()])).unwrap();
                    choice.poll();
                    assert!(choice.failed && choice.rows.is_none() && !choice.valid(7));
                    assert!(tx.send(None).is_err());
                    choice.clear();
                    choice.rows = Some(vec![Slot::new("A", 2).unwrap()]);
                    choice.selected = Some(0);
                }
                match choice.take(7) {
                    Some((target, RdpOnce::WindowsCard { login: mode, slot })) => {
                        assert!(target == profile && mode == login && (login || share));
                        assert!(slot == share.then(|| Slot::new("A", 2).unwrap()));
                    }
                    None => assert!(!login && !share),
                    _ => panic!("unexpected route"),
                }
            }
        }
        assert!(commands.try_recv().is_err());
    }

    #[test]
    fn d7_stale_catalog_route_or_snapshot_cannot_mint_new_consent() {
        let (mut app, _events, commands) = fixture();
        let ctx = Context::default();
        frame_at(&mut app, &ctx, 0., vec![], egui::vec2(800., 500.));
        let p = select(&mut app);
        let mut choice = Choice::new(p, 3, || None);
        assert!(!choice.valid(3));
        choice.login = true;
        assert!(choice.valid(3));
        assert!(!choice.valid(4));
        choice.profile.rdp_options.nla = Nla::KerberosOnly { kdc_port: 88 };
        assert!(!choice.valid(3));
        choice.login = false;
        choice.share = true;
        let (sender, rx) = mpsc::channel();
        choice.pending = Some(Pending {
            start: Instant::now(),
            rx,
        });
        sender
            .send(Some(vec![
                Slot::new("Same", 4).unwrap(),
                Slot::new("Same", 5).unwrap(),
            ]))
            .unwrap();
        choice.poll();
        assert!(choice.failed && choice.rows.is_none());
        choice.rows = Some(vec![Slot::new("Test", 1).unwrap()]);
        choice.selected = Some(0);
        assert!(choice.valid(3));
        choice.clear();
        assert!(choice.take(3).is_none());
        assert!(commands.try_recv().is_err());
    }
}
