pub(crate) mod card;
#[cfg(test)]
mod d7_tests;
mod dialogs;
mod home;
pub(crate) mod idle_lock;
mod interactive;
#[cfg(test)]
mod lane_tests;
mod mux;
#[cfg(test)]
mod mux_tests;
mod pane_ui;
mod peripherals;
#[cfg(test)]
mod plain_fields_tests;
#[cfg(test)]
mod print_tests;
pub mod rdp_delivery;
mod relief;
pub(crate) mod resources;
mod sidebar;
mod splitter;
pub(crate) mod tags;
pub(crate) use tags::parse_tags;
#[cfg(test)]
mod tree_drag_tests;
mod visible;
use relief::{Icon, raised};

use crate::{
    forms::{Dialog, ProfileForm, Secret},
    rgb,
    state::{Tab, Workspace, stage_name},
};
use eframe::egui::{
    self, Align, Button, CornerRadius, Frame, Key, Layout, RichText, ScrollArea, Sense, Stroke, Ui,
    UiBuilder, Vec2,
};
use ptsr_model::{
    Command, Event, Language, PaneId, ProfileMeta, Protocol, Settings, Stage, Theme,
    command_queue::{CommandSender, SubmitError},
    palette::Palette,
};
use std::{
    collections::{BTreeMap, HashSet},
    sync::Arc,
    sync::mpsc::{Receiver, Sender},
    time::Duration,
};

/// Direct sink for the startup-error window and standalone fixtures, or the
/// bounded controller sender. The direct sink is never forwarded to a controller.
pub enum CommandSink {
    Controller(CommandSender),
    Standalone(Sender<Command>),
}
impl From<CommandSender> for CommandSink {
    fn from(tx: CommandSender) -> Self {
        Self::Controller(tx)
    }
}
impl From<Sender<Command>> for CommandSink {
    fn from(tx: Sender<Command>) -> Self {
        Self::Standalone(tx)
    }
}
impl CommandSink {
    pub(crate) fn send(&self, command: Command) -> Result<(), SubmitError> {
        match self {
            Self::Controller(tx) => tx.send(command),
            Self::Standalone(tx) => tx.send(command).map_err(|_| SubmitError::Disconnected),
        }
    }

    /// Graphical input from the window carries the screen it was formed for;
    /// a standalone test sink has no controller generation to bind.
    pub(crate) fn send_attached(
        &self,
        command: Command,
        screen: Option<ptsr_model::command_queue::DisplayBinding>,
    ) -> Result<(), SubmitError> {
        match self {
            Self::Controller(tx) => tx.send_framed(command, screen),
            Self::Standalone(tx) => tx.send(command).map_err(|_| SubmitError::Disconnected),
        }
    }
}

/// Start the native window on the caller's UI thread. The host supplies the initial snapshot.
pub fn run(command_tx: impl Into<CommandSink>, event_rx: Receiver<Event>) -> eframe::Result<()> {
    run_with(command_tx, event_rx, None)
}

/// Starts the workspace with an optional directory for session journals.
///
/// The host passes its private profile directory; without one the Journal
/// button still opens the consent dialog but recording stays unavailable, so a
/// caller that only has a command sink never writes files.
pub fn run_with(
    command_tx: impl Into<CommandSink>,
    event_rx: Receiver<Event>,
    journal_dir: Option<std::path::PathBuf>,
) -> eframe::Result<()> {
    run_with_audio(command_tx, event_rx, journal_dir, false)
}

/// The host states whether it supplies a system audio adapter. This is a
/// preflight hint only, not device readiness or consent; admission re-checks
/// the backend before any login is opened.
pub fn run_with_audio(
    command_tx: impl Into<CommandSink>,
    event_rx: Receiver<Event>,
    journal_dir: Option<std::path::PathBuf>,
    system_audio_available: bool,
) -> eframe::Result<()> {
    run_with_audio_mode(
        command_tx,
        event_rx,
        journal_dir,
        system_audio_available,
        false,
    )
}

/// Like `run_with_audio`, with an explicit note that the host adapter is a
/// local simulator rather than physical playback or a real microphone.
pub fn run_with_audio_mode(
    command_tx: impl Into<CommandSink>,
    event_rx: Receiver<Event>,
    journal_dir: Option<std::path::PathBuf>,
    system_audio_available: bool,
    system_audio_simulated: bool,
) -> eframe::Result<()> {
    run_audio_view(command_tx, event_rx, journal_dir, move |app| {
        app.configure_audio(system_audio_available, system_audio_simulated);
    })
}

pub fn run_with_audio_devices(
    command_tx: impl Into<CommandSink>,
    event_rx: Receiver<Event>,
    journal_dir: Option<std::path::PathBuf>,
    devices: ptsr_model::rdp::audio::DeviceList,
) -> eframe::Result<()> {
    run_audio_view(command_tx, event_rx, journal_dir, move |app| {
        app.configure_audio_devices(devices);
    })
}

pub type AudioDiscovery = Box<dyn FnOnce() -> ptsr_model::rdp::audio::DeviceList + Send>;
pub type AudioRefresh = Arc<dyn Fn() -> ptsr_model::rdp::audio::DeviceList + Send + Sync>;

enum AudioScan {
    Idle(AudioDiscovery),
    Pending(Receiver<ptsr_model::rdp::audio::DeviceList>),
    Complete,
}

pub fn run_with_audio_discovery(
    command_tx: impl Into<CommandSink>,
    event_rx: Receiver<Event>,
    journal_dir: Option<std::path::PathBuf>,
    discover: Option<AudioDiscovery>,
) -> eframe::Result<()> {
    run_with_queues(command_tx, event_rx, journal_dir, discover, None)
}

/// Only a host that explicitly supplies a queue root enables virtual printing.
pub fn run_with_queues(
    command_tx: impl Into<CommandSink>,
    event_rx: Receiver<Event>,
    journal_dir: Option<std::path::PathBuf>,
    discover: Option<AudioDiscovery>,
    queue_root: Option<std::path::PathBuf>,
) -> eframe::Result<()> {
    run_with_services(
        command_tx,
        event_rx,
        journal_dir,
        discover,
        queue_root,
        None,
    )
}

pub fn run_with_provider(
    command_tx: impl Into<CommandSink>,
    event_rx: Receiver<Event>,
    journal_dir: Option<std::path::PathBuf>,
    discover: Option<AudioDiscovery>,
    provider: Option<Box<dyn crate::ProviderPanel>>,
) -> eframe::Result<()> {
    run_with_services(command_tx, event_rx, journal_dir, discover, None, provider)
}

/// The two optional host capabilities are independent. No printer selection
/// enables a provider operation and no provider supplies a printer queue.
pub fn run_with_services(
    command_tx: impl Into<CommandSink>,
    event_rx: Receiver<Event>,
    journal_dir: Option<std::path::PathBuf>,
    discover: Option<AudioDiscovery>,
    queue_root: Option<std::path::PathBuf>,
    provider: Option<Box<dyn crate::ProviderPanel>>,
) -> eframe::Result<()> {
    run_with_refreshable_services(
        command_tx,
        event_rx,
        journal_dir,
        (discover, None),
        queue_root,
        provider,
    )
}
pub fn run_with_refreshable_services(
    command_tx: impl Into<CommandSink>,
    event_rx: Receiver<Event>,
    journal_dir: Option<std::path::PathBuf>,
    audio: (Option<AudioDiscovery>, Option<AudioRefresh>),
    queue_root: Option<std::path::PathBuf>,
    provider: Option<Box<dyn crate::ProviderPanel>>,
) -> eframe::Result<()> {
    let (discover, refresh) = audio;
    run_audio_view(command_tx, event_rx, journal_dir, move |app| {
        let directories = queue_root.map(|root| {
            Arc::new(crate::print::DirectoryBackend::new(root))
                as Arc<dyn crate::print::QueueBackend>
        });
        #[cfg(windows)]
        let directories = Some(crate::print::system::stock(directories));
        #[cfg(target_os = "linux")]
        let directories = Some(crate::print::cups::stock(directories));
        app.print_backend = directories;
        app.configure_provider(provider);
        if let Some(discover) = discover {
            app.configure_audio_discovery(discover);
            app.audio_refresh = refresh;
        }
    })
}

fn run_audio_view(
    command_tx: impl Into<CommandSink>,
    event_rx: Receiver<Event>,
    journal_dir: Option<std::path::PathBuf>,
    configure: impl FnOnce(&mut PtsrApp) + 'static,
) -> eframe::Result<()> {
    let command_tx = command_tx.into();
    let result = eframe::run_native(
        "PTSR",
        eframe::NativeOptions {
            viewport: egui::ViewportBuilder::default()
                .with_icon(crate::app_icon())
                .with_inner_size([1120.0, 720.0])
                .with_min_inner_size([650.0, 420.0]),
            renderer: eframe::Renderer::Glow,
            ..Default::default()
        },
        Box::new(move |_| {
            let mut app = PtsrApp::new_with_journal(command_tx, event_rx, journal_dir.clone());
            configure(&mut app);
            Ok(Box::new(app))
        }),
    );
    #[cfg(windows)]
    crate::explorer::shutdown_exports();
    result
}

