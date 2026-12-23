use super::*;
use ptsr_model::rdp::Nla;

#[test]
fn nla_choice_is_explicit_reversible_and_localized() {
    for lang in [Language::Ru, Language::En] {
        let ctx = egui::Context::default();
        let mut mode = ptsr_model::rdp::Options::default().nla;
        let render = |mode: &mut Nla, events| {
            ctx.run_ui(
                egui::RawInput {
                    events,
                    ..Default::default()
                },
                |ui| nla_ui(ui, lang, mode),
            )
        };
        let click = |mode: &mut Nla, label: &str| {
            let output = render(mode, vec![]);
            let pos = output
                .shapes
                .iter()
                .find_map(|s| match &s.shape {
                    egui::Shape::Text(t) if t.galley.job.text == label => {
                        Some(t.pos + t.galley.size() * 0.5)
                    }
                    _ => None,
                })
                .unwrap();
            render(mode, vec![egui::Event::PointerMoved(pos)]);
            let events = [true, false].map(|pressed| egui::Event::PointerButton {
                pos,
                button: egui::PointerButton::Primary,
                pressed,
                modifiers: Default::default(),
            });
            render(mode, events.into());
        };
        let label = lang.text("Только Kerberos (без NTLM)", "Kerberos only (no NTLM)");
        assert_eq!(mode, Nla::ConfirmNtlm);
        click(&mut mode, label);
        assert_eq!(mode, Nla::KerberosOnly { kdc_port: 0 });
        mode = Nla::KerberosOnly { kdc_port: 1088 };
        click(&mut mode, label);
        assert_eq!(mode, Nla::KerberosOnly { kdc_port: 1088 });
        if cfg!(windows) {
            click(
                &mut mode,
                lang.text(
                    "Только Kerberos · Windows SSPI",
                    "Kerberos only · Windows SSPI",
                ),
            );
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
        let texts: Vec<_> = output
            .shapes
            .iter()
            .filter_map(|s| match &s.shape {
                egui::Shape::Text(t) => Some(t.galley.job.text.as_str()),
                _ => None,
            })
            .collect();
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
