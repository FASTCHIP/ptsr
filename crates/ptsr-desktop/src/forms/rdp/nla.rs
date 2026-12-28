use super::*;
use ptsr_model::rdp::Nla;

fn click_label(ctx: &egui::Context, label: &str, mut draw: impl FnMut(&mut egui::Ui)) {
    let mut render = |events| {
        ctx.run_ui(
            egui::RawInput {
                events,
                ..Default::default()
            },
            &mut draw,
        )
    };
    let output = render(vec![]);
    let pos = output
        .shapes
        .iter()
        .find_map(|s| match &s.shape {
            egui::Shape::Text(t) if t.galley.job.text == label => {
                Some(t.pos + t.galley.size() * 0.5)
            }
            _ => None,
        })
        .unwrap_or_else(|| panic!("missing label: {label}"));
    render(vec![egui::Event::PointerMoved(pos)]);
    let events = [true, false].map(|pressed| egui::Event::PointerButton {
        pos,
        button: egui::PointerButton::Primary,
        pressed,
        modifiers: Default::default(),
    });
    render(events.into());
}

fn texts(output: &egui::FullOutput) -> impl Iterator<Item = &str> {
    output.shapes.iter().filter_map(|s| match &s.shape {
        egui::Shape::Text(t) => Some(t.galley.job.text.as_str()),
        _ => None,
    })
}

fn sspi_label(lang: Language) -> &'static str {
    if cfg!(target_os = "linux") {
        return lang.text("Только Kerberos · MIT GSSAPI", "Kerberos only · MIT GSSAPI");
    }
    lang.text(
        "Только Kerberos · Windows SSPI",
        "Kerberos only · Windows SSPI",
    )
}

#[cfg(windows)]
#[test]
fn new_profile_offers_only_windows_sspi_for_kerberos() {
    assert_eq!(sspi_label(Language::En), "Kerberos only · Windows SSPI");
    check_platform_provider();
}

#[cfg(not(windows))]
#[test]
fn new_profile_offers_only_platform_provider_for_kerberos() {
    if cfg!(target_os = "linux") {
        assert_eq!(sspi_label(Language::En), "Kerberos only · MIT GSSAPI");
    }
    check_platform_provider();
}

fn check_platform_provider() {
    let mut choices = Vec::new();
    let mut expected = Vec::new();
    for lang in [Language::Ru, Language::En] {
        let ctx = egui::Context::default();
        let mut form = ProfileForm::new(None, String::new());
        form.draft.protocol = Protocol::Rdp;
        form.rdp_page = RdpPage::Security;
        let draw = |ui: &mut egui::Ui, form: &mut ProfileForm| {
            form.rdp_options_ui(ui, lang, &Default::default(), &Default::default());
        };
        let output = ctx.run_ui(Default::default(), |ui| draw(ui, &mut form));
        assert_eq!(form.draft.rdp_options.nla, Nla::ConfirmNtlm);
        for label in texts(&output).filter(|label| label.contains("Kerberos")) {
            click_label(&ctx, label, |ui| draw(ui, &mut form));
            choices.push((lang, label.to_owned(), form.draft.rdp_options.nla));
        }
        if cfg!(any(windows, target_os = "linux")) {
            expected.push((lang, sspi_label(lang).to_owned(), Nla::SystemKerberosOnly));
        }
    }
    assert_eq!(choices, expected);
}

#[test]
fn nla_choice_is_explicit_reversible_and_localized() {
    for lang in [Language::Ru, Language::En] {
        let ctx = egui::Context::default();
        let mut mode = ptsr_model::rdp::Options::default().nla;
        let click = |mode: &mut Nla, label: &str| {
            click_label(&ctx, label, |ui| nla_ui(ui, lang, mode));
        };
        assert_eq!(mode, Nla::ConfirmNtlm);
        // Local KDC values can only come from an existing profile.
        for kdc_port in [0, 1088] {
            mode = Nla::KerberosOnly { kdc_port };
            click(&mut mode, &kdc_port.to_string());
            assert_eq!(mode, Nla::KerberosOnly { kdc_port });
        }
        if cfg!(any(windows, target_os = "linux")) {
            click(&mut mode, sspi_label(lang));
            assert_eq!(mode, Nla::SystemKerberosOnly);
        }
        click(&mut mode, "NLA / NTLM");
        assert_eq!(mode, Nla::Ntlm);
        click(
            &mut mode,
            lang.text(
                "Спрашивать разрешение на NTLM при каждом входе",
                "Ask before using NTLM on every login",
            ),
        );
        assert_eq!(mode, Nla::ConfirmNtlm);
    }
}