/// An independent view with no transport or persistent UI storage of its own.
pub struct PtsrApp {
    ws: Workspace,
    file_consent: rdp_delivery::file_clip::Consent,
    print_backend: Option<Arc<dyn crate::print::QueueBackend>>,
    provider: Option<Box<dyn crate::ProviderPanel>>,
    audio_devices: Option<ptsr_model::rdp::audio::DeviceList>,
    audio_scan: Option<AudioScan>,
    audio_refresh: Option<AudioRefresh>,
    system_audio_available: bool,
    system_audio_simulated: bool,
    sidebar: bool,
    sidebar_drag: Option<splitter::Drag>,
    files: bool,
    narrow: bool,
    deferred_files: bool,
    // A reconnect can replace the transport between frames without changing panes.
    observed_ssh: Option<(PaneId, u64)>,
    watching: Option<(PaneId, u64)>,
    query: String,
    favorites_only: bool,
    active_group: Option<ptsr_model::DynamicGroup>,
    group_draft: Option<ptsr_model::DynamicGroup>,
    book_index: sidebar::TreeIndex,
    home_query: String,
    account_query: String,
    home_index: sidebar::HomeIndex,
    folded: HashSet<String>,
    folder: String,
    dialog: Option<Dialog>,
    idle_lock: Option<idle_lock::Timer>,
    challenge_secret: Secret,
    challenge_pane: Option<PaneId>,
    challenge_key: Option<dialogs::LoginKey>,
    shown_interactive: Option<(PaneId, u64)>,
    focus_terminal: bool,
    link_sizes: BTreeMap<PaneId, (u16, u16)>,
    /// A Ctrl/Shift row click waits for the frame's full row order before the
    /// range is resolved, so a Shift-click covers exactly the drawn rows.
    pending_click: Option<(String, crate::state::ClickMods)>,
}
impl PtsrApp {
    pub fn new(command_tx: impl Into<CommandSink>, event_rx: Receiver<Event>) -> Self {
        Self::new_with_journal(command_tx, event_rx, None)
    }

    /// Builds the window and hands the host's private journal directory to the
    /// workspace; `None` keeps session recording unavailable.
    pub fn new_with_journal(
        command_tx: impl Into<CommandSink>,
        event_rx: Receiver<Event>,
        journal_dir: Option<std::path::PathBuf>,
    ) -> Self {
        let mut ws = Workspace::new(command_tx, event_rx);
        ws.set_journal_dir(journal_dir);
        Self {
            ws,
            file_consent: Default::default(),
            print_backend: None,
            provider: None,
            audio_devices: None,
            audio_scan: None,
            audio_refresh: None,
            system_audio_available: false,
            system_audio_simulated: false,
            sidebar: true,
            sidebar_drag: None,
            files: false,
            narrow: false,
            deferred_files: false,
            observed_ssh: None,
            watching: None,
            query: String::new(),
            favorites_only: false,
            active_group: None,
            group_draft: None,
            book_index: Default::default(),
            home_query: String::new(),
            account_query: String::new(),
            home_index: Default::default(),
            folded: HashSet::new(),
            folder: String::new(),
            dialog: None,
            idle_lock: None,
            challenge_secret: Secret::default(),
            challenge_pane: None,
            challenge_key: None,
            shown_interactive: None,
            focus_terminal: false,
            link_sizes: BTreeMap::new(),
            pending_click: None,
        }
    }
    /// Install the host's panel before rendering. Dropping a previous client
    /// also revokes its pending delivery channel.
    pub fn configure_provider(&mut self, provider: Option<Box<dyn crate::ProviderPanel>>) {
        self.provider = provider;
    }

    /// The host states whether its audio adapter is available and whether it
    /// is only a local simulator; a simulator must be named as such in consent.
    pub fn configure_audio(&mut self, available: bool, simulated: bool) {
        if matches!(
            self.dialog,
            Some(Dialog::AudioOnce { .. } | Dialog::LocalResources(_))
        ) {
            self.dialog = None;
        }
        self.audio_devices = None;
        self.audio_scan = None;
        self.audio_refresh = None;
        self.system_audio_available = available;
        self.system_audio_simulated = simulated;
    }

    pub fn configure_audio_devices(&mut self, list: ptsr_model::rdp::audio::DeviceList) {
        self.configure_audio(!list.playback.is_empty() || !list.capture.is_empty(), false);
        self.audio_devices = Some(list);
    }

    pub fn configure_audio_discovery(&mut self, discover: AudioDiscovery) {
        self.configure_audio(false, false);
        self.audio_scan = Some(AudioScan::Idle(discover));
    }

    fn poll_audio_devices(&mut self, ctx: &egui::Context) {
        let Some(AudioScan::Pending(rx)) = &self.audio_scan else {
            return;
        };
        let list = match rx.try_recv() {
            Ok(list) => list,
            Err(std::sync::mpsc::TryRecvError::Disconnected) => Default::default(),
            Err(std::sync::mpsc::TryRecvError::Empty) => {
                if matches!(self.dialog, Some(Dialog::AudioOnce { .. })) {
                    ctx.request_repaint_after(std::time::Duration::from_millis(50));
                }
                return;
            }
        };
        self.audio_scan = Some(AudioScan::Complete);
        self.system_audio_available = !list.playback.is_empty() || !list.capture.is_empty();
        self.audio_devices = Some(list);
    }

