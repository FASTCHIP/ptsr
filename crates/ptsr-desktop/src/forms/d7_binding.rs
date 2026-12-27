use super::*;
use crate::d7_actions::ProfilePanel;
use crate::{ProviderPanel, ProviderTarget};
use ptsr_model::rdp::{Nla, gateway::Gateway};

#[derive(Default)]
struct Probe(usize);

impl ProviderPanel for Probe {
    fn show(&mut self, _: &mut egui::Ui, _: Language, target: ProviderTarget) -> bool {
        assert!(matches!(
            target,
            ProviderTarget::Profile { revision: 1, .. }
        ));
        self.0 += 1;
        true
    }
    fn end_pass(&mut self) {}
}

fn route(who: &str, digit: &str) -> Gateway {
    let mut gw = Gateway::try_from(format!("gw.invalid:443 {}", digit.repeat(32))).unwrap();
    gw.set_required(true);
    assert!(gw.set_identity(who));
    gw
}

fn check(change: impl Fn(&mut ProfileForm)) {
    let saved = ProfileMeta {
        id: "p".into(),
        name: "Fixture".into(),
        folder: String::new(),
        protocol: Protocol::Rdp,
        host: "machine.invalid".into(),
        port: 3389,
        username: "operator@example.invalid".into(),
        rdp_options: ptsr_model::rdp::Options {
            strict_name: true,
            nla: Nla::SystemKerberosOnly,
            rd_gateway: Some(route("edge", "12")),
            ..Default::default()
        },
        gateway: None,
        tags: vec![],
        icon: None,
        resolution: Default::default(),
        has_password: false,
    };
    for (width, height) in [(433., 280.), (1120., 720.)] {
        let ctx = egui::Context::default();
        let mut form = ProfileForm::new(Some(saved.clone()), String::new());
        let render = |form: &mut ProfileForm| {
            let mut probe = Probe::default();
            let input = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    Vec2::new(width, height),
                )),
                ..Default::default()
            };
            let _ = ctx.run_ui(input, |ui| {
                let binding = ProfilePanel {
                    panel: &mut probe,
                    selected: Some(&saved),
                    revision: 1,
                };
                assert!(
                    form.ui_with_provider(
                        ui,
                        Language::En,
                        &[],
                        std::slice::from_ref(&saved),
                        (&Default::default(), &Default::default()),
                        Some(binding)
                    )
                    .is_none()
                );
            });
            probe.0
        };
        assert!(render(&mut form) > 0);
        change(&mut form);
        assert_eq!(render(&mut form), 0, "stale route offered to provider");
        form = ProfileForm::new(Some(saved.clone()), String::new());
        assert!(render(&mut form) > 0);
    }
}

#[test]
fn d7_gateway_remove_revokes_offer() {
    check(|f| f.draft.rdp_options.rd_gateway = None);
}

#[test]
fn d7_gateway_identity_revokes_offer() {
    check(|f| f.draft.rdp_options.rd_gateway = Some(route("other", "12")));
}

#[test]
fn d7_gateway_pin_revokes_offer() {
    check(|f| f.draft.rdp_options.rd_gateway = Some(route("edge", "34")));
}

#[test]
fn d7_nla_edit_revokes_offer() {
    check(|f| f.draft.rdp_options.nla = Nla::Ntlm);
}

#[test]
fn d7_strict_name_edit_revokes_offer() {
    check(|f| f.draft.rdp_options.strict_name = false);
}
