//! Consent and live status for explicitly granted USB, smart-card and token
//! peripherals. Every kind is shown with its negotiated availability; only
//! descriptors from an available backend kind can be selected.
use eframe::egui;
use ptsr_model::rdp::peripheral::{
    Control, Descriptor, Detail, Kind, Offers, Refusal, State, Support,
};
use ptsr_model::{Language, PaneId, ProfileMeta};

pub(super) fn kind_label(lang: Language, kind: Kind) -> &'static str {
    match kind {
        Kind::Usb => lang.text("USB", "USB"),
        Kind::SmartCard => lang.text("Смарт-карта (считыватель)", "Smart card (reader)"),
        Kind::Token => lang.text("Токен", "Token"),
    }
}

fn support_note(lang: Language, support: Support) -> &'static str {
    match support {
        Support::Available => lang.text("доступно", "available"),
        Support::NoBackend => lang.text("адаптер не подключён", "no adapter connected"),
        Support::NoTransport => {
            lang.text("нет штатного RDP-транспорта", "no standard RDP transport")
        }
        Support::PolicyBlocked => lang.text("запрещено политикой", "blocked by policy"),
    }
}

/// Human label always starts with the exact descriptor id, so two devices with
/// identical names and readers remain consciously distinguishable.
pub(super) fn label(lang: Language, descriptor: &Descriptor) -> String {
    let kind = kind_label(lang, descriptor.kind());
    match descriptor.detail() {
        Detail::Usb {
            vendor_id,
            product_id,
            class,
        } => format!(
            "#{} · {kind}: {} · {vendor_id:04x}:{product_id:04x} · class {class:02x}",
            descriptor.id(),
            descriptor.name()
        ),
        Detail::SmartCard { reader } => format!(
            "#{} · {kind}: {} · {reader}",
            descriptor.id(),
            descriptor.name()
        ),
        Detail::Token { model } => format!(
            "#{} · {kind}: {} · {model}",
            descriptor.id(),
            descriptor.name()
        ),
    }
}

/// Consent is bound to one exact descriptor from the negotiated backend offers.
/// A catalog refresh invalidates stale selections rather than rebinding by name.
pub(super) fn consent(
    ui: &mut egui::Ui,
    lang: Language,
    profile: &ProfileMeta,
    ws: &mut crate::state::Workspace,
    selected: &mut Option<Descriptor>,
) -> bool {
    let offers = &ws.peripheral_offers;
    let t = |a, b| lang.text(a, b);
    if selected
        .as_ref()
        .is_some_and(|chosen| !offers.offers(chosen))
    {
        *selected = None;
    }
    // Keep consent and cancellation reachable even with many devices or a
    // small viewport. Do not assign a recycled row's press to a new device.
    let screen = ui.ctx().content_rect();
    ui.set_width((screen.width() - 48.).clamp(350., 560.));
    let height = (screen.height() - 106.).clamp(90., 460.);
    let discovery = egui::ScrollArea::vertical()
        .id_salt(("peripheral-offers", &profile.id))
        .auto_shrink([false, true])
        .max_height(height)
        .show(ui, |ui| device_list(ui, lang, profile, offers, selected))
        .inner;
    if let Some(enabled) = discovery {
        *selected = None;
        ws.send(ptsr_model::Command::SetUsbDiscovery { enabled });
        return false;
    }
    ui.separator();
    ui.horizontal(|ui| {
        let button = ui.add_enabled(
            selected.is_some(),
            egui::Button::new(t("Разрешить на один вход", "Allow for this login")),
        );
        if let Some(device) = selected.as_ref() {
            ui.add(
                egui::Label::new(format!(
                    "{} #{} · {}",
                    t("Выбрано:", "Selected:"),
                    device.id(),
                    device.name()
                ))
                .truncate(),
            )
            .on_hover_text(label(lang, device));
        }
        button.enabled() && super::dialogs::security_clicked(&button)
    })
    .inner
}

fn device_list(
    ui: &mut egui::Ui,
    lang: Language,
    profile: &ProfileMeta,
    offers: &Offers,
    selected: &mut Option<Descriptor>,
) -> Option<bool> {
    let t = |a, b| lang.text(a, b);
    ui.heading(t("Периферия RDP", "RDP peripherals"));
    ui.label(format!(
        "{} — {}@{}:{}",
        profile.name, profile.username, profile.host, profile.port
    ));
    ui.label(t(
        "Доступны только устройства, которые адаптер может реально передать. Разрешение действует на одно выбранное устройство и одну попытку входа, не сохраняется и не открывает PIN, ключи или подпись.",
        "Only devices the adapter can actually route are offered. Permission covers one selected device and one login attempt, is not saved, and never opens a PIN, keys or signing.",
    ));
    ui.label(t(
        "На эту попытку отключаются: диск P:, обмен текстом, принтер и аудио.",
        "For this attempt drive P:, text sharing, printing and audio are disabled.",
    ));
    for kind in Kind::ALL {
        let support = offers.support(kind);
        ui.separator();
        ui.horizontal(|ui| {
            ui.strong(kind_label(lang, kind));
            ui.small(support_note(lang, support));
        });
        if kind == Kind::Usb
            && let Some(running) = offers.usb_discovery()
        {
            let caption = if running {
                t("Остановить поиск USB", "Stop USB discovery")
            } else {
                t("Найти USB (PTSR EP0)", "Find USB (PTSR EP0)")
            };
            if super::dialogs::security_clicked(&ui.button(caption)) {
                return Some(!running);
            }
            ui.small(t("Поиск на этом ПК до остановки или блокировки окна. Только 1209:0001 (EP0) и 1209:0002 (Bulk). Доступ — отдельно.",
                "Scan this PC until stopped or locked. Only 1209:0001 (EP0) and 1209:0002 (Bulk). Consent is separate."));
        }
        if support != Support::Available {
            continue;
        }
        if kind == Kind::Usb {
            ui.small(t(
                "PTSR EP0: только чтение. PTSR Bulk: сервер сможет читать и записывать данные выбранного устройства. После замены выберите заново.",
                "PTSR EP0 only reads descriptors, status and configuration. PTSR Bulk lets the server read and write the selected device. Select again after replacement.",
            ));
        }
        if kind == Kind::SmartCard {
            ui.small(t(
                "Здесь передаётся только имя считывателя; карта, PIN и операции с картой не поддерживаются.",
                "Only the reader name is redirected here; card, PIN and card operations are not supported.",
            ));
            #[cfg(windows)]
            ui.small(t(
                "Для токена PC/SC откройте «RDP: смарт-карты Windows…».",
                "For a PC/SC token, open RDP: Windows smart cards…",
            ));
        }
        let mut devices = offers.catalog().for_kind(kind).peekable();
        if devices.peek().is_none() {
            ui.small(t("устройства не найдены", "no devices found"));
        }
        for device in devices {
            ui.push_id(("peripheral-instance", &profile.id, device), |ui| {
                let mut row = ui.radio(selected.as_ref() == Some(device), label(lang, device));
                if row.gained_focus() {
                    row.scroll_to_me(Some(egui::Align::Center));
                }
                if super::dialogs::security_clicked(&row) {
                    *selected = Some(device.clone());
                    row.mark_changed();
                }
            });
        }
    }
    None
}