    /// Render a frame into an egui root UI (also usable by renderer-independent tests).
    pub fn show(&mut self, ui: &mut Ui) {
        self.ws.poll();
        // Check withdrawal on background panes too, even without reader requests.
        for tab in &self.ws.tabs {
            if let crate::state::Content::Desktop(view) = &tab.content
                && let Some(control) = &view.device
            {
                control.snapshot();
            }
        }
        self.poll_audio_devices(ui.ctx());
        // Hidden and finished panes won't run rdp_area. A focused key-up can still
        // retire a hold from their previous capture, never send a command.
        self.ws.observe_inactive_rdp_releases(ui);
        // A discarded layout may have painted a tab that this pass hides.
        if ui.ctx().current_pass_index() > 0 {
            let frame = ui.ctx().cumulative_frame_nr();
            for tab in &mut self.ws.tabs {
                if let crate::state::Content::Desktop(view) = &mut tab.content {
                    view.discard_first_paint(frame);
                }
            }
        }
        // Persist the arrangement only when it changed; no-op on a quiet frame.
        self.ws.sync_layout();
        for ed in &mut self.ws.editors {
            ed.guard_hidden_close(ui.ctx());
        }
        // Keep only non-sensitive folder drafts available for copying or
        // cancelling. Their submit buttons require a live session list.
        if self.ws.offline
            && !matches!(
                self.dialog,
                Some(
                    Dialog::About
                        | Dialog::Folder(_)
                        | Dialog::FolderTags { .. }
                        | Dialog::RenameFolder { .. }
                )
            )
        {
            self.dialog = None;
        }
        ui.ctx().request_repaint_after(Duration::from_millis(32));
        let settings = self.ws.snapshot.settings.clone();
        // Hidden rounds must expire before tab switches or pending Send actions.
        if settings.time_interactive
            && let Some(minutes) = settings.draft_idle_minutes
        {
            self.ws.expire_interactive(ui.ctx(), minutes);
        }
        self.ws
            .exchange
            .expire_draft(ui.ctx(), settings.draft_idle_minutes);
        // A challenge or the exchange overlay can hide a still-open form.
        if let Some(dialog) = &mut self.dialog {
            dialog.expire_draft(ui.ctx(), settings.draft_idle_minutes);
        }
        appearance(ui.ctx(), &settings);
        let p = settings.theme.palette();
        let lang = settings.language;
        let style = visual(settings.theme, p);
        let theme = match settings.theme {
            Theme::Light => egui::Theme::Light,
            Theme::Dark | Theme::BlackGreen => egui::Theme::Dark,
        };
        ui.ctx().set_theme(theme);
        ui.ctx().set_style_of(theme, style.clone());
        ui.set_style(style);
        if self.lock_screen(ui, lang) {
            self.ws.file_panels.clear();
            self.file_consent = Default::default();
            let active = self.ws.active;
            for tab in &mut self.ws.tabs {
                if let crate::state::Content::Desktop(view) = &mut tab.content {
                    if Some(tab.id) == active {
                        view.observe_blocked_keys(ui);
                    }
                    view.delivery = None;
                }
            }
            if let Some(provider) = &mut self.provider {
                provider.end_pass();
            }
            return;
        }
        let previous = self.ws.active;
        let embedded = ui.ctx().embed_viewports();
        let blocked = (embedded && self.ws.editors.iter().any(|ed| !ed.hidden))
            || self.dialog.is_some()
            || self.ws.exchange.opened()
            || !self.ws.challenges.is_empty();
        let last_interactive = self.shown_interactive.take();
        let interactive = self.ws.active_interactive();
        // Hold text from a visible round away from the rest of the window, even
        // if a click changes tabs or opens another dialog in this same frame.
        let mut prompt_text = last_interactive
            .map(|_| Self::take_prompt_text(ui))
            .unwrap_or_default();
        let graphical = self
            .ws
            .active_tab()
            .is_some_and(|tab| tab.protocol == Some(Protocol::Rdp));
        if !blocked && interactive.is_none() && last_interactive.is_none() && !graphical {
            // Use the modifiers at keydown, not those left at the end of the frame.
            let (mut local, mut find) = (false, false);
            ui.input_mut(|i| {
                i.events.retain(|event| {
                    let egui::Event::Key {
                        key,
                        pressed: true,
                        repeat: false,
                        modifiers,
                        ..
                    } = event
                    else {
                        return true;
                    };
                    if !modifiers.ctrl || !modifiers.shift || modifiers.alt || modifiers.mac_cmd {
                        return true;
                    }
                    match key {
                        Key::T => local = true,
                        Key::F => find = true,
                        _ => return true,
                    }
                    false
                })
            });
            if local {
                self.ws.local();
            }
            if find {
                self.open_find();
            }
        }
        // Never intercept readline Ctrl+K, remote RDP input, authentication or editor prompts.
        if !blocked && self.ws.active.is_none() && last_interactive.is_none() && interactive.is_none()
            && ui.input_mut(|i| {
                let pressed=i.events.iter().any(|e| matches!(e,egui::Event::Key { key:Key::K,pressed:true,repeat:false,modifiers,.. } if modifiers.ctrl && !modifiers.shift && !modifiers.alt && !modifiers.mac_cmd));
                pressed && i.consume_key(egui::Modifiers::CTRL, Key::K)
            }) {
            self.sidebar = true;
            self.files = false;
            ui.memory_mut(|m|m.request_focus(egui::Id::new("session-filter")));
        }
        ui.scope(|ui| {
            if blocked {
                ui.disable();
            }
            let narrow = ui.available_width() <= 650.;
            if narrow && !self.narrow && self.files && self.sidebar {
                self.sidebar = false;
                self.deferred_files = true;
            }
            self.narrow = narrow;
            self.sync_files();
            self.top(ui, lang, p);
            if !blocked {
                self.file_clip_bar(ui, lang);
            }
            let (body, _) = ui.allocate_exact_size(
                Vec2::new(
                    ui.available_width(),
                    (ui.available_height() - if self.watching.is_some() { 52.0 } else { 25.0 })
                        .max(0.0),
                ),
                Sense::hover(),
            );
            ui.painter().rect_filled(body, 0.0, rgb(p.panel));
            let mut work = body;
            if self.narrow
                && self.sidebar
                && self.files
                && self.ws.active_tab().is_some_and(Tab::connected_ssh)
            {
                // The file view replaces, rather than squeezes, the live terminal.
                self.sidebar_drag = None;
                let mut files =
                    ui.new_child(UiBuilder::new().id_salt("compact-files").max_rect(body));
                files.set_clip_rect(body.intersect(ui.clip_rect()));
                ScrollArea::vertical()
                    .id_salt(("files", self.ws.active))
                    .show(&mut files, |ui| {
                        ui.set_min_width(ui.available_width());
                        self.sftp(ui, lang);
                    });
                self.status(ui, lang, p);
                return;
            }
            if settings.interface == ptsr_model::Interface::Workspace && !self.narrow {
                let strip = egui::Rect::from_min_size(body.min, Vec2::new(54., body.height()));
                ui.painter().rect_filled(strip, 0., rgb(p.toolbar_bg));
                let mut tools = ui.new_child(
                    UiBuilder::new()
                        .id_salt("activity")
                        .max_rect(strip.shrink(3.))
                        .layout(Layout::top_down(Align::Center)),
                );
                if tools
                    .selectable_label(self.sidebar && !self.files, "☰")
                    .on_hover_text(lang.text("Сессии", "Sessions"))
                    .clicked()
                {
                    self.sidebar = !self.sidebar || self.files;
                    self.files = false;
                }
                if tools
                    .add_enabled(!self.ws.offline, raised(">_"))
                    .on_hover_text(lang.text("Терминал", "Terminal"))
                    .clicked()
                {
                    self.ws.local();
                    self.focus_terminal = true;
                }
                if self.ws.active_tab().is_some_and(Tab::connected_ssh)
                    && tools
                        .selectable_label(self.sidebar && self.files, "SFTP")
                        .clicked()
                {
                    self.sidebar = !self.sidebar || !self.files;
                    self.files = true;
                }
                work.min.x = strip.max.x;
            }
            if self.sidebar {
                let (left, right) = self.split_sidebar(ui, work, &settings);
                work = right;
                let mut left_ui = ui.new_child(
                    UiBuilder::new()
                        .id_salt("sidebar")
                        .max_rect(left)
                        .layout(Layout::top_down(Align::Min)),
                );
                left_ui.set_clip_rect(left.intersect(ui.clip_rect()));
                self.sidebar_ui(&mut left_ui, lang, p);
            } else {
                self.sidebar_drag = None;
            }
            let mut content = ui.new_child(
                UiBuilder::new()
                    .id_salt("workspace")
                    .max_rect(work)
                    .layout(Layout::top_down(Align::Min)),
            );
            content.set_clip_rect(work.intersect(ui.clip_rect()));
            self.tabs(&mut content, &settings, p);
            if self.ws.active != previous {
                // The old owner won't paint. Retire this frame's physical ups
                // after the switch copied its holds, without sending a second up.
                self.ws.observe_inactive_rdp_releases(ui);
                self.focus_terminal = true;
                self.sync_files();
                ui.ctx().request_repaint();
            }
            let blocked = blocked
                || (embedded && self.ws.editors.iter().any(|ed| !ed.hidden))
                || self.dialog.is_some()
                || self.ws.exchange.opened();
            if let Some(id) = self.ws.active {
                if !blocked && let Some(key) = self.ws.active_interactive() {
                    if last_interactive == Some(key) {
                        content.input_mut(|i| i.events.append(&mut prompt_text));
                    }
                    if self.interactive_login_ui(
                        &mut content,
                        lang,
                        key,
                        last_interactive != Some(key),
                    ) {
                        self.shown_interactive = Some(key);
                    }
                    if last_interactive == Some(key) {
                        Self::take_prompt_text(&content);
                    }
                } else {
                    let block_input = blocked || last_interactive.is_some();
                    if block_input {
                        self.ws.release_rdp(id);
                    }
                    self.work_area(&mut content, id, &settings, block_input);
                }
            } else {
                self.home(&mut content, lang, p);
            }
            self.status(ui, lang, p);
        });
        if !self.ws.challenges.is_empty() {
            self.challenge(ui.ctx(), lang);
        } else {
            if self.challenge_pane.take().is_some() {
                self.challenge_secret = Secret::default();
                self.challenge_key = None;
            }
            if (!embedded || self.ws.editors.iter().all(|ed| ed.hidden))
                && self.ws.exchange.opened()
            {
                if let Some(op) = self.ws.exchange.ui(ui.ctx(), lang) {
                    self.ws.send(Command::Interchange(op));
                }
            } else {
                self.modal(ui.ctx(), lang);
            }
        }
        if !embedded || self.ws.challenges.is_empty() {
            for mut ed in std::mem::take(&mut self.ws.editors) {
                if ed.hidden {
                    self.ws.editors.push(ed);
                    continue;
                }
                let connected =
                    !self.ws.offline && self.ws.tab(ed.pane).is_some_and(Tab::connected_ssh);
                match ed.show(ui.ctx(), lang, connected) {
                    crate::editor::Action::Close => {
                        if connected {
                            self.ws.send(Command::ForgetText {
                                pane: ed.pane,
                                doc: ed.doc,
                            });
                        }
                    }
                    act => {
                        if matches!(act, crate::editor::Action::Check) {
                            let sent = ed.body().is_some_and(|text| {
                                self.ws.send(Command::CheckText {
                                    pane: ed.pane,
                                    doc: ed.doc,
                                    text,
                                })
                            });
                            if !sent {
                                ed.receive(
                                    ptsr_model::EditorReply::Failed(self.ws.notice.clone()),
                                    lang,
                                );
                            }
                        }
                        if matches!(act, crate::editor::Action::Save) {
                            let encoding = ed.save_encoding();
                            let sent = ed.body().is_some_and(|text| {
                                self.ws.send(Command::SaveText {
                                    pane: ed.pane,
                                    doc: ed.doc,
                                    text,
                                    encoding,
                                })
                            });
                            if !sent {
                                ed.receive(
                                    ptsr_model::EditorReply::Failed(self.ws.notice.clone()),
                                    lang,
                                );
                            }
                        }
                        self.ws.editors.push(ed);
                    }
                }
            }
        }
        self.finish_editor_input(ui);
        if let Some(provider) = &mut self.provider {
            provider.end_pass();
        }
    }
    fn take_prompt_text(ui: &Ui) -> Vec<egui::Event> {
        ui.input_mut(|i| {
            i.events
                .extract_if(.., |event| {
                    matches!(
                        event,
                        egui::Event::Text(_)
                            | egui::Event::Paste(_)
                            | egui::Event::Ime(_)
                            | egui::Event::Key {
                                key: Key::Backspace,
                                ..
                            }
                    )
                })
                .collect()
        })
    }
    fn open_files(&mut self) {
        let Some(tab) = self.ws.active_tab().filter(|tab| tab.connected_ssh()) else {
            return;
        };
        self.deferred_files = false;
        self.sidebar = true;
        self.files = true;
        if tab.sftp.address.is_empty() && !tab.sftp.address_draft && tab.sftp.pending.is_none() {
            self.ws.list(tab.id, ".".into());
        }
    }
    fn toggle_files(&mut self) {
        if self.files && self.sidebar {
            self.files = false;
            if self.narrow {
                self.sidebar = false;
                self.focus_terminal = true;
            }
        } else {
            self.open_files();
        }
    }
    fn sync_files(&mut self) {
        let ssh = self
            .ws
            .active_tab()
            .filter(|tab| tab.connected_ssh())
            .map(|tab| (tab.id, tab.ssh_generation));
        if self.observed_ssh != ssh {
            self.observed_ssh = ssh;
            self.deferred_files = ssh.is_some();
            self.files = false;
            if self.narrow && ssh.is_some() {
                self.sidebar = false;
            }
        }
        // A narrow first connection defers the listing until explicit open or
        // the first wide frame. Watching follows the transport, not the view.
        if !self.narrow && self.deferred_files {
            self.open_files();
        }
        let next = ssh.filter(|_| self.ws.snapshot.settings.ssh_metrics && !self.ws.offline);
        if self.watching != next {
            if let Some((old, generation)) = self.watching
                && self
                    .ws
                    .tab(old)
                    .is_some_and(|tab| tab.connected_ssh() && tab.ssh_generation == generation)
            {
                if !self.ws.send(Command::WatchMetrics {
                    pane: old,
                    enable: false,
                }) {
                    return;
                }
                if let Some(t) = self.ws.tab_mut(old) {
                    t.metrics = None;
                }
            }
            self.watching = None;
            if let Some((pane, _)) = next
                && self.ws.send(Command::WatchMetrics { pane, enable: true })
            {
                self.watching = next;
                if let Some(tab) = self.ws.tab_mut(pane) {
                    tab.metrics = Some(ptsr_model::MetricsState::Opening);
                }
            }
        }
    }
    fn connect_selected(&mut self) {
        if self.ws.offline {
            return;
        }
        match self.ws.profile().cloned() {
            Some(p) if p.protocol == Protocol::Telnet => self.dialog = Some(Dialog::Telnet(p)),
            Some(_) => {
                self.ws.connect();
                self.focus_terminal = true;
            }
            _ => {}
        }
    }
    fn pick_profile(&mut self, id: &str, activate: bool) {
        self.ws.pick(id);
        if activate {
            self.connect_selected();
        }
    }
    fn set_theme(&mut self) {
        let mut s = self.ws.snapshot.settings.clone();
        s.theme = match s.theme {
            Theme::Light => Theme::Dark,
            Theme::Dark => Theme::BlackGreen,
            Theme::BlackGreen => Theme::Light,
        };
        self.ws.settings(s);
    }
    fn set_language(&mut self) {
        let mut s = self.ws.snapshot.settings.clone();
        s.language = if s.language == Language::Ru {
            Language::En
        } else {
            Language::Ru
        };
        self.ws.settings(s);
    }
    fn title(tab: &Tab, lang: Language) -> &str {
        if tab.protocol.is_none() {
            lang.text("Локальный терминал", "Local terminal")
        } else {
            &tab.title
        }
    }
    fn top(&mut self, ui: &mut Ui, lang: Language, p: Palette) {
        let pad = if self.narrow {
            1
        } else if self.ws.snapshot.settings.interface == ptsr_model::Interface::ClassicPro {
            3
        } else {
            6
        };
        panel(ui, p.toolbar_bg, p.border, pad, |ui| {
            ui.horizontal(|ui| self.command_row(ui, lang, p))
        });
    }
    fn command_row(&mut self, ui: &mut Ui, lang: Language, p: Palette) {
        let t = |a, b| lang.text(a, b);
        let can_edit = self.ws.ready && !self.ws.offline;
        use ptsr_model::Interface;
        let mode = self.ws.snapshot.settings.interface;
        let classic = mode == Interface::ClassicPro;
        let wide = ui.available_width() >= 930.;
        let compact = self.narrow;
        let rail = mode == Interface::Workspace && !compact;

        ui.set_min_height(if classic || compact { 23. } else { 28. });
        if !classic {
            ui.spacing_mut().item_spacing.x = 7.;
        }
        let menu_height = (ui.ctx().content_rect().bottom()
            - ui.cursor().top()
            - ui.spacing().interact_size.y
            - 20.)
            .max(60.);
        // A click on a submenu or the scrollbar is not a command. Only leaf
        // actions close the menu explicitly; keep normal outside dismissal.
        egui::containers::menu::MenuButton::new(
            RichText::new("PTSR  ▾").strong().color(rgb(p.accent)),
        )
        .config(
            egui::containers::menu::MenuConfig::default()
                .close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside),
        )
        .ui(ui, |ui| {
            ui.set_min_width(198.);
            ScrollArea::vertical()
                .id_salt("command-menu")
                .max_height(menu_height)
                .show(ui, |ui| {
                    self.command_menu(ui, lang, compact, wide, can_edit);
                    if let Some(id) = ui.memory(|m| m.focused())
                        && let Some(item) = ui.ctx().read_response(id)
                        && item.layer_id == ui.layer_id()
                        && item.gained_focus()
                    {
                        item.scroll_to_me(None);
                    }
                });
        });
        // A direct command even at 650x420 / 150%: keep the icon and the
        // accessible name when a long caption would hide the session tools.
        let room = ui.available_width();
        let label_accounts = if compact {
            room >= 445.
        } else if wide {
            room >= 990.
        } else {
            room >= 685.
        };
        if ui
            .add_enabled(can_edit, Icon::New.button(t("Новая сессия", "New session")))
            .clicked()
        {
            self.new_profile();
        }
        self.accounts_button(ui, lang, can_edit, false, label_accounts);
        if !wide {
            self.settings_button(ui, lang, can_edit);
        }
        if !compact {
            self.session_buttons(ui, lang, rail, false);
        } else if self.ws.active_tab().is_some_and(Tab::connected_ssh)
            && ui
                .add(raised("SFTP"))
                .on_hover_text(if self.sidebar && self.files {
                    t("Вернуться в терминал", "Back to terminal")
                } else {
                    t("Показать файлы", "Show files")
                })
                .clicked()
        {
            self.toggle_files();
        }
        if wide {
            ui.separator();
            if classic {
                self.sidebar_buttons(ui, lang, false);
            } else if ui
                .button(t("Поиск сессий     Ctrl+K", "Find sessions     Ctrl+K"))
                .clicked()
            {
                self.sidebar = true;
                self.files = false;
                ui.memory_mut(|m| m.request_focus(egui::Id::new("session-filter")));
            }
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                self.settings_button(ui, lang, can_edit);
                self.security_button(ui, lang, can_edit, false);
            });
        }
    }
    fn accounts_button(
        &mut self,
        ui: &mut Ui,
        lang: Language,
        can_edit: bool,
        menu: bool,
        caption: bool,
    ) {
        let title = lang.text("Учётные записи", "Accounts");
        let button = ui.add_enabled(
            can_edit,
            Icon::Accounts.button(if caption { title } else { "" }),
        );
        ui.ctx()
            .accesskit_node_builder(button.id, |node| node.set_label(title));
        if button.on_hover_text(title).clicked() {
            if menu {
                ui.close();
            }
            self.account_query.clear();
            self.dialog = Some(Dialog::Accounts);
        }
    }
    fn settings_button(&mut self, ui: &mut Ui, lang: Language, can_edit: bool) {
        if ui
            .add_enabled(
                can_edit,
                Icon::Settings.button(lang.text("Настройки", "Settings")),
            )
            .clicked()
        {
            self.dialog = Some(Dialog::settings(&self.ws.snapshot.settings));
        }
    }
    fn security_button(&mut self, ui: &mut Ui, lang: Language, can_edit: bool, in_menu: bool) {
        if ui
            .add_enabled(can_edit, raised(lang.text("Безопасность…", "Security…")))
            .clicked()
        {
            if in_menu {
                ui.close();
            }
            let read_busy = !self.ws.center_read(Workspace::load_security);
            self.dialog = Some(Dialog::Security(crate::forms::SecurityForm {
                read_busy,
                ..Default::default()
            }));
        }
    }
    fn sidebar_buttons(&mut self, ui: &mut Ui, lang: Language, in_menu: bool) {
        let t = |a, b| lang.text(a, b);
        if ui
            .add(Icon::Sessions.button(t("Сессии", "Sessions")))
            .clicked()
        {
            if in_menu {
                ui.close();
            }
            self.sidebar = true;
            self.files = false;
        }
        if ui
            .add(Icon::Sidebar.button(t("Боковая панель", "View sidebar")))
            .clicked()
        {
            if in_menu {
                ui.close();
            }
            self.sidebar = !self.sidebar;
        }
    }
    fn submenu(ui: &mut Ui, title: &str, body: impl FnOnce(&mut Ui)) {
        ui.menu_button(title, |ui| {
            // Finish positioning before the next click. During the first
            // sizing pass the invisible flyout can overlap its parent.
            if ui.is_sizing_pass() {
                ui.ctx().request_discard("position command submenu");
            }
            body(ui);
        });
    }
    fn command_menu(
        &mut self,
        ui: &mut Ui,
        lang: Language,
        compact: bool,
        wide: bool,
        can_edit: bool,
    ) {
        let t = |a, b| lang.text(a, b);
        Self::submenu(ui, t("Профили", "Profiles"), |ui| {
            self.sidebar_buttons(ui, lang, true);
            if ui
                .add_enabled(can_edit, Icon::Import.button(t("Импорт", "Import")))
                .clicked()
            {
                ui.close();
                self.ws.exchange.open(crate::exchange::Direction::Import);
            }
            if ui
                .add_enabled(can_edit, Icon::Export.button(t("Экспорт", "Export")))
                .clicked()
            {
                ui.close();
                self.ws.exchange.open(crate::exchange::Direction::Export);
            }
            self.accounts_button(ui, lang, can_edit, true, true);
        });
        if compact {
            Self::submenu(ui, t("Сеанс", "Session"), |ui| {
                self.session_buttons(ui, lang, false, true);
                self.resource_menu(ui, lang);
            });
            // Keep the command rows contiguous without shrinking their hit targets.
            ui.spacing_mut().item_spacing.y = 0.;
        }
        ui.separator();
        self.connection_menu(ui, lang);
        if !compact {
            self.resource_menu(ui, lang);
        }
        self.file_clip_menu(ui, lang);
        ui.separator();
        self.management_menu(ui, lang, can_edit);
        if !wide {
            self.security_button(ui, lang, can_edit, true);
        }
        ui.separator();
        if ui
            .add_enabled(can_edit, raised(t("Язык: Русский", "Language: English")))
            .clicked()
        {
            ui.close();
            self.set_language();
        }
        if ui.add(raised(t("О приложении", "About"))).clicked() {
            ui.close();
            self.dialog = Some(Dialog::About);
        }
    }
    fn connection_menu(&mut self, ui: &mut Ui, lang: Language) {
        let t = |a, b| lang.text(a, b);
        if ui
            .add_enabled(
                !self.ws.offline
                    && self
                        .ws
                        .profile()
                        .is_some_and(|p| p.protocol == Protocol::Ssh),
                raised(t("SSH: интерактивный вход", "SSH: interactive login")),
            )
            .clicked()
        {
            ui.close();
            self.ws.connect_interactive();
            self.focus_terminal = true;
        }
        if ui
            .add_enabled(
                !self.ws.offline
                    && self
                        .ws
                        .profile()
                        .is_some_and(|p| p.protocol == Protocol::Ssh),
                raised(t("SSH: агент", "SSH: agent")),
            )
            .on_hover_text(t(
                "Один ключ в локальном SSH-агенте. Без проброса и перехода на пароль.",
                "Requires one key in the local SSH agent. No forwarding or password fallback.",
            ))
            .clicked()
        {
            ui.close();
            self.ws.connect_agent();
            self.focus_terminal = true;
        }
        if let Some(target) = self.ws.profile().filter(|p| p.protocol == Protocol::Rdp)
            && ui
                .add_enabled(
                    !self.ws.offline,
                    raised(t("RDP: принять задание печати", "RDP: receive print job")),
                )
                .clicked()
        {
            ui.close();
            self.dialog = Some(Dialog::PrintOnce(target.clone()));
        }
        if let Some(target) = self.ws.profile().filter(|p| p.protocol == Protocol::Rdp)
            && ui
                .add_enabled(
                    !self.ws.offline,
                    raised(t("RDP: проверить звук", "RDP: check sound")),
                )
                .clicked()
        {
            ui.close();
            self.dialog = Some(Dialog::SoundOnce(target.clone()));
        }
        if let Some(target) = self.ws.profile().filter(|p| p.protocol == Protocol::Rdp)
            && ui
                .add_enabled(
                    !self.ws.offline,
                    raised(t("RDP: отправить тестовый сигнал", "RDP: send test tone")),
                )
                .clicked()
        {
            ui.close();
            self.dialog = Some(Dialog::ToneOnce(target.clone()));
        }
        if let Some(target) = self.ws.profile().filter(|p| p.protocol == Protocol::Rdp)
            && ui
                .add_enabled(
                    !self.ws.offline,
                    raised(t("RDP: звук в обе стороны", "RDP: two-way sound check")),
                )
                .clicked()
        {
            ui.close();
            self.dialog = Some(Dialog::DuplexOnce(target.clone()));
        }
        if let Some(target) = self.ws.profile().filter(|p| p.protocol == Protocol::Rdp)
            && ui
                .add_enabled(
                    !self.ws.offline,
                    raised(t("RDP: системный звук", "RDP: system audio")),
                )
                .clicked()
        {
            ui.close();
            if let Some(AudioScan::Idle(discover)) = self
                .audio_scan
                .take_if(|scan| matches!(scan, AudioScan::Idle(_)))
            {
                let (tx, rx) = std::sync::mpsc::sync_channel(1);
                self.audio_scan = Some(AudioScan::Pending(rx));
                // A failed worker disconnects the channel. Never retry or
                // reopen the dialog on completion after cancellation.
                let _ = std::thread::Builder::new()
                    .name("audio-catalog".into())
                    .spawn(move || {
                        let _ = tx.send(discover());
                    });
                ui.ctx().request_repaint();
            }
            // Microphone and playback start unchecked: both need explicit opt-in.
            self.dialog = Some(Dialog::AudioOnce {
                profile: target.clone(),
                selected: [self.audio_scan.is_none().then_some(0); 2],
                playback: false,
                capture: false,
            });
        }
        if let Some(target) = self.ws.profile().filter(|p| p.protocol == Protocol::Rdp)
            && ui
                .add_enabled(
                    !self.ws.offline,
                    raised(t("RDP: периферия…", "RDP: peripherals…")),
                )
                .clicked()
        {
            ui.close();
            let profile = target.clone();
            self.ws.refresh_peripheral_offers();
            self.dialog = Some(Dialog::Peripheral {
                profile,
                selected: None,
            });
        }
        if let Some(scan) = self.provider.as_ref().and_then(|host| host.card_catalog())
            && let Some(target) = self.ws.profile().filter(|p| p.protocol == Protocol::Rdp)
            && ui
                .add_enabled(
                    self.ws.ready && !self.ws.offline && self.ws.challenges.is_empty(),
                    raised(t("RDP: смарт-карты Windows…", "RDP: Windows smart cards…")),
                )
                .clicked()
        {
            ui.close();
            self.dialog = Some(Dialog::WindowsCard(Box::new(card::Choice::new(
                target.clone(),
                self.ws.book_epoch,
                scan,
            ))));
        }
        if let Some(target) = self.ws.profile().filter(|p| p.protocol == Protocol::Rdp)
            && ui
                .add_enabled(
                    !self.ws.offline,
                    raised(t("RDP: проверить считыватель", "RDP: check reader")),
                )
                .clicked()
        {
            ui.close();
            self.dialog = Some(Dialog::ReaderOnce(target.clone()));
        }
        if let Some(target) = self.ws.profile().filter(|p| p.protocol == Protocol::Rdp)
            && ui
                .add_enabled(
                    !self.ws.offline,
                    raised(t(
                        "RDP: без диска и обмена текстом",
                        "RDP: no drive or text sharing",
                    )),
                )
                .clicked()
        {
            ui.close();
            self.dialog = Some(Dialog::RdpRestricted(target.clone()));
        }
    }
    fn management_menu(&mut self, ui: &mut Ui, lang: Language, can_edit: bool) {
        let t = |a, b| lang.text(a, b);
        if ui
            .add_enabled(can_edit, raised(t("Ключи…", "Keys…")))
            .clicked()
        {
            ui.close();
            self.dialog = Some(Dialog::Keys(crate::forms::KeysForm::default()));
        }
        if ui
            .add_enabled(can_edit, raised(t("Сертификаты RDP…", "RDP certificates…")))
            .on_hover_text(t(
                "Список закреплённых сертификатов серверов RDP и отзыв закрепления",
                "Pinned RDP server certificates and revocation",
            ))
            .clicked()
            && self.ws.pins_load()
        {
            ui.close();
            self.dialog = Some(Dialog::Trust(crate::forms::TrustForm::default()));
        }
        if ui
            .add_enabled(can_edit, raised(t("Отпечатки SSH…", "SSH fingerprints…")))
            .clicked()
            && self.ws.ssh_pins_load()
        {
            ui.close();
            self.dialog = Some(Dialog::Trust(crate::forms::TrustForm {
                ssh: true,
                ..Default::default()
            }));
        }
        if ui
            .add_enabled(can_edit, raised(t("Черновики…", "Drafts…")))
            .clicked()
            && self.ws.load_drafts()
        {
            ui.close();
            self.dialog = Some(Dialog::Drafts);
        }
    }
    fn session_buttons(&mut self, ui: &mut Ui, lang: Language, rail: bool, in_menu: bool) {
        let t = |a, b| lang.text(a, b);
        if !rail
            && ui
                .add_enabled(!self.ws.offline, raised(t("▣ Терминал", "▣ Terminal")))
                .on_hover_text("Ctrl+Shift+T")
                .clicked()
        {
            if in_menu {
                ui.close();
            }
            self.ws.local();
            self.focus_terminal = true;
        }
        if ui
            .add_enabled(
                !self.ws.offline && self.ws.profile().is_some(),
                raised(t("▷ Подключить", "▷ Connect")),
            )
            .on_disabled_hover_text(t(
                "Выберите сохранённую сессию SSH, Telnet или RDP.",
                "Select a saved SSH, Telnet, or RDP session.",
            ))
            .clicked()
        {
            if in_menu {
                ui.close();
            }
            self.connect_selected();
        }
        if !rail
            && self.ws.active_tab().is_some_and(Tab::connected_ssh)
            && ui.add(raised("SFTP")).clicked()
        {
            if in_menu {
                ui.close();
            }
            self.toggle_files();
        }
    }
    fn new_profile(&mut self) {
        self.dialog = Some(Dialog::Profile(ProfileForm::new(None, self.folder.clone())));
    }
    fn inline_tools(&self) -> bool {
        self.narrow
            && self.ws.active_tab().is_some_and(|tab| {
                tab.stage == Stage::Connected
                    && matches!(tab.content, crate::state::Content::Terminal(_))
                    && self
                        .ws
                        .group(tab.id)
                        .is_some_and(|group| group.panes.len() == 1)
            })
    }
    fn tabs(&mut self, ui: &mut Ui, settings: &Settings, p: Palette) {
        let lang = settings.language;
        let mut close = None;
        let inline = self.inline_tools();
        panel(ui, p.bg, p.border, if inline { 1 } else { 3 }, |ui| {
            ScrollArea::horizontal().id_salt("tabs").show(ui, |ui| {
                ui.horizontal(|ui| {
                    if inline && let Some(id) = self.ws.active {
                        self.pane_commands(ui, id, settings, !ui.is_enabled());
                        ui.separator();
                    }
                    if tab_button(
                        ui,
                        lang.text("⌂ Главная", "⌂ Home"),
                        self.ws.active.is_none(),
                        self.ws.snapshot.settings.theme,
                    )
                    .clicked()
                    {
                        self.ws.set_active(None);
                    }
                    let selected_group = self
                        .ws
                        .active
                        .and_then(|id| self.ws.group(id))
                        .map(|g| g.id);
                    let mut focus = None;
                    for group in &self.ws.groups {
                        let Some(tab) = self.ws.tab(group.panes[0]) else {
                            continue;
                        };
                        ui.push_id(group.id, |ui| {
                            if tab_button(
                                ui,
                                Self::title(tab, lang),
                                selected_group == Some(group.id),
                                self.ws.snapshot.settings.theme,
                            )
                            .on_hover_text(format!(
                                "{} · {}",
                                Self::title(tab, lang),
                                stage_name(lang, tab.stage)
                            ))
                            .clicked()
                            {
                                focus = Some(group.focus);
                            }
                            if ui
                                .small_button("×")
                                .on_hover_text(
                                    lang.text(
                                        "Закрыть вкладку и её панели",
                                        "Close tab and its panes",
                                    ),
                                )
                                .clicked()
                            {
                                close = Some(group.id);
                            }
                        });
                    }
                    if let Some(id) = focus {
                        self.ws.focus(id);
                    }
                    if ui
                        .add_enabled(!self.ws.offline, Button::new("+"))
                        .on_hover_text(lang.text("Локальный терминал", "Local terminal"))
                        .clicked()
                    {
                        self.ws.local();
                    }
                })
            });
        });
        if let Some(id) = close {
            self.ws.close_group(id);
            self.link_sizes
                .retain(|pane, _| self.ws.tab(*pane).is_some());
        }
    }
    fn terminal(
        &mut self,
        ui: &mut Ui,
        id: PaneId,
        s: &Settings,
        blocked: bool,
        active: bool,
    ) -> bool {
        let Some(tab) = self.ws.tab(id) else {
            return false;
        };
        if matches!(tab.content, crate::state::Content::Empty) {
            self.restored_pane(ui, id, s, blocked);
            return false;
        }
        // Use the endpoint approved at connect time, not the editable book.
        let destination = tab.connected_ssh().then(|| {
            let group = self.ws.group(id);
            // Split headers number cells in display order. IDs also count non-pane
            // requests, and the remaining cells move when a pane closes.
            let pane = group
                .filter(|g| g.split != crate::state::Split::One)
                .and_then(|g| g.panes.iter().position(|&p| p == id))
                .map_or_else(
                    || format!("#{id}"),
                    |i| format!("{} {}", s.language.text("Панель", "Pane"), i + 1),
                );
            let Some(p) = group.and_then(|g| g.target.as_ref()) else {
                return format!("{pane} · {}", tab.title);
            };
            let host = &p.host;
            let port = p.port;
            // Keep the port inside the 160-character preview for long DNS names.
            if host.len() > 120 {
                let label = s.language.text("порт", "port");
                format!("{pane} · {label} {port} · {host} · {}", tab.title)
            } else if host.contains(':') && !host.starts_with('[') {
                format!("{pane} · [{host}]:{port} · {}", tab.title)
            } else {
                format!("{pane} · {host}:{port} · {}", tab.title)
            }
        });
        let inline = self.inline_tools();
        let Some(tab) = self.ws.tab_mut(id) else {
            return false;
        };
        let connected = tab.stage == Stage::Connected;
        if !connected {
            ui.horizontal_wrapped(|ui| {
                ui.strong(stage_name(s.language, tab.stage));
                if !tab.message.is_empty() {
                    if tab.stage == Stage::Failed {
                        crate::forms::warning(ui, &tab.message);
                    } else {
                        ui.label(&tab.message);
                    }
                }
            });
            ui.separator();
        }
        let style_menu = connected && active && !inline;
        if style_menu {
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 4.0;
                ui.menu_button("Aa", |ui| session_style_menu(ui, tab, s.language));
            });
        }
        let appearance = tab.terminal_appearance(s);
        let ssh = destination
            .as_deref()
            .map(|destination| crate::terminal::SshInput {
                language: s.language,
                destination,
                confirm_all_pastes: s.confirm_all_ssh_pastes,
            });
        let focus = self.focus_terminal && connected && !blocked && active;
        if focus {
            self.focus_terminal = false;
        }
        let action = ui
            .push_id(id, |ui| {
                tab.term_mut().expect("terminal pane").show(
                    ui,
                    session_palette(appearance.theme),
                    appearance,
                    ssh,
                    active && connected && !blocked,
                    focus,
                )
            })
            .inner;
        if active {
            self.ws.geometry = action.geometry;
        }
        if connected
            && self.link_sizes.get(&id) != Some(&action.geometry)
            && self.ws.send(Command::Resize {
                pane: id,
                cols: action.geometry.0,
                rows: action.geometry.1,
            })
        {
            self.link_sizes.insert(id, action.geometry);
        }
        if active && connected && !blocked && !action.input.is_empty() {
            self.ws.send(Command::Input {
                pane: id,
                bytes: action.input,
            });
        }
        action.clicked
    }
    /// A restored pane holds no session. It shows what would be opened and offers the
    /// only path to a connection, so a restart never dials a host by itself.
    fn restored_pane(&mut self, ui: &mut Ui, id: PaneId, s: &Settings, blocked: bool) {
        let lang = s.language;
        let t = |a, b| lang.text(a, b);
        let (title, protocol) = match self.ws.tab(id) {
            Some(tab) => (tab.title.clone(), tab.protocol),
            None => (String::new(), None),
        };
        ui.horizontal_wrapped(|ui| {
            ui.strong(t("Панель восстановлена", "Restored pane"));
            if let Some(protocol) = protocol {
                ui.small(crate::forms::protocol_name(protocol));
            }
        });
        if !title.is_empty() {
            ui.label(&title);
        }
        ui.small(t(
            "Сеанс не открыт: подключение начинается только по нажатию.",
            "No session is open: the connection starts only when you click.",
        ));
        ui.separator();
        let enabled = !self.ws.offline && !blocked;
        if ui
            .add_enabled(enabled, Button::new(t("Подключиться", "Connect")))
            .clicked()
        {
            self.ws.focus(id);
            if let Some(profile) = self.ws.connect_pane(id) {
                self.dialog = Some(Dialog::RestoredTelnet { pane: id, profile });
            } else {
                self.focus_terminal = true;
            }
            ui.ctx().request_repaint();
        }
        if protocol == Some(Protocol::Rdp)
            && ui
                .add_enabled(
                    enabled,
                    Button::new(t(
                        "RDP: без диска и обмена текстом",
                        "RDP: no drive or text sharing",
                    )),
                )
                .clicked()
            && let Some(profile) = self.ws.group(id).and_then(|g| g.target.clone())
        {
            self.ws.focus(id);
            self.dialog = Some(Dialog::RestoredRestricted { pane: id, profile });
            ui.ctx().request_repaint();
        }
    }

    fn status(&mut self, ui: &mut Ui, lang: Language, p: Palette) {
        let t = |a, b| lang.text(a, b);
        panel(ui, p.toolbar_bg, p.border, 2, |ui| {
            let mut retry = None;
            if self.ws.snapshot.settings.ssh_metrics
                && let Some(tab) = self
                    .ws
                    .active_tab()
                    .filter(|t| t.protocol == Some(Protocol::Ssh))
                && let Some(state) = &tab.metrics
            {
                use crate::metrics_view as m;
                ui.horizontal(|ui| {
                    let label = if let Some(msg) = m::message(state, lang) {
                        format!("SSH · {msg}")
                    } else {
                        format!(
                            "CPU {}  ·  RAM {}  ·  {} / {}  ·  {} {}",
                            m::cpu(state),
                            m::memory(state, lang),
                            t("Диск", "Disk"),
                            m::disk(state),
                            t("В работе", "Uptime"),
                            m::uptime(state, lang)
                        )
                    };
                    ui.small(label).on_hover_text(m::detail(state, lang));
                    if tab.connected_ssh()
                        && matches!(
                            state,
                            ptsr_model::MetricsState::Timeout
                                | ptsr_model::MetricsState::Unavailable
                                | ptsr_model::MetricsState::Sftp
                        )
                        && ui
                            .small_button(t("Повторить опрос", "Retry metrics"))
                            .clicked()
                    {
                        retry = Some(tab.id);
                    }
                });
            }
            if let Some(pane) = retry
                && self.ws.send(Command::WatchMetrics { pane, enable: true })
                && let Some(tab) = self.ws.tab_mut(pane)
            {
                tab.metrics = Some(ptsr_model::MetricsState::Opening);
            }
            let journal_hint = t(
                "Журнал сеанса: только факты, без содержимого терминала. Отдельный файл в каталоге профиля.",
                "Session journal: facts only, no terminal content. A separate file inside the profile directory.",
            );
            // Place actions first so long names, byte counts and messages cannot
            // push them outside the window or take a second terminal row.
            ui.horizontal(|ui| {
                ui.spacing_mut().interact_size.y = 18.;
                ui.spacing_mut().button_padding = Vec2::new(4., 1.);
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if ui
                        .add_enabled(
                            self.ws.ready && !self.ws.offline,
                            raised(t("Тема", "Theme")),
                        )
                        .clicked()
                    {
                        self.set_theme();
                    }
                    self.editor_switcher(ui, lang);
                    if !self.ws.notice.is_empty() {
                        ui.push_id("status-notice", |ui| {
                            ui.menu_button(t("Сообщение", "Notice"), |ui| {
                                ui.set_width(300.);
                                ScrollArea::vertical()
                                    .max_height(150.)
                                    .id_salt(&self.ws.notice)
                                    .show(ui, |ui| {
                                        ui.add(egui::Label::new(&self.ws.notice).wrap());
                                    });
                            });
                        });
                    }
                    let tab = self.ws.active_tab();
                    if let Some(tab) = tab.filter(|tab| tab.connected_ssh()) {
                        let label = if tab.recording() {
                            t("● журнал", "● journal")
                        } else {
                            t("Журнал", "Journal")
                        };
                        let open = ui
                            .push_id(("journal", tab.id, tab.ssh_generation), |ui| {
                                ui.small_button(label).on_hover_text(journal_hint).clicked()
                            })
                            .inner;
                        if open {
                            self.dialog = Some(Dialog::Journal {
                                pane: tab.id,
                                generation: tab.ssh_generation,
                                consent: false,
                            });
                        }
                    }
                    ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                        let host = self.provider.as_deref_mut().filter(|_| {
                            self.ws.ready
                                && !self.ws.offline
                                && self.dialog.is_none()
                                && self.ws.challenges.is_empty()
                        });
                        Self::session_status(ui, lang, tab, self.ws.ready, &self.ws.notice, host);
                    });
                });
            });
        });
    }
    fn session_status(
        ui: &mut Ui,
        lang: Language,
        tab: Option<&Tab>,
        ready: bool,
        notice: &str,
        host: Option<&mut (dyn crate::ProviderPanel + 'static)>,
    ) {
        let t = |a, b| lang.text(a, b);
        let tip = t(
            "Локальные счётчики байтов этой панели терминала: вывод получен от сервера, ввод отправлен в канал SSH. Без SFTP и туннелей; это не скорость сети и не нагрузка сервера.",
            "Local byte counters of this terminal pane: output received from the server, input handed to the SSH channel. Excludes SFTP and tunnels; not network speed or server load.",
        );
        let mut title = if ready {
            "PTSR"
        } else {
            t("Ожидание данных…", "Waiting for profiles…")
        };
        if let Some(tab) = tab {
            title = Self::title(tab, lang);
            let stage = stage_name(lang, tab.stage);
            let counters = if tab.connected_ssh()
                && let crate::state::Content::Terminal(term) = &tab.content
            {
                Some(format!(
                    "{}: {} {} · {}: {} {}",
                    t("Вывод", "Output"),
                    term.received_bytes,
                    t("Б", "B"),
                    t("Ввод", "Input"),
                    term.sent_bytes,
                    t("Б", "B")
                ))
            } else {
                None
            };

            let generation = tab.connection_generation();
            ui.push_id(("session-info", tab.id, generation), |ui| {
                let label = if ui.available_width() < 180. && tab.stage == Stage::Authenticating {
                    t("Вход…", "Login…")
                } else {
                    stage
                };
                let connected = tab.stage == Stage::Connected;
                let config = egui::containers::menu::MenuConfig::default()
                    .close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside);
                egui::containers::menu::MenuButton::new(label)
                    .config(config)
                    .ui(ui, |ui| {
                        let screen = ui.ctx().content_rect();
                        ui.set_width((screen.width() - 40.).clamp(140., 300.));
                        // Reserve review space up front: a bottom-anchored menu must
                        // not grow past the viewport when the explanation opens.
                        let height =
                            (screen.height() - 80.).clamp(72., if connected { 260. } else { 150. });
                        ScrollArea::vertical()
                            .max_height(height)
                            .min_scrolled_height(if connected { height } else { 72. })
                            .auto_shrink([false, !connected])
                            .show(ui, |ui| {
                                ui.strong(stage);
                                if let Some(text) = &counters {
                                    ui.add(egui::Label::new(text).wrap()).on_hover_text(tip);
                                }
                                ui.add(egui::Label::new(title).wrap());
                                if host.as_ref().is_some_and(|p| p.rdp_only())
                                    && tab.protocol != Some(Protocol::Rdp)
                                {
                                    return;
                                }
                                if let crate::state::Content::Desktop(view) = &tab.content
                                    && let Some(control) = &view.card
                                {
                                    card::status(ui, lang, control);
                                    return;
                                }
                                let offered = connected
                                    && ui.is_enabled()
                                    && matches!(tab.protocol, Some(Protocol::Rdp | Protocol::Ssh))
                                    && host.is_some_and(|panel| {
                                        panel.show(
                                            ui,
                                            lang,
                                            crate::ProviderTarget::Session {
                                                pane: tab.id,
                                                generation,
                                            },
                                        )
                                    });
                                if connected && !offered && tab.protocol == Some(Protocol::Ssh) {
                                    crate::d7_actions::Action::SignDocument.show(ui, lang, false);
                                }
                            });
                    });
            });
            if let Some(text) = counters
                && ui.available_width() > 480.
            {
                ui.small(text).on_hover_text(tip);
            }
        }
        let preview = if notice.is_empty() { title } else { notice };
        if ui.available_width() > 18. {
            ui.add(egui::Label::new(preview).truncate())
                .on_hover_text(preview);
        }
    }
    fn editor_switcher(&mut self, ui: &mut Ui, lang: Language) {
        let t = |a, b| lang.text(a, b);
        let label = t("Редактор", "Editor");
        let mut restore = None;
        match self.ws.editors.as_slice() {
            [] => return,
            [ed] => {
                if ed.hidden || !ui.ctx().embed_viewports() {
                    ui.push_id(("resume", ed.pane, ed.doc), |ui| {
                        if ui
                            .button(label)
                            .on_hover_text(format!(
                                "{} · {}",
                                t("Вернуться в редактор SFTP", "Resume SFTP editor"),
                                ed.path
                            ))
                            .clicked()
                        {
                            restore = Some((ed.pane, ed.doc));
                        }
                    });
                }
            }
            editors => {
                ui.push_id("editor-switcher", |ui| {
                    ui.menu_button(format!("{} ({})", label, editors.len()), |ui| {
                        ui.set_width(300.);
                        ScrollArea::vertical().max_height(150.).show(ui, |ui| {
                            for ed in editors {
                                ui.push_id((ed.pane, ed.doc), |ui| {
                                    let caption = format!("{} · {}", ed.pane, ed.path);
                                    if ui
                                        .add(Button::new(caption).truncate())
                                        .on_hover_text(&ed.path)
                                        .clicked()
                                    {
                                        restore = Some((ed.pane, ed.doc));
                                        ui.close();
                                    }
                                });
                            }
                        });
                    });
                });
            }
        }
        if let Some(key) = restore
            && let Some(ed) = self
                .ws
                .editors
                .iter_mut()
                .find(|ed| (ed.pane, ed.doc) == key)
        {
            ed.bring_back();
            self.focus_terminal = false;
        }
    }
}
impl Drop for PtsrApp {
    fn drop(&mut self) {
        while let Some(pane) = self.ws.tabs.last().map(|tab| tab.id) {
            self.ws.close(pane);
        }
    }
}

