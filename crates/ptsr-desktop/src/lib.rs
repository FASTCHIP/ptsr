//! Native PTSR workspace. The host owns transport, persistence and secrets at rest.
mod app;
mod d7_actions;
pub use d7_actions::{ProviderPanel, ProviderTarget};
fn app_icon() -> std::sync::Arc<eframe::egui::IconData> {
    static ICON: std::sync::OnceLock<std::sync::Arc<eframe::egui::IconData>> =
        std::sync::OnceLock::new();
    ICON.get_or_init(|| {
        eframe::icon_data::from_png_bytes(include_bytes!("../assets/ptsr.png"))
            .expect("embedded PTSR icon")
            .into()
    })
    .clone()
}
mod editor;
mod exchange;
#[cfg(windows)]
mod explorer;
mod find;
mod forms;
mod metrics_view;
mod picker;
mod print;
mod rdp_file;
mod rdp_resize;
mod rdp_view;
mod session_icons;
mod state;
mod terminal;
mod tools;
mod ui_fonts;
mod vt;
pub use app::{
    AudioDiscovery, AudioRefresh, PtsrApp, rdp_delivery, run, run_with, run_with_audio,
    run_with_audio_devices, run_with_audio_discovery, run_with_audio_mode, run_with_provider,
    run_with_queues, run_with_refreshable_services, run_with_services,
};
/// The exact egui version used by the native view; headless controls drive
/// `PtsrApp::show` with this context and do not open a window.
pub use eframe::egui;

fn rgb(c: u32) -> eframe::egui::Color32 {
    eframe::egui::Color32::from_rgb((c >> 16) as u8, (c >> 8) as u8, c as u8)
}