/// Live state, refusal cause and revocation for the granted device in one pane.
pub(super) fn status(
    ui: &mut egui::Ui,
    lang: Language,
    pane: PaneId,
    control: &Control,
    blocked: bool,
) {
    let t = |a, b| lang.text(a, b);
    let (state, cause) = control.snapshot();
    let note = match cause {
        Some(Refusal::Unavailable) => t(
            "устройство исчезло или заменено",
            "device disappeared or was replaced",
        ),
        Some(Refusal::Mismatch) => t(
            "адаптер вернул другое устройство",
            "adapter returned another device",
        ),
        Some(Refusal::Revoked) => t("согласие отозвано", "consent revoked"),
        Some(Refusal::Unsupported) => t("нет штатного транспорта", "no standard transport"),
        Some(Refusal::Denied) => t("отказ адаптера", "adapter denied"),
        Some(Refusal::ServerDenied) => t("отказ сервера", "server denied"),
        Some(Refusal::AdapterError) => t("ошибка адаптера", "adapter error"),
        Some(Refusal::Policy) => t("запрещено политикой", "blocked by policy"),
        None => match state {
            State::Granted => t("ожидание канала", "waiting for channel"),
            State::Announced => t("объявлено серверу", "announced to server"),
            State::Open => t("канал открыт", "channel open"),
            State::Denied => t("отказ", "denied"),
            State::Closed => t("отключено", "disconnected"),
        },
    };
    ui.small(format!(
        "{} · {} · {note}",
        t("Периферия", "Peripheral"),
        label(lang, control.descriptor())
    ));
    if matches!(state, State::Granted | State::Announced | State::Open) {
        // Keep the release bound to its own pane when another pane is focused.
        ui.push_id(("disconnect-peripheral", pane), |ui| {
            if ui
                .add_enabled(
                    !blocked,
                    egui::Button::new(t("Отключить периферию", "Disconnect peripheral")),
                )
                .clicked()
            {
                control.finish();
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::tests::{click_text, fixture, frame, has_text, open_menu};
    use crate::state::Content;
    use ptsr_model::rdp::peripheral::{Availability, Catalog, KindSet, Refusal, State, Support};
    use ptsr_model::{Command, Event, Protocol, Stage};
    use std::sync::mpsc::{Receiver, Sender};

    fn fixture_rdp() -> (
        crate::PtsrApp,
        egui::Context,
        Sender<Event>,
        Receiver<Command>,
    ) {
        let (mut app, events, commands) = fixture();
        let ctx = egui::Context::default();
        ctx.enable_accesskit();
        frame(&mut app, &ctx, 0.0, vec![]);
        let mut profile = app.ws.snapshot.profiles[0].clone();
        profile.id = "rdp".into();
        profile.name = "Remote fixture".into();
        profile.protocol = Protocol::Rdp;
        profile.port = Protocol::Rdp.default_port();
        profile.has_password = false;
        app.ws.snapshot.profiles.push(profile);
        (app, ctx, events, commands)
    }

    fn usb() -> Descriptor {
        Descriptor::usb(1, "USB TEST-01", 0x1d6b, 0x0104, 0x09).expect("usb")
    }

    fn card(id: u32) -> Descriptor {
        Descriptor::smart_card(id, "Shared reader", "PTSR Reader").expect("reader")
    }

    fn token() -> Descriptor {
        Descriptor::token(3, "Test token", "Synthetic").expect("token")
    }

    fn offered(availability: Availability, devices: Vec<Descriptor>) -> Offers {
        Offers::new(availability, Catalog::new(KindSet::all(), devices))
    }

    fn catalog() -> Offers {
        offered(
            Availability::all(Support::Available),
            vec![usb(), card(2), token()],
        )
    }

    fn action(lang: Language) -> &'static str {
        lang.text("RDP: периферия…", "RDP: peripherals…")
    }

    fn allow(lang: Language) -> &'static str {
        lang.text("Разрешить на один вход", "Allow for this login")
    }

    fn query(commands: &Receiver<Command>) {
        assert!(
            matches!(
                commands.try_recv(),
                Ok(Command::QueryPeripheralOffers { .. })
            ),
            "opening the dialog must refresh negotiated offers"
        );
    }

    fn open_dialog(
        app: &mut crate::PtsrApp,
        ctx: &egui::Context,
        commands: &Receiver<Command>,
        lang: Language,
        start: f64,
    ) -> egui::FullOutput {
        let menu = open_menu(app, ctx, start, "PTSR  ▾");
        assert!(has_text(&menu, action(lang)), "missing peripheral action");
        click_text(app, ctx, start + 0.3, action(lang));
        frame(app, ctx, start + 0.4, vec![]);
        let dialog = frame(app, ctx, start + 0.5, vec![]);
        query(commands);
        dialog
    }

    fn connect_device(
        app: &mut crate::PtsrApp,
        ctx: &egui::Context,
        events: &Sender<Event>,
        commands: &Receiver<Command>,
        lang: Language,
        offers: Offers,
        descriptor: &Descriptor,
    ) -> (ptsr_model::PaneId, ptsr_model::rdp::peripheral::Permit) {
        app.ws.snapshot.settings.language = lang;
        events
            .send(Event::PeripheralOffers { request: 1, offers })
            .unwrap();
        frame(app, ctx, 0.1, vec![]);
        app.ws.pick("rdp");
        let dialog = open_dialog(app, ctx, commands, lang, 0.3);
        assert!(has_text(&dialog, &label(lang, descriptor)));
        click_text(app, ctx, 1.0, &label(lang, descriptor));
        click_text(app, ctx, 1.3, allow(lang));
        let Command::ConnectPeripheralOnce {
            pane,
            descriptor: chosen,
            permit,
            ..
        } = commands.try_recv().expect("device command")
        else {
            panic!("expected one peripheral connect")
        };
        assert_eq!(&chosen, descriptor);
        (pane, permit)
    }

    #[test]
    fn normal_launch_explains_every_kind_and_offers_no_device_without_backend() {
        for lang in [Language::Ru, Language::En] {
            let (mut app, ctx, _events, commands) = fixture_rdp();
            app.ws.snapshot.settings.language = lang;
            app.ws.pick("rdp");
            let dialog = open_dialog(&mut app, &ctx, &commands, lang, 0.3);
            for kind in Kind::ALL {
                assert!(has_text(&dialog, kind_label(lang, kind)));
            }
            let no_backend = lang.text("адаптер не подключён", "no adapter connected");
            assert!(has_text(&dialog, no_backend));
            for device in [usb(), card(2), token()] {
                assert!(!has_text(&dialog, &label(lang, &device)));
            }
            // Allow is disabled: no fake device can be chosen.
            click_text(&mut app, &ctx, 1.0, allow(lang));
            assert!(commands.try_recv().is_err());
            assert!(app.ws.tabs.is_empty());
        }
    }

    #[test]
    fn negotiated_availability_distinguishes_transport_and_policy_and_filters_devices() {
        for lang in [Language::Ru, Language::En] {
            let (mut app, ctx, events, commands) = fixture_rdp();
            app.ws.snapshot.settings.language = lang;
            let offers = offered(
                Availability::new(
                    Support::NoTransport,
                    Support::Available,
                    Support::PolicyBlocked,
                ),
                vec![usb(), card(2), token()],
            );
            events
                .send(Event::PeripheralOffers { request: 1, offers })
                .unwrap();
            frame(&mut app, &ctx, 0.1, vec![]);
            app.ws.pick("rdp");
            let dialog = open_dialog(&mut app, &ctx, &commands, lang, 0.3);
            assert!(has_text(&dialog, lang.text("доступно", "available")));
            assert!(has_text(
                &dialog,
                lang.text("нет штатного RDP-транспорта", "no standard RDP transport")
            ));
            assert!(has_text(
                &dialog,
                lang.text("запрещено политикой", "blocked by policy")
            ));
            assert!(has_text(&dialog, &label(lang, &card(2))));
            assert!(has_text(
                &dialog,
                lang.text(
                    "карта, PIN и операции с картой не поддерживаются",
                    "card, PIN and card operations are not supported"
                )
            ));
            #[cfg(windows)]
            assert!(has_text(
                &dialog,
                lang.text("RDP: смарт-карты Windows…", "RDP: Windows smart cards…")
            ));
            assert!(!has_text(&dialog, &label(lang, &usb())));
            assert!(!has_text(&dialog, &label(lang, &token())));
            assert!(has_text(
                &dialog,
                lang.text(
                    "диск P:, обмен текстом, принтер и аудио",
                    "drive P:, text sharing, printing and audio"
                )
            ));
            click_text(&mut app, &ctx, 1.0, &label(lang, &card(2)));
            click_text(&mut app, &ctx, 1.3, allow(lang));
            let Command::ConnectPeripheralOnce { descriptor, .. } =
                commands.try_recv().expect("card command")
            else {
                panic!("expected card connect")
            };
            assert_eq!(descriptor, card(2));
        }
    }

    #[test]
    fn identical_labels_show_distinct_ids_and_limitations_before_consent() {
        for lang in [Language::Ru, Language::En] {
            let (mut app, ctx, events, commands) = fixture_rdp();
            app.ws.snapshot.settings.language = lang;
            let offers = offered(
                Availability::new(Support::NoBackend, Support::Available, Support::NoBackend),
                vec![card(1), card(2)],
            );
            events
                .send(Event::PeripheralOffers { request: 1, offers })
                .unwrap();
            frame(&mut app, &ctx, 0.1, vec![]);
            app.ws.pick("rdp");
            let dialog = open_dialog(&mut app, &ctx, &commands, lang, 0.3);
            let first = label(lang, &card(1));
            let second = label(lang, &card(2));
            assert_ne!(first, second);
            assert!(first.starts_with("#1 ") && second.starts_with("#2 "));
            assert!(has_text(&dialog, &first));
            assert!(has_text(&dialog, &second));
            assert!(has_text(
                &dialog,
                if lang == Language::Ru {
                    "диск P:, обмен текстом, принтер и аудио"
                } else {
                    "drive P:, text sharing, printing and audio"
                }
            ));
            // Allow is disabled until one exact instance is selected.
            click_text(&mut app, &ctx, 1.0, allow(lang));
            assert!(commands.try_recv().is_err());
            click_text(&mut app, &ctx, 1.3, &second);
            assert!(commands.try_recv().is_err());
            click_text(&mut app, &ctx, 1.6, allow(lang));
            let Command::ConnectPeripheralOnce {
                pane,
                descriptor,
                permit,
                cols,
                rows,
                ..
            } = commands.try_recv().expect("device command")
            else {
                panic!("expected one peripheral connect")
            };
            assert_eq!(descriptor, card(2));
            assert_eq!((cols, rows), app.ws.geometry);
            assert!(permit.pending());
            let connecting = frame(&mut app, &ctx, 1.8, vec![]);
            assert!(has_text(
                &connecting,
                lang.text("ожидание канала", "waiting for channel")
            ));
            assert!(has_text(&connecting, &second));
            // Only the real user action is exercised here; Open is proven via
            // the worker/RDPDR path in ptsr-app tests, not by manual advance.
            click_text(
                &mut app,
                &ctx,
                2.1,
                lang.text("Отключить периферию", "Disconnect peripheral"),
            );
            assert_eq!(permit.state(), State::Closed);
            assert!(!permit.advance(State::Granted));
            events
                .send(Event::PeripheralOffers {
                    request: 2,
                    offers: Offers::default(),
                })
                .unwrap();
            let closed = frame(&mut app, &ctx, 2.3, vec![]);
            assert_eq!(permit.refusal(), None);
            assert!(has_text(&closed, lang.text("отключено", "disconnected")));
            assert_eq!(
                app.ws.tab(pane).map(|tab| tab.stage),
                Some(Stage::Connecting)
            );
        }
    }

    #[test]
    fn stale_catalog_replacement_and_changed_target_refuse_without_a_command() {
        for clear in [true, false] {
            let (mut app, ctx, events, commands) = fixture_rdp();
            app.ws.snapshot.settings.language = Language::En;
            let chosen = card(2);
            let offers = catalog();
            events
                .send(Event::PeripheralOffers {
                    request: 1,
                    offers: offers.clone(),
                })
                .unwrap();
            frame(&mut app, &ctx, 0.1, vec![]);
            app.ws.pick("rdp");
            let dialog = open_dialog(&mut app, &ctx, &commands, Language::En, 0.3);
            for unsupported in [usb(), token()] {
                assert!(!has_text(&dialog, &label(Language::En, &unsupported)));
                assert!(!app.ws.peripheral_offers.offers(&unsupported));
            }
            click_text(&mut app, &ctx, 1.0, &label(Language::En, &chosen));
            if clear {
                let replaced = offered(
                    Availability::all(Support::Available),
                    vec![
                        usb(),
                        card(4),
                        Descriptor::smart_card(2, "Shared reader", "Replaced").unwrap(),
                    ],
                );
                events
                    .send(Event::PeripheralOffers {
                        request: 2,
                        offers: replaced,
                    })
                    .unwrap();
            } else {
                app.ws.snapshot.profiles[1].port += 1;
            }
            frame(&mut app, &ctx, 1.2, vec![]);
            click_text(&mut app, &ctx, 1.5, allow(Language::En));
            assert!(commands.try_recv().is_err());
            assert!(app.ws.tabs.is_empty());
            assert!(clear || !app.ws.notice.is_empty());
            if clear {
                assert!(app.ws.peripheral_offers.offers(&card(4)));
                assert!(!app.ws.peripheral_offers.offers(&chosen));
            }
        }
    }

    fn trust_cancel(lang: Language, escape: bool) {
        let (mut app, ctx, events, commands) = fixture_rdp();
        app.ws.snapshot.settings.language = lang;
        let offers = catalog();
        let (pane, permit) =
            connect_device(&mut app, &ctx, &events, &commands, lang, offers, &card(2));
        events
            .send(Event::State {
                pane,
                stage: Stage::Authenticating,
                message: String::new(),
            })
            .unwrap();
        events
            .send(Event::Trust {
                name_mismatch: false,
                pane,
                host: "fixture.invalid".into(),
                port: 3389,
                fingerprint: "virtual leaf".into(),
            })
            .unwrap();
        frame(&mut app, &ctx, 2.0, vec![]);
        let modal = frame(&mut app, &ctx, 2.1, vec![]);
        assert!(has_text(&modal, "virtual leaf"));
        if escape {
            frame(
                &mut app,
                &ctx,
                2.4,
                vec![egui::Event::Key {
                    key: egui::Key::Escape,
                    physical_key: None,
                    pressed: true,
                    repeat: false,
                    modifiers: egui::Modifiers::NONE,
                }],
            );
        } else {
            click_text(&mut app, &ctx, 2.4, lang.text("Отмена", "Cancel"));
        }
        assert!(matches!(
            commands.try_recv().expect("trust answer"),
            Command::AnswerTrust { accept: false, .. }
        ));
        assert_eq!(permit.state(), State::Closed);
        assert!(!permit.pending());
        assert!(!permit.advance(State::Granted));
    }

    #[test]
    fn trust_cancel_revokes_the_device_permission() {
        trust_cancel(Language::Ru, false);
        trust_cancel(Language::En, false);
    }

    #[test]
    fn trust_escape_revokes_the_device_permission() {
        trust_cancel(Language::Ru, true);
        trust_cancel(Language::En, true);
    }

    #[test]
    fn refusal_causes_are_rendered_with_the_exact_device_id() {
        for lang in [Language::Ru, Language::En] {
            let (mut app, ctx, events, commands) = fixture_rdp();
            let offers = catalog();
            let (pane, permit) =
                connect_device(&mut app, &ctx, &events, &commands, lang, offers, &card(2));
            assert!(permit.deny_with(Refusal::ServerDenied));
            events
                .send(Event::State {
                    pane,
                    stage: Stage::Failed,
                    message: String::new(),
                })
                .unwrap();
            events
                .send(Event::PeripheralOffers {
                    request: 2,
                    offers: Offers::default(),
                })
                .unwrap();
            let denied = frame(&mut app, &ctx, 2.0, vec![]);
            assert_eq!(permit.state(), State::Denied);
            assert_eq!(permit.refusal(), Some(Refusal::ServerDenied));
            assert!(!has_text(
                &denied,
                lang.text("Отключить периферию", "Disconnect peripheral")
            ));
            assert!(has_text(
                &denied,
                lang.text("отказ сервера", "server denied")
            ));
            assert!(has_text(&denied, &label(lang, &card(2))));
            assert!(!permit.advance(State::Granted));
        }
    }

    #[test]
    fn idle_lock_revokes_active_usb_and_pending_card_across_tabs() {
        use crate::app::Dialog;
        use crate::state::RdpOnce;
        let (mut app, ctx, events, commands) = fixture_rdp();
        let device = Descriptor::ep0_fixture(45).unwrap();
        let devices = offered(Availability::all(Support::Available), vec![device.clone()])
            .for_ep0_transport();
        let (_, permit) = connect_device(
            &mut app,
            &ctx,
            &events,
            &commands,
            Language::En,
            devices,
            &device,
        );
        assert!(permit.advance(State::Granted) && permit.advance(State::Announced));
        app.ws.pick("rdp");
        let target = app.ws.profile().unwrap().clone();
        app.ws.confirm_rdp_once(
            target.clone(),
            RdpOnce::WindowsCard {
                login: false,
                slot: ptsr_model::rdp::card::Slot::new("Synthetic reader", 1),
            },
        );
        let Command::ConnectWindowsCard { grant, .. } = commands.try_recv().unwrap() else {
            panic!()
        };
        assert!(grant.live());
        app.dialog = Some(Dialog::PrintOnce(target));
        app.idle_lock = Some(crate::app::idle_lock::Timer::one_minute_for_test());
        frame(&mut app, &ctx, 61., vec![]);
        assert!(!grant.live());
        assert!(!grant.announce());
        assert_eq!(permit.state(), State::Closed);
        assert!(app.dialog.is_none());
    }

    #[test]
    fn d6_usb_scan_button_is_not_a_device_grant() {
        let (mut app, ctx, events, commands) = fixture_rdp();
        app.ws.snapshot.settings.language = Language::En;
        let available = || offered(Availability::all(Support::NoTransport), vec![]);
        events
            .send(Event::PeripheralOffers {
                request: 0,
                offers: available().with_usb_discovery(false),
            })
            .unwrap();
        frame(&mut app, &ctx, 0.1, vec![]);
        app.ws.pick("rdp");
        let out = open_dialog(&mut app, &ctx, &commands, Language::En, 0.3);
        assert!(has_text(&out, "Find USB (PTSR EP0)"));
        assert!(commands.try_recv().is_err());
        click_text(&mut app, &ctx, 1., "Find USB (PTSR EP0)");
        assert!(matches!(
            commands.try_recv(),
            Ok(Command::SetUsbDiscovery { enabled: true })
        ));
        events
            .send(Event::PeripheralOffers {
                request: 0,
                offers: available().with_usb_discovery(true),
            })
            .unwrap();
        frame(&mut app, &ctx, 1.3, vec![]);
        click_text(&mut app, &ctx, 1.5, "Stop USB discovery");
        assert!(matches!(
            commands.try_recv(),
            Ok(Command::SetUsbDiscovery { enabled: false })
        ));
        assert!(commands.try_recv().is_err());
    }

    #[test]
    fn d6_auto_retry_ends_only_the_previous_pane_grant() {
        let (mut app, ctx, events, commands) = fixture_rdp();
        let offered = offered(
            Availability::all(Support::Available),
            vec![card(1), card(2)],
        );
        let (first, original) = connect_device(
            &mut app,
            &ctx,
            &events,
            &commands,
            Language::En,
            offered,
            &card(1),
        );
        app.ws.pick("rdp");
        app.ws
            .confirm_peripheral_once(app.ws.profile().unwrap().clone(), card(2));
        let Command::ConnectPeripheralOnce {
            pane: second,
            permit: neighbor,
            ..
        } = commands.try_recv().unwrap()
        else {
            panic!("expected a second device")
        };
        assert_ne!(first, second);
        for (pane, permit) in [(first, &original), (second, &neighbor)] {
            // A fast worker may finish the handshake before the UI drains its first state.
            assert!(permit.advance(State::Granted) && permit.advance(State::Announced));
            for stage in [Stage::Connecting, Stage::Authenticating, Stage::Connected] {
                app.ws.event(Event::State {
                    pane,
                    stage,
                    message: String::new(),
                });
                assert_eq!(permit.state(), State::Open);
            }
        }
        app.ws.set_active(Some(second));
        for stage in [Stage::Connecting, Stage::Connecting, Stage::Connected] {
            app.ws.event(Event::State {
                pane: first,
                stage,
                message: String::new(),
            });
            assert_eq!(
                original.state(),
                State::Closed,
                "retired connection still has a permit"
            );
            assert_eq!(neighbor.state(), State::Open);
        }
        assert!(!original.advance(State::Granted));
        app.ws.set_active(Some(first));
        let view = frame(&mut app, &ctx, 2.0, vec![]);
        assert!(has_text(&view, "disconnected") && !has_text(&view, "channel open"));
        assert!(!has_text(&view, "Disconnect peripheral"));
        assert!(
            commands
                .try_iter()
                .all(|c| !matches!(c, Command::ConnectPeripheralOnce { .. }))
        );
        app.ws.event(Event::State {
            pane: first,
            stage: Stage::Failed,
            message: String::new(),
        });
        assert_eq!(neighbor.state(), State::Open);
    }

    #[test]
    fn d6_usb_requires_new_selection_after_same_name_hotplug() {
        let (mut app, ctx, events, commands) = fixture_rdp();
        let lang = Language::En;
        app.ws.snapshot.settings.language = lang;
        let old = Descriptor::ep0_fixture(0x80000001).unwrap();
        let new = Descriptor::ep0_fixture(0x80000002).unwrap();
        let publish = |d: &Descriptor| {
            events
                .send(Event::PeripheralOffers {
                    request: 0,
                    offers: offered(
                        Availability::new(
                            Support::Available,
                            Support::NoBackend,
                            Support::NoTransport,
                        ),
                        vec![d.clone()],
                    )
                    .for_ep0_transport(),
                })
                .unwrap();
        };
        publish(&old);
        frame(&mut app, &ctx, 0.1, vec![]);
        app.ws.pick("rdp");
        let dialog = open_dialog(&mut app, &ctx, &commands, lang, 0.3);
        assert!(has_text(&dialog, "PTSR EP0 only"));
        click_text(&mut app, &ctx, 1.0, allow(lang));
        click_text(&mut app, &ctx, 1.3, &label(lang, &old));
        assert!(commands.try_recv().is_err());
        publish(&new);
        frame(&mut app, &ctx, 1.5, vec![]);
        click_text(&mut app, &ctx, 1.8, allow(lang));
        assert!(commands.try_recv().is_err());
        click_text(&mut app, &ctx, 2.1, &label(lang, &new));
        click_text(&mut app, &ctx, 2.4, allow(lang));
        let Command::ConnectPeripheralOnce {
            descriptor, permit, ..
        } = commands.try_recv().unwrap()
        else {
            panic!("expected one USB grant")
        };
        assert_eq!(descriptor, new);
        assert_eq!(permit.descriptor(), &new);
        assert!(permit.pending() && commands.try_recv().is_err());
        frame(&mut app, &ctx, 2.6, vec![]);
        click_text(&mut app, &ctx, 2.9, "Disconnect peripheral");
        assert_eq!(permit.state(), State::Closed);
    }

    #[test]
    fn d6_catalog_change_during_press_does_not_select_another_reader() {
        for replace in [true, false] {
            let lang = Language::En;
            let (mut app, ctx, events, commands) = fixture_rdp();
            app.ws.snapshot.settings.language = lang;
            let send = |request, devices| {
                events
                    .send(Event::PeripheralOffers {
                        request,
                        offers: offered(Availability::all(Support::Available), devices),
                    })
                    .unwrap()
            };
            send(1, vec![card(1), card(2)]);
            frame(&mut app, &ctx, 0.1, vec![]);
            app.ws.pick("rdp");
            open_dialog(&mut app, &ctx, &commands, lang, 0.3);
            let before = frame(&mut app, &ctx, 0.9, vec![]);
            let pos = crate::app::tests::label(&before, &label(lang, &card(1)));
            let press = |pressed| egui::Event::PointerButton {
                pos,
                button: egui::PointerButton::Primary,
                pressed,
                modifiers: egui::Modifiers::NONE,
            };
            frame(
                &mut app,
                &ctx,
                1.0,
                vec![egui::Event::PointerMoved(pos), press(true)],
            );
            let new = if replace {
                Descriptor::smart_card(1, "Shared reader", "Next Reader").unwrap()
            } else {
                card(2)
            };
            send(
                2,
                vec![new.clone(), if replace { card(2) } else { card(1) }],
            );
            frame(&mut app, &ctx, 1.1, vec![press(false)]);
            click_text(&mut app, &ctx, 1.4, allow(lang));
            assert!(
                commands.try_recv().is_err(),
                "a stale press was transferred to a reader"
            );
            assert!(matches!(
                app.dialog.as_ref(),
                Some(crate::forms::Dialog::Peripheral { selected: None, .. })
            ));
            click_text(&mut app, &ctx, 1.7, &label(lang, &new));
            click_text(&mut app, &ctx, 2.0, allow(lang));
            assert!(
                matches!(commands.try_recv(),Ok(Command::ConnectPeripheralOnce{descriptor,..}) if descriptor==new)
            );
        }
    }

    #[test]
    fn d6_many_readers_keep_consent_and_cancel_visible_in_compact_window() {
        use crate::app::tests::{click_at_size, frame_at};
        for lang in [Language::En, Language::Ru] {
            let (mut app, ctx, events, commands) = fixture_rdp();
            app.ws.snapshot.settings.language = lang;
            events
                .send(Event::PeripheralOffers {
                    request: 1,
                    offers: offered(
                        Availability::all(Support::Available),
                        (1..=48).map(card).collect(),
                    ),
                })
                .unwrap();
            frame(&mut app, &ctx, 0.1, vec![]);
            app.ws.pick("rdp");
            open_dialog(&mut app, &ctx, &commands, lang, 0.3);
            let size = egui::vec2(433., 280.);
            for i in 0..5 {
                frame_at(&mut app, &ctx, 1.0 + i as f64 / 10., vec![], size);
            }
            let view = frame_at(&mut app, &ctx, 1.6, vec![], size);
            let bounds = egui::Rect::from_min_size(egui::Pos2::ZERO, size);
            let visible = |name: &str| {
                view.shapes
                    .iter()
                    .find_map(|s| {
                        if let egui::Shape::Text(t) = &s.shape
                            && t.galley.job.text == name
                        {
                            let rect = t.galley.rect.translate(t.pos.to_vec2());
                            assert!(
                                bounds.contains_rect(rect) && s.clip_rect.contains_rect(rect),
                                "footer clipped: {name} {rect:?}"
                            );
                            Some(rect.center())
                        } else {
                            None
                        }
                    })
                    .unwrap_or_else(|| panic!("missing footer: {name}"))
            };
            let confirm = visible(allow(lang));
            let cancel = visible(lang.text("Отмена", "Cancel"));
            click_at_size(&mut app, &ctx, 1.9, confirm, size);
            assert!(app.dialog.is_some());
            click_at_size(&mut app, &ctx, 2.1, cancel, size);
            assert!(app.dialog.is_none() && commands.try_recv().is_err());
        }
    }

    #[test]
    fn d6_compact_scroll_grants_only_the_last_visible_reader() {
        use crate::app::tests::{click_at_size, frame_at};
        for lang in [Language::En, Language::Ru] {
            let (mut app, ctx, events, commands) = fixture_rdp();
            app.ws.snapshot.settings.language = lang;
            events
                .send(Event::PeripheralOffers {
                    request: 1,
                    offers: offered(
                        Availability::all(Support::Available),
                        (1..=48).map(card).collect(),
                    ),
                })
                .unwrap();
            frame(&mut app, &ctx, 0.1, vec![]);
            app.ws.pick("rdp");
            open_dialog(&mut app, &ctx, &commands, lang, 0.3);
            let size = egui::vec2(433., 280.);
            let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, size);
            let visible = |view: &egui::FullOutput, name: &str| {
                view.shapes.iter().find_map(|s| {
                    if let egui::Shape::Text(t) = &s.shape
                        && t.galley.job.text == name
                    {
                        let rect = t.galley.rect.translate(t.pos.to_vec2());
                        return (screen.contains_rect(rect) && s.clip_rect.contains_rect(rect))
                            .then_some(rect.center());
                    }
                    None
                })
            };
            let last = label(lang, &card(48));
            let mut view = frame_at(&mut app, &ctx, 1.0, vec![], size);
            for i in 1..=24 {
                let wheel = if i % 4 == 0 && i < 20 {
                    vec![
                        egui::Event::PointerMoved(egui::pos2(210., 110.)),
                        egui::Event::MouseWheel {
                            unit: egui::MouseWheelUnit::Point,
                            delta: egui::vec2(0., -650.),
                            phase: egui::TouchPhase::Move,
                            modifiers: egui::Modifiers::NONE,
                        },
                    ]
                } else {
                    vec![]
                };
                view = frame_at(&mut app, &ctx, 1. + i as f64 / 10., wheel, size);
                if i == 3 {
                    assert!(visible(&view, &last).is_none());
                }
            }
            let pos = visible(&view, &last).expect("last row visible after scrolling");
            click_at_size(&mut app, &ctx, 3.8, pos, size);
            let picked = frame_at(&mut app, &ctx, 4., vec![], size);
            assert!(has_text(
                &picked,
                lang.text("Выбрано: #48", "Selected: #48")
            ));
            assert!(commands.try_recv().is_err());
            click_at_size(
                &mut app,
                &ctx,
                4.2,
                visible(&picked, allow(lang)).unwrap(),
                size,
            );
            let Command::ConnectPeripheralOnce {
                descriptor, permit, ..
            } = commands.try_recv().unwrap()
            else {
                panic!("missing grant")
            };
            assert_eq!(descriptor, card(48));
            assert_eq!(permit.descriptor(), &descriptor);
            assert!(permit.pending() && commands.try_recv().is_err());
        }
    }

    #[test]
    fn d6_lost_transport_is_not_reader_removal() {
        for lang in [Language::Ru, Language::En] {
            let (mut app, ctx, events, commands) = fixture_rdp();
            let (_, permit) = connect_device(
                &mut app,
                &ctx,
                &events,
                &commands,
                lang,
                catalog(),
                &card(2),
            );
            assert!(permit.advance(State::Granted));
            assert!(permit.advance(State::Announced));
            events
                .send(Event::PeripheralOffers {
                    request: 2,
                    offers: offered(Availability::all(Support::NoTransport), vec![card(2)]),
                })
                .unwrap();
            let lost = frame(&mut app, &ctx, 2.0, vec![]);
            assert_eq!(permit.state(), State::Closed);
            assert_eq!(permit.refusal(), Some(Refusal::Unsupported));
            assert!(has_text(&lost, &label(lang, &card(2))));
            assert!(has_text(
                &lost,
                lang.text("нет штатного транспорта", "no standard transport")
            ));
            assert!(!has_text(&lost, lang.text("канал открыт", "channel open")));
            assert!(commands.try_recv().is_err());
        }
    }

    #[test]
    fn d6_lost_controller_revokes_even_while_receiver_is_alive() {
        for lost_events in [true, false] {
            for initial in [State::Open, State::Granted, State::Denied] {
                let (mut app, ctx, events, commands) = fixture_rdp();
                let offers = offered(Availability::all(Support::Available), vec![card(1)]);
                let (pane, permit) = connect_device(
                    &mut app,
                    &ctx,
                    &events,
                    &commands,
                    Language::En,
                    offers,
                    &card(1),
                );
                if initial == State::Open {
                    assert!(permit.advance(State::Granted));
                    assert!(permit.advance(State::Announced));
                } else if initial == State::Denied {
                    assert!(permit.deny_with(Refusal::Unsupported));
                }
                assert_eq!(permit.state(), initial);
                if lost_events {
                    drop(events);
                    app.ws.poll();
                } else {
                    drop(commands);
                    app.ws.refresh_peripheral_offers();
                }
                assert_eq!(app.ws.tab(pane).unwrap().stage, Stage::Failed);
                if initial == State::Denied {
                    assert_eq!(permit.state(), State::Denied);
                    assert_eq!(permit.refusal(), Some(Refusal::Unsupported));
                } else {
                    assert_eq!(permit.state(), State::Closed);
                }
                assert!(!permit.advance(State::Granted));
                assert!(!permit.advance(State::Announced));
            }
        }
    }

    #[test]
    fn d6_reader_name_checked_as_utf16_before_offering() {
        let supplementary = "😀".repeat(63);
        let reader = Descriptor::smart_card(1, "reader", &supplementary).unwrap();
        let offers = offered(Availability::all(Support::Available), vec![reader.clone()]);
        assert!(offers.offers(&reader));
        for suffix in ["x", "😀"] {
            let too_long = format!("{supplementary}{suffix}");
            assert_eq!(too_long.chars().count(), 64);
            assert!(Descriptor::smart_card(2, "reader", &too_long).is_none());
        }
    }

    #[test]
    fn d6_open_reader_disappears_on_next_frame_without_menu_refresh() {
        use std::sync::Arc;
        use std::sync::atomic::{AtomicBool, Ordering};
        for lang in [Language::Ru, Language::En] {
            let (mut app, ctx, events, commands) = fixture_rdp();
            let offers = offered(
                Availability::all(Support::Available),
                vec![card(1), card(2)],
            );
            let (_, permit) =
                connect_device(&mut app, &ctx, &events, &commands, lang, offers, &card(1));
            let attached = Arc::new(AtomicBool::new(true));
            let current = attached.clone();
            assert!(permit.track_presence(move |chosen| {
                *chosen == card(2) || current.load(Ordering::Acquire)
            }));
            assert!(permit.advance(State::Granted));
            assert!(permit.advance(State::Announced));
            let open = frame(&mut app, &ctx, 2.0, vec![]);
            assert!(has_text(&open, lang.text("канал открыт", "channel open")));
            attached.store(false, Ordering::Release);
            let gone = frame(&mut app, &ctx, 2.1, vec![]);
            assert!(has_text(&gone, &label(lang, &card(1))));
            assert!(has_text(
                &gone,
                lang.text(
                    "устройство исчезло или заменено",
                    "device disappeared or was replaced"
                )
            ));
            assert!(!has_text(&gone, lang.text("канал открыт", "channel open")));
            assert!(commands.try_recv().is_err());
            attached.store(true, Ordering::Release);
            assert_eq!(permit.state(), State::Closed);
            assert_eq!(permit.refusal(), Some(Refusal::Unavailable));
        }
    }

    #[test]
    fn cancel_and_reconnect_revoke_and_retry_is_restricted_without_a_device() {
        let (mut app, ctx, events, commands) = fixture_rdp();
        let offers = catalog();
        let (pane, permit) = connect_device(
            &mut app,
            &ctx,
            &events,
            &commands,
            Language::En,
            offers,
            &card(2),
        );
        app.ws.cancel_rdp_login(pane);
        assert_eq!(permit.state(), State::Closed);
        assert!(!permit.advance(State::Granted));
        assert!(matches!(
            commands.try_recv().expect("close"),
            Command::Close(id) if id == pane
        ));
        events
            .send(Event::State {
                pane,
                stage: Stage::Closed,
                message: String::new(),
            })
            .unwrap();
        frame(&mut app, &ctx, 2.0, vec![]);
        app.ws.reconnect_rdp(pane);
        let Command::ConnectRdpRestricted { pane: fresh, .. } =
            commands.try_recv().expect("restricted retry")
        else {
            panic!("expected restricted retry")
        };
        assert_ne!(fresh, pane);
        let tab = app.ws.tab(fresh).expect("replacement tab");
        let Content::Desktop(view) = &tab.content else {
            panic!("missing desktop")
        };
        assert!(view.device.is_none() && view.no_drive_or_text);
        assert_eq!(permit.state(), State::Closed);
        assert!(!permit.advance(State::Announced));
        // A fresh selection is a new permit, never the closed one.
        assert!(!permit.close());
    }

    #[test]
    fn two_panes_same_labels_replace_while_waiting_trust_refusal_and_new_selection() {
        let (mut app, ctx, events, commands) = fixture_rdp();
        app.ws.snapshot.settings.language = Language::En;
        let offers = offered(
            Availability::new(Support::NoBackend, Support::Available, Support::NoBackend),
            vec![card(1), card(2)],
        );
        events
            .send(Event::PeripheralOffers {
                request: 1,
                offers: offers.clone(),
            })
            .unwrap();
        frame(&mut app, &ctx, 0.1, vec![]);
        app.ws.pick("rdp");
        let dialog = open_dialog(&mut app, &ctx, &commands, Language::En, 0.3);
        assert!(has_text(&dialog, &label(Language::En, &card(1))));
        assert!(has_text(&dialog, &label(Language::En, &card(2))));
        click_text(&mut app, &ctx, 1.0, &label(Language::En, &card(1)));
        click_text(&mut app, &ctx, 1.3, allow(Language::En));
        let Command::ConnectPeripheralOnce {
            pane: first_pane,
            descriptor: first,
            permit: first_permit,
            ..
        } = commands.try_recv().expect("first pane")
        else {
            panic!("expected first pane command")
        };
        assert_eq!(first, card(1));

        // Open the same menu for a second pane and choose the identical-label
        // descriptor with the other exact id.
        app.ws.pick("rdp");
        let _ = open_dialog(&mut app, &ctx, &commands, Language::En, 1.7);
        click_text(&mut app, &ctx, 2.5, &label(Language::En, &card(2)));
        click_text(&mut app, &ctx, 2.8, allow(Language::En));
        let Command::ConnectPeripheralOnce {
            pane: second_pane,
            descriptor: second,
            permit: second_permit,
            ..
        } = commands.try_recv().expect("second pane")
        else {
            panic!("expected second pane command")
        };
        assert_eq!(second, card(2));
        assert_ne!(first_pane, second_pane);
        assert_ne!(first.id(), second.id());
        // Both human labels are distinct only by id; each pane's status shows it.
        app.ws.set_active(Some(first_pane));
        let first_view = frame(&mut app, &ctx, 3.1, vec![]);
        assert!(has_text(&first_view, &label(Language::En, &card(1))));
        app.ws.set_active(Some(second_pane));
        let second_view = frame(&mut app, &ctx, 3.3, vec![]);
        assert!(has_text(&second_view, &label(Language::En, &card(2))));

        // Replacing id 1 while it waits withdraws only pane 1; pane 2 with the
        // identical label but id 2 keeps its permission.
        let replaced = offered(
            Availability::new(Support::NoBackend, Support::Available, Support::NoBackend),
            vec![
                Descriptor::smart_card(1, "Shared reader", "Other Reader").unwrap(),
                card(2),
            ],
        );
        events
            .send(Event::PeripheralOffers {
                request: 2,
                offers: replaced.clone(),
            })
            .unwrap();
        frame(&mut app, &ctx, 3.5, vec![]);
        assert_eq!(first_permit.state(), State::Closed);
        assert_eq!(first_permit.refusal(), Some(Refusal::Unavailable));
        assert_eq!(second_permit.state(), State::Granted);
        assert!(second_permit.pending());
        app.ws.set_active(Some(first_pane));
        let gone = frame(&mut app, &ctx, 3.7, vec![]);
        assert!(has_text(&gone, "device disappeared or was replaced"));

        // Trust refusal affects only pane 2's attempt in the same model.
        events
            .send(Event::State {
                pane: second_pane,
                stage: Stage::Authenticating,
                message: String::new(),
            })
            .unwrap();
        events
            .send(Event::Trust {
                name_mismatch: false,
                pane: second_pane,
                host: "fixture.invalid".into(),
                port: 3389,
                fingerprint: "shared leaf".into(),
            })
            .unwrap();
        frame(&mut app, &ctx, 3.9, vec![]);
        let modal = frame(&mut app, &ctx, 4.0, vec![]);
        assert!(has_text(&modal, "shared leaf"));
        click_text(&mut app, &ctx, 4.4, "Cancel");
        assert!(matches!(
            commands.try_recv().expect("trust refusal"),
            Command::AnswerTrust {
                pane,
                accept: false,
                ..
            } if pane == second_pane
        ));
        assert_eq!(second_permit.state(), State::Closed);
        assert_eq!(first_permit.state(), State::Closed);

        // A new selection after the disconnect is a fresh permit for the
        // replacement descriptor and still has the exact replacement id.
        app.ws.set_active(Some(first_pane));
        app.ws.pick("rdp");
        let dialog = open_dialog(&mut app, &ctx, &commands, Language::En, 4.8);
        assert!(!app.ws.peripheral_offers.offers(&card(1)));
        let replacement = Descriptor::smart_card(1, "Shared reader", "Other Reader").unwrap();
        assert!(has_text(&dialog, &label(Language::En, &replacement)));
        click_text(&mut app, &ctx, 5.5, &label(Language::En, &replacement));
        click_text(&mut app, &ctx, 5.8, allow(Language::En));
        let Command::ConnectPeripheralOnce {
            descriptor: fresh,
            permit: fresh_permit,
            ..
        } = commands.try_recv().expect("fresh selection")
        else {
            panic!("expected fresh command")
        };
        assert_eq!(fresh, replacement);
        assert!(fresh_permit.pending());
        assert!(!first_permit.advance(State::Granted));
        assert!(!second_permit.advance(State::Granted));
    }
}