impl eframe::App for PtsrApp {
    #[cfg(windows)]
    fn raw_input_hook(&mut self, ctx: &egui::Context, input: &mut egui::RawInput) {
        crate::explorer::release_after_drag(ctx, input);
    }
    fn ui(&mut self, ui: &mut Ui, _frame: &mut eframe::Frame) {
        self.show(ui);
    }
}
fn tab_button(ui: &mut Ui, label: &str, active: bool, theme: Theme) -> egui::Response {
    let p = theme.palette();
    // Leave the outline to egui for hover and focus; the underline tracks selection.
    let button = Button::new(label)
        .selected(active)
        .fill(rgb(if active { p.tab_active } else { p.tab_inactive }))
        .min_size([65.0, 23.0].into())
        .corner_radius(CornerRadius {
            nw: 5,
            ne: 5,
            sw: 0,
            se: 0,
        });
    // Do not let a long name bury the close action or the next tab.
    let response = ui
        .scope(|ui| {
            ui.set_max_width(160.);
            ui.add(button.truncate())
        })
        .inner;
    relief::bevel(ui, &response);
    if active {
        let rect = response.rect.shrink(3.0);
        ui.painter().line_segment(
            [rect.left_bottom(), rect.right_bottom()],
            Stroke::new(2.0, rgb(p.accent)),
        );
    }
    response
}
/// Per-session theme: terminal colours follow the pane, so one session can be
/// dark on a light application without changing the saved settings.
fn session_palette(theme: ptsr_terminal::style::Theme) -> Palette {
    use ptsr_terminal::style::Theme as T;
    match theme {
        T::Light => ptsr_model::palette::LIGHT,
        T::Dark => ptsr_model::palette::DARK,
        T::BlackGreen => ptsr_model::palette::BLACK_GREEN,
        T::ClassicBlack => Palette {
            panel: 0,
            text: 0xeeeeee,
            ..ptsr_model::palette::DARK
        },
    }
}

