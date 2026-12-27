//! State and lifecycle owned by a single pane.
use super::*;
pub(crate) struct Tab {
    pub id: PaneId,
    pub title: String,
    pub protocol: Option<Protocol>,
    pub stage: Stage,
    pub message: String,
    pub content: Content,
    pub sftp: Sftp,
    pub mux: mux::Panel,
    pub metrics: Option<ptsr_model::MetricsState>,
    /// Per-pane transport epoch. Despite the historical name, RDP also reuses
    /// panes. The protocol is fixed for the lifetime of a pane.
    pub ssh_generation: u64,
    /// Content-free session journal; `Some` only after explicit consent.
    pub journal: Option<ptsr_model::SessionJournal>,
    /// This pane's terminal appearance: the saved settings as a base plus the
    /// deviations the user set for this session only.
    pub style: ptsr_terminal::style::SessionStyle,
    pub(super) interactive: Option<interactive::Login>,
}

/// Saved settings are the base appearance of every new session. A value the
/// interface no longer offers is replaced by the default size, never clamped,
/// so a session never renders a font the user cannot choose.
pub(super) fn base_appearance(settings: &Settings) -> ptsr_terminal::style::Appearance {
    use ptsr_terminal::style::{Appearance, FONT_SIZES, Theme};
    let theme = match settings.theme {
        ptsr_model::Theme::Light => Theme::Light,
        ptsr_model::Theme::Dark => Theme::Dark,
        ptsr_model::Theme::BlackGreen => Theme::BlackGreen,
    };
    let font_size = if FONT_SIZES.contains(&settings.font_size) {
        settings.font_size
    } else {
        Appearance::default().font_size
    };
    Appearance {
        font_size,
        theme,
        copy_on_select: settings.copy_on_select,
        ..Appearance::default()
    }
}

pub(crate) enum Content {
    Terminal(Box<crate::vt::Terminal>),
    Desktop(Box<crate::rdp_view::Desktop>),
    /// A pane restored from a saved layout: it holds no session and renders a
    /// placeholder plus an explicit Connect button until the user asks for one.
    Empty,
}

impl Tab {
    pub(crate) fn connection_generation(&self) -> u64 {
        self.ssh_generation
    }

    pub(super) fn retire_transport(&mut self) {
        self.ssh_generation = self.ssh_generation.wrapping_add(1);
    }

    /// The appearance a new or restored pane starts from. Restored panes hold no
    /// session, so they take the current settings as their base.
    pub(super) fn new_style(settings: &Settings) -> ptsr_terminal::style::SessionStyle {
        ptsr_terminal::style::SessionStyle::new(base_appearance(settings))
    }
    /// Resolve live defaults without modifying this pane's original style or its PTY.
    pub(crate) fn terminal_appearance(
        &self,
        settings: &Settings,
    ) -> ptsr_terminal::style::Appearance {
        let mut appearance = self.style.resolved_with_copy(settings.copy_on_select);
        appearance.theme = self
            .style
            .theme_override()
            .unwrap_or_else(|| base_appearance(settings).theme);
        appearance
    }
    pub fn term_mut(&mut self) -> Option<&mut crate::vt::Terminal> {
        match &mut self.content {
            Content::Terminal(term) => Some(term),
            Content::Desktop(_) | Content::Empty => None,
        }
    }
    pub fn is_searching(&self) -> bool {
        matches!(&self.content, Content::Terminal(term) if term.find.is_some())
    }

    pub fn recording(&self) -> bool {
        self.journal
            .as_ref()
            .is_some_and(ptsr_model::SessionJournal::is_open)
    }
    /// Starts a content-free journal for this pane.
    ///
    /// A file is created only when the user consented and `limit_entries` is
    /// non-zero; otherwise `Open(None)` leaves the pane without a journal.
    /// Returns `Ok(false)` when the pane is already recording.
    pub fn start_journal(
        &mut self,
        path: &std::path::Path,
        consent: bool,
        limit_entries: usize,
    ) -> std::io::Result<bool> {
        if self.recording() {
            return Ok(false);
        }
        self.journal = ptsr_model::SessionJournal::open(path, consent, limit_entries)?;
        Ok(self.journal.is_some())
    }

    /// Closes the journal, if any, with a normalized reason.
    pub fn stop_journal(&mut self, reason: &str) {
        if let Some(journal) = self.journal.as_mut() {
            journal.stop(reason);
            self.journal = None;
        }
    }

    pub fn connected_ssh(&self) -> bool {
        self.stage == Stage::Connected && self.protocol == Some(Protocol::Ssh)
    }
    pub fn can_authenticate(&self) -> bool {
        matches!(self.protocol, Some(Protocol::Ssh | Protocol::Rdp))
            && matches!(self.stage, Stage::Connecting | Stage::Authenticating)
    }
    pub fn ended(&self) -> bool {
        matches!(self.stage, Stage::Closed | Stage::Failed)
    }

    pub(super) fn reset_finished_desktop(&mut self) {
        if let Content::Desktop(view) = &mut self.content {
            // Keep only the release barrier, never the old session's capture.
            let holds = view.key_holds();
            view.reset_after_session();
            view.suppress_foreign_holds(&holds);
        }
    }
}
