//! Gateway selection is available only on SSH profiles.
use super::*;
impl ProfileForm {
    pub(super) fn ssh_gateway_ui(
        &mut self,
        ui: &mut egui::Ui,
        lang: Language,
        profiles: &[ProfileMeta],
    ) {
        let t = |a, b| lang.text(a, b);
        ui.label(t("SSH-шлюз", "SSH gateway"));
        let direct = t("Напрямую", "Direct");
        let label = gateway_label;
        let current = self
            .draft
            .gateway
            .as_ref()
            .map(|g| {
                profiles
                    .iter()
                    .find(|p| p.id == g.id)
                    .map(label)
                    .unwrap_or_else(|| format!("{}@{}:{}", g.username, g.host, g.port))
            })
            .unwrap_or_else(|| direct.into());
        ComboBox::from_id_salt("ssh-gateway")
            .selected_text(current)
            .show_ui(ui, |ui| {
                ui.selectable_value(&mut self.draft.gateway, None, direct);
                for p in profiles.iter().filter(|p| {
                    p.protocol == Protocol::Ssh && eligible_gateway(p, self.draft.id.as_deref())
                }) {
                    ui.selectable_value(
                        &mut self.draft.gateway,
                        Some(ptsr_model::GatewayRef::from_profile(p)),
                        label(p),
                    );
                }
            });
        ui.end_row();
        ui.label("");
        ui.small(t(
            "Для шлюза нужен профиль с сохранённым паролем.",
            "The gateway needs a profile with a saved password.",
        ));
        ui.end_row();
    }
}