/// Per-pane actions and style overrides. Never edits the saved settings.
fn session_style_menu(ui: &mut Ui, tab: &mut Tab, l: Language) {
    use ptsr_terminal::style::{CursorBlink, CursorShape, FONT_SIZES, Theme as T};
    if tab.connected_ssh() {
        let id = (tab.id, tab.ssh_generation);
        if let Some(term) = tab.term_mut() {
            let copy = ui
                .push_id(id, |ui| {
                    ui.add_enabled(
                        term.mouse.can_copy(term),
                        egui::Button::new(l.text("Копировать", "Copy")),
                    )
                })
                .inner;
            if copy.clicked()
                && let Some(text) = term.mouse.selection_text(term)
            {
                ui.ctx().copy_text(text);
                ui.close();
            }
            ui.separator();
        }
    }
    let appearance = tab.style.resolved();
    ui.label(l.text("Размер шрифта", "Font size"));
    ui.horizontal(|ui| {
        for size in FONT_SIZES {
            if ui
                .selectable_label(appearance.font_size == size, size.to_string())
                .clicked()
            {
                let _ = tab.style.set_font_size(size);
                ui.close();
            }
        }
    });
    ui.separator();
    ui.label(l.text("Курсор", "Cursor"));
    for (shape, ru, en) in [
        (CursorShape::Block, "Блок", "Block"),
        (CursorShape::Beam, "Луч", "Beam"),
        (CursorShape::Underline, "Подчёркивание", "Underline"),
    ] {
        if ui
            .selectable_label(appearance.cursor == shape, l.text(ru, en))
            .clicked()
        {
            tab.style.set_cursor(shape);
            ui.close();
        }
    }
    ui.separator();
    ui.label(l.text("Мигание", "Blink"));
    for (blink, ru, en) in [
        (CursorBlink::On, "Включено", "On"),
        (CursorBlink::Off, "Выключено", "Off"),
    ] {
        if ui
            .selectable_label(appearance.blink == blink, l.text(ru, en))
            .clicked()
        {
            tab.style.set_blink(blink);
            ui.close();
        }
    }
    ui.separator();
    ui.label(l.text("Тема сессии", "Session theme"));
    let pinned = tab.style.theme_override();
    if ui
        .selectable_label(pinned.is_none(), l.text("Как в приложении", "Follow app"))
        .clicked()
    {
        tab.style.follow_theme();
        ui.close();
    }
    for (theme, ru, en) in [
        (T::ClassicBlack, "Классическая (чёрная)", "Classic black"),
        (T::Light, "Светлая", "Light"),
        (T::Dark, "Тёмная", "Dark"),
        (T::BlackGreen, "Чёрно-зелёная", "Black-green"),
    ] {
        if ui
            .selectable_label(pinned == Some(theme), l.text(ru, en))
            .clicked()
        {
            tab.style.set_theme(theme);
            ui.close();
        }
    }
}