#[test]
fn kerberos_ui_explains_local_kdc_and_cancellation() {
    for lang in [Language::Ru, Language::En] {
        let ctx = egui::Context::default();
        let mut mode = Nla::KerberosOnly { kdc_port: 1088 };
        let output = ctx.run_ui(egui::RawInput::default(), |ui| {
            nla_ui(ui, lang, &mut mode);
        });
        let texts: Vec<_> = texts(&output).collect();
        let blocked = lang.text("Вход недоступен", "Sign-in unavailable");
        assert!(
            texts
                .iter()
                .any(|t| t.contains(blocked) && t.contains("KDC"))
        );
        assert!(texts.iter().any(|t| t.contains("KDC TCP 127.0.0.1:")));
        let expected = lang.text(
            "Порт KDC сохранён для совместимости. Запросы к локальному KDC не отправляются. Для отказа от изменений нажмите «Отмена».",
            "The KDC port is retained for compatibility. No request goes to the local KDC. Cancel to discard changes.",
        );
        assert!(texts.contains(&expected));
        let unavailable = lang.text("Kerberos недоступен", "Kerberos provider is unavailable");
        assert!(
            texts
                .iter()
                .any(|t| t.contains(unavailable) && t.contains("NTLM"))
        );
        assert_eq!(mode, Nla::KerberosOnly { kdc_port: 1088 });
    }
}

#[test]
fn a2_gateway_kerberos_opt_in_is_independent_and_localized() {
    use ptsr_model::rdp::gateway::Gateway;
    for lang in [Language::Ru, Language::En] {
        let ctx = egui::Context::default();
        let mut route = Gateway::try_from(format!(
            "named!edge@LAB.INVALID!gw.invalid:443 {}",
            "35".repeat(32)
        ))
        .unwrap();
        let saved = route;
        let label = lang.text(
            "Шлюз: только Kerberos · MIT GSSAPI (HTTP OUT и IN)",
            "Gateway: Kerberos only · MIT GSSAPI (HTTP OUT and IN)",
        );
        click_label(&ctx, label, |ui| gateway_kerberos_ui(ui, lang, &mut route));
        assert!(route.system_http() && route.is_complete());
        assert_eq!(Gateway::try_from(String::from(route)), Ok(route));
        click_label(&ctx, label, |ui| gateway_kerberos_ui(ui, lang, &mut route));
        assert_eq!(route, saved);
    }
}

#[cfg(any(windows, target_os = "linux"))]
#[test]
fn legacy_kdc_replacement_requires_explicit_save() {
    use ptsr_model::rdp::{Options, gateway::Gateway};

    let mut route = Gateway::try_from(format!("gw.invalid:443 {}", "12".repeat(32))).unwrap();
    route.set_required(true);
    assert!(route.set_identity("edge"));
    let mut saved = ProfileMeta {
        id: "p".into(),
        name: "Fixture".into(),
        folder: String::new(),
        protocol: Protocol::Rdp,
        host: "node.invalid".into(),
        port: 3389,
        username: "user@example.invalid".into(),
        rdp_options: Options {
            nla: Nla::KerberosOnly { kdc_port: 1088 },
            rd_gateway: Some(route),
            strict_name: true,
            ..Default::default()
        },
        gateway: None,
        tags: vec![],
        icon: None,
        resolution: Default::default(),
        has_password: false,
    };
    saved.rdp_options.clipboard.to_remote = true;
    let open = |profile: &ProfileMeta| {
        let mut form = ProfileForm::new(Some(profile.clone()), String::new());
        form.rdp_page = RdpPage::Security;
        form
    };
    for lang in [Language::Ru, Language::En] {
        let ctx = egui::Context::default();
        let click = |form: &mut ProfileForm, label: &str| {
            let mut command = None;
            click_label(&ctx, label, |ui| {
                if let Some(action) =
                    form.ui(ui, lang, &[], &[], &Default::default(), &Default::default())
                {
                    assert!(command.replace(action).is_none());
                }
            });
            command
        };

        let mut form = open(&saved);
        let mut expected = form.draft.clone();
        expected.rdp_options.nla = Nla::SystemKerberosOnly;
        assert!(click(&mut form, sspi_label(lang)).is_none());
        assert_eq!(form.draft, expected);
        drop(form); // Cancel discards the draft without sending a command.

        let mut form = open(&saved);
        assert_eq!(form.draft.rdp_options, saved.rdp_options);
        assert!(click(&mut form, sspi_label(lang)).is_none());
        let Some(Command::SaveProfile {
            draft,
            password: PasswordChange::Keep,
        }) = click(&mut form, lang.text("Сохранить", "Save"))
        else {
            panic!("expected an explicit profile save");
        };
        assert_eq!(draft, expected);
        let mut updated = saved.clone();
        updated.rdp_options = draft.rdp_options;
        assert_eq!(open(&updated).draft, draft);
    }
}