fn panel<R>(ui: &mut Ui, fill: u32, border: u32, pad: i8, add: impl FnOnce(&mut Ui) -> R) -> R {
    Frame::new()
        .fill(rgb(fill))
        .stroke(Stroke::new(1.0, rgb(border)))
        .inner_margin(pad)
        .show(ui, |ui| {
            ui.set_min_width(ui.available_width());
            add(ui)
        })
        .inner
}
/// Apply display-wide appearance before layout. The zoom is absolute and set
/// only when it differs, so it cannot compound across frames. Fonts and zoom do
/// not touch transport state, so a live terminal keeps its connection, ANSI
/// palette and saved `font_size`.
fn appearance(ctx: &egui::Context, settings: &Settings) {
    crate::ui_fonts::apply(ctx, settings.ui_font_weight);
    let zoom = f32::from(settings.ui_scale_percent) / 100.0;
    if (ctx.zoom_factor() - zoom).abs() > 1e-4 {
        ctx.set_zoom_factor(zoom);
    }
}
fn visual(theme: Theme, p: Palette) -> egui::Style {
    let mut v = if theme == Theme::Light {
        egui::Visuals::light()
    } else {
        egui::Visuals::dark()
    };
    v.override_text_color = Some(rgb(p.text));
    v.weak_text_color = Some(rgb(p.muted));
    v.panel_fill = rgb(p.panel);
    v.window_fill = rgb(p.panel);
    v.extreme_bg_color = rgb(p.panel);
    v.faint_bg_color = rgb(p.bg);
    v.window_stroke = Stroke::new(1.0, rgb(p.border));
    v.selection.bg_fill = rgb(p.accent).gamma_multiply(0.25);
    v.selection.stroke = Stroke::new(1.0, rgb(p.accent));
    v.widgets.noninteractive.bg_stroke = Stroke::new(1.0, rgb(p.border));
    for (widget, color) in [
        (
            &mut v.widgets.inactive,
            match theme {
                Theme::Light => 0xe9edf1,
                Theme::Dark => 0x293748,
                Theme::BlackGreen => 0x0c190f,
            },
        ),
        (&mut v.widgets.hovered, p.hover),
        (&mut v.widgets.active, p.tab_active),
        (&mut v.widgets.open, p.tab_active),
    ] {
        widget.corner_radius = CornerRadius::same(3);
        widget.bg_fill = rgb(color);
        widget.weak_bg_fill = rgb(color);
        widget.fg_stroke = Stroke::new(1.0, rgb(p.text));
    }
    // Keep decorative separators subdued, but make interactive edges distinct.
    let (edge, focus) = match theme {
        Theme::Light => (0x808080, 0x002754),
        Theme::Dark => (0x8798ab, 0xe6edf5),
        Theme::BlackGreen => (p.border, 0xc0ffd2),
    };
    v.widgets.inactive.bg_stroke = Stroke::new(1.0, rgb(edge));
    v.widgets.hovered.bg_stroke = Stroke::new(1.0, rgb(p.accent));
    v.widgets.active.bg_stroke = Stroke::new(2.0, rgb(focus));
    v.widgets.open.bg_stroke = v.widgets.active.bg_stroke;
    v.error_fg_color = crate::forms::warning_color(v.dark_mode);
    let mut style = egui::Style {
        visuals: v,
        ..Default::default()
    };
    style.spacing.item_spacing = Vec2::new(4.0, 2.0);
    style.spacing.interact_size.y = 22.0;
    style
}

#[cfg(test)]
mod contrast_tests;
#[cfg(test)]
mod icon_tests;
#[cfg(test)]
mod nla_tests;
#[cfg(test)]
mod p7_display;
#[cfg(test)]
mod rdp_pins_tests;
#[cfg(test)]
mod rdp_tests;
#[cfg(test)]
mod splitter_tests;
#[cfg(test)]
mod system_audio_tests;
#[cfg(test)]
mod tests;
