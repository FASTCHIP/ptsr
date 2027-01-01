//! Apply backend events to the workspace; never implicitly open a new session.
use super::*;
impl Workspace {
    pub fn event(&mut self, event: Event) {
        match event {
            Event::Mux { pane, epoch, reply } => self.mux_event(pane, epoch, reply),
            Event::Editor { pane, doc, reply } => {
                if let Some(ed) = self
                    .editors
                    .iter_mut()
                    .find(|e| e.pane == pane && e.doc == doc)
                {
                    ed.receive(reply, self.snapshot.settings.language);
                }
            }
            Event::Interchange(result) => self.exchange.receive(result),
            Event::PeripheralOffers { offers, .. } => {
                let offers = offers.for_desktop();
                for tab in &self.tabs {
                    if let Content::Desktop(view) = &tab.content
                        && let Some(device) = &view.device
                        && !offers.offers(device.descriptor())
                    {
                        device.withdraw(offers.support(device.kind()).missing_refusal());
                    }
                }
                self.peripheral_offers = offers;
            }
            Event::Layout(text) => {
                if !self.restored {
                    if !text.is_empty() && layout::decode(&text).is_none() {
                        self.restored = true;
                        self.notice = self
                            .snapshot
                            .settings
                            .language
                            .text(
                                "Неизвестный формат раскладки. Автосохранение раскладки отключено.",
                                "Unknown layout format. Layout autosave is disabled.",
                            )
                            .into();
                        return;
                    }
                    self.layout_ready = true;
                    self.layout_saved.clone_from(&text);
                    self.restore_layout(&text);
                }
            }
            Event::LayoutSaved(saved) => {
                // The controller replies in order. Never clear a newer edit here.
                if let Some(record) = self.layout_pending.take().filter(|_| saved) {
                    self.layout_saved = record;
                }
            }
            // Never install a proposed rule list before the store replies.
            Event::Forwards(text) => {
                self.forwards_pending = false;
                self.forwards = SavedForwards::load(&text);
            }
            Event::ForwardsUnavailable => {
                self.forwards_pending = false;
                self.forwards = SavedForwards::unavailable();
            }
            // The saved key descriptions arrive once at startup, empty included.
            Event::Keys(text) => self.keys = SavedKeys::load(text.as_deref()),
            Event::SecurityOverview { request, overview } => {
                if matches!(self.security, SecurityState::Loading(id) if id == request) {
                    self.security = overview.map_or(SecurityState::Unavailable, |data| {
                        // Freeze the book behind the counts, not a later selection at Confirm.
                        let targets: Vec<_> = self.snapshot.sharing_rdp_text().cloned().collect();
                        let stale = data.to_remote
                            != targets
                                .iter()
                                .filter(|p| p.rdp_options.clipboard.to_remote)
                                .count()
                            || data.to_local
                                != targets
                                    .iter()
                                    .filter(|p| p.rdp_options.clipboard.to_local)
                                    .count();
                        SecurityState::Ready {
                            data,
                            targets,
                            confirming: None,
                            stale,
                        }
                    });
                }
            }
            Event::RdpDrivesRevoked { request, saved } => {
                if matches!(self.security, SecurityState::Saving(id) if id == request) {
                    self.security = if saved {
                        SecurityState::Revoked(SecurityChange::Drives)
                    } else {
                        SecurityState::Refused
                    };
                }
            }
            Event::RdpTextRevoked { request, saved } => {
                if matches!(self.security, SecurityState::Saving(id) if id == request) {
                    self.security = if saved {
                        SecurityState::Revoked(SecurityChange::Text)
                    } else {
                        SecurityState::Refused
                    };
                }
            }
            Event::Drafts(rows) => {
                self.drafts = rows.map_or(DraftList::Unavailable, DraftList::Ready);
            }
            Event::DraftRecovered(saved) => {
                let lang = self.snapshot.settings.language;
                self.notice = if saved {
                    lang.text(
                        "Черновик сохранён в новом файле.",
                        "Draft saved to a new file.",
                    )
                } else {
                    lang.text(
                        "Черновик не сохранён. Проверьте копию и выберите новое имя файла.",
                        "Draft not saved. Check the copy and choose a new file name.",
                    )
                }
                .into();
            }
            // Pinned certificates arrive when the security window asks and again
            // after every revoke attempt, so the list is always the store's own.
            Event::SshPins { rows, revoked } => {
                self.ssh_pins_pending = false;
                self.ssh_pins = PinnedCerts::ssh(rows);
                self.ssh_revoked = revoked;
            }
            Event::RdpPinsTooLarge => {
                self.pins_pending = false;
                self.pins = PinnedCerts::oversized();
            }
            Event::RdpPins(text) => {
                self.pins_pending = false;
                self.pins = PinnedCerts::load(text.as_deref());
            }
            // The folder grant arrives only as the store's own answer; a write
            // that was refused comes back with the unchanged value and a reason.
            Event::RdpShare {
                request,
                profile,
                root,
                error,
            } => {
                self.share.accept(request, profile, root, error);
            }
            Event::RdpFileShare {
                request,
                profile,
                path,
                error,
            } => {
                if self.share.accept(request, profile, Some(path), error) {
                    self.share.access = Some(ptsr_model::rdp::DriveAccess::SingleFile);
                }
            }
            Event::RdpReadOnlyFolder {
                request,
                profile,
                root,
                error,
            } => {
                if self.share.accept(request, profile, Some(root), error) {
                    self.share.access = Some(ptsr_model::rdp::DriveAccess::ReadOnlyFolder);
                }
            }
            Event::RdpShareUnavailable {
                request,
                profile,
                error,
            } => {
                self.share.unavailable(request, &profile, error);
            }
            Event::Snapshot(snapshot) => {
                self.book_epoch = self.book_epoch.wrapping_add(1);
                // Only seed Home on startup. A later book edit must not roll
                // back newer durations or reorder tabs opened in this run.
                if !self.ready {
                    for (id, ms) in snapshot.recent.iter().rev() {
                        history::push_recent(&mut self.recent, id, DURATION_LIMIT);
                        self.durations.record(id, u128::from(*ms), DURATION_LIMIT);
                    }
                }
                if let SecurityState::Ready {
                    targets,
                    stale,
                    data,
                    ..
                } = &mut self.security
                {
                    *stale |= !snapshot.sharing_rdp_text().eq(targets.iter());
                    // Drive counts don't identify the owners. A profile without
                    // clipboard permission can still be a drive recipient.
                    if data.drives.any() {
                        let rdp = |p: &&ProfileMeta| p.protocol == Protocol::Rdp;
                        let previous = self.snapshot.profiles.iter().filter(rdp);
                        if !snapshot.profiles.iter().filter(rdp).eq(previous) {
                            self.security = SecurityState::Unavailable;
                        }
                    }
                }
                self.snapshot = snapshot;
                self.ready = true;
                // Deleted rows leave the multi-selection; a profile that vanished
                // must never stay in a batch that is about to be saved.
                let ids: std::collections::HashSet<&str> = self
                    .snapshot
                    .profiles
                    .iter()
                    .map(|p| p.id.as_str())
                    .collect();
                self.selection.retain(|id| ids.contains(id));
                self.selected = self.selection.active().map(str::to_owned);
                self.recent.retain(|id| ids.contains(id.as_str()));
                // A live tab may outlast its profile. Never attach its duration
                // to a new profile that happens to reuse the same ID.
                self.sessions
                    .retain(|_, start| ids.contains(start.profile.as_str()));
                self.durations.retain(|id| ids.contains(id));
            }
            Event::Metrics { pane, state } => {
                if let Some(tab) = self
                    .tab_mut(pane)
                    .filter(|tab| tab.connected_ssh() && tab.metrics.is_some())
                {
                    tab.metrics = Some(state);
                }
            }
            Event::Notice(message) => self.notice = message,
            Event::State {
                pane,
                stage,
                message,
            } => {
                let mut reached_connected = false;
                if matches!(stage, Stage::Connecting | Stage::Closed | Stage::Failed) {
                    self.drive.absent.remove(&pane);
                }
                if stage == Stage::Connecting
                    && self.tab(pane).is_some_and(|t| t.stage == Stage::Connected)
                {
                    self.file_panels.remove(&pane);
                }
                if let Some(tab) = self.tab_mut(pane).filter(|tab| {
                    !tab.ended()
                        && (tab.stage != Stage::Connected
                            // RDP publishes Connecting after the old session exits.
                            // SSH retires its transport via TransferChannelClosed.
                            || (tab.protocol == Some(Protocol::Rdp) && stage == Stage::Connecting)
                            || matches!(stage, Stage::Closed | Stage::Failed | Stage::Connected))
                }) {
                    if stage != Stage::Connected {
                        tab.mux_reset();
                    }
                    // The RDP retry can complete in this same poll, without a
                    // disconnected frame. Retire the old address exactly once.
                    if tab.protocol == Some(Protocol::Rdp)
                        && tab.stage == Stage::Connected
                        && stage == Stage::Connecting
                    {
                        tab.retire_transport();
                    }
                    // The next Connected may be rendered before its RdpScreen arrives.
                    if stage == Stage::Connecting
                        && let Content::Desktop(view) = &mut tab.content
                    {
                        // Initial Connecting may reach this pane after the worker has
                        // already opened its reader. Only retire an earlier login.
                        if matches!(tab.stage, Stage::Connected | Stage::Authenticating) {
                            if let Some(device) = &view.device {
                                device.finish();
                            }
                            if let Some(card) = &view.card {
                                card.stop();
                            }
                        }
                        if tab.stage == Stage::Connected {
                            view.input_audio = None;
                            view.output_audio = None;
                            view.audio_choice = None;
                            view.sound = None;
                            view.tone = None;
                            view.reader_requested = std::sync::Weak::new();
                        }
                        view.detach();
                    }
                    tab.stage = stage;
                    tab.message = message;
                    reached_connected = stage == Stage::Connected;
                    if matches!(stage, Stage::Closed | Stage::Failed)
                        && let Content::Desktop(view) = &tab.content
                        && let Some(device) = &view.device
                    {
                        device.finish();
                    }
                    if tab.ended() || tab.stage == Stage::Connected {
                        tab.clear_interactive_prompt();
                        self.challenges.retain(|c| c.pane() != pane);
                    }
                    if let Some(tab) = self.tab_mut(pane).filter(|tab| tab.ended()) {
                        tab.stop_journal("disconnect");
                        tab.sftp.reset_remote();
                        tab.metrics = Some(ptsr_model::MetricsState::Ended);
                        tab.reset_finished_desktop();
                        self.finish_session(pane);
                    }
                }
                if reached_connected && let Some(session) = self.sessions.get_mut(&pane) {
                    // Timing starts at the first real connection, not at the
                    // request: a refused attempt teaches nothing about a session.
                    session.since.get_or_insert_with(Instant::now);
                }
                if reached_connected {
                    // Saved rules marked for auto-start ride this connection.
                    // The transport runs one local tunnel and one SOCKS proxy
                    // per pane, so the list yields at most one command each.
                    for command in self.forwards.autostart(pane) {
                        self.send(command);
                    }
                }
            }
            Event::Jump {
                pane,
                step,
                gateway,
                target,
                fingerprint,
            } => {
                if self.tab(pane).is_some_and(Tab::can_authenticate)
                    && !self.challenges.iter().any(|c| c.pane() == pane)
                {
                    self.challenges.push_back(Challenge::Jump {
                        pane,
                        step,
                        gateway,
                        target,
                        fingerprint,
                    });
                }
            }
            Event::Trust {
                name_mismatch,
                pane,
                host,
                port,
                fingerprint,
            } => {
                if self.tab(pane).is_some_and(Tab::can_authenticate)
                    && !self
                        .challenges
                        .iter()
                        .any(|c| matches!(c, Challenge::Trust { pane: p, .. } if *p == pane))
                {
                    self.challenges.push_back(Challenge::Trust {
                        name_mismatch,
                        pane,
                        host,
                        port,
                        fingerprint,
                    });
                }
            }
            Event::GatewayTrust {
                pane,
                request,
                host,
                port,
                fingerprint,
                name_mismatch,
            } => {
                if self.tab(pane).is_some_and(|tab| {
                    tab.can_authenticate() && tab.protocol == Some(Protocol::Rdp)
                }) && !self.challenges.iter().any(|c| c.pane() == pane)
                {
                    self.challenges.push_back(Challenge::GatewayTrust {
                        pane,
                        request,
                        host,
                        port,
                        fingerprint,
                        name_mismatch,
                    });
                }
            }
            Event::GatewayPassword {
                pane,
                request,
                label,
            } => {
                if self.tab(pane).is_some_and(|tab| {
                    tab.can_authenticate() && tab.protocol == Some(Protocol::Rdp)
                }) && !self.challenges.iter().any(|c| c.pane() == pane)
                {
                    self.challenges.push_back(Challenge::GatewayPassword {
                        pane,
                        request,
                        label,
                    });
                }
            }
            Event::ConfirmRdpNtlm {
                pane,
                request,
                label,
            } => {
                if self.tab(pane).is_some_and(|tab| {
                    tab.can_authenticate() && tab.protocol == Some(Protocol::Rdp)
                }) && !self.challenges.iter().any(|c| c.pane() == pane)
                {
                    self.challenges.push_back(Challenge::ConfirmRdpNtlm {
                        pane,
                        request,
                        label,
                    });
                }
            }
            Event::GatewayLogin {
                pane,
                request,
                host,
                port,
            } => {
                if self.tab(pane).is_some_and(|tab| {
                    tab.can_authenticate() && tab.protocol == Some(Protocol::Rdp)
                }) && !self.challenges.iter().any(|c| c.pane() == pane)
                {
                    self.challenges.push_back(Challenge::GatewayLogin {
                        pane,
                        request,
                        host,
                        port,
                    });
                }
            }
            Event::Password { pane, label } => {
                if self
                    .tab(pane)
                    .is_some_and(|tab| tab.can_authenticate() && tab.interactive.is_none())
                    && !self.challenges.iter().any(|c| c.pane() == pane)
                {
                    self.challenges
                        .push_back(Challenge::Password { pane, label });
                }
            }
            Event::Interactive {
                pane,
                round,
                title,
                instructions,
                fields,
            } => {
                self.receive_interactive(pane, round, title, instructions, fields);
            }
            Event::RdpScreen { pane, screen } => {
                if !screen.activation_expired()
                    && let Some(tab) = self
                        .tab_mut(pane)
                        .filter(|tab| tab.stage == Stage::Connected)
                    && let Content::Desktop(view) = &mut tab.content
                {
                    view.attach_queued(screen);
                }
            }
            // A refused resize keeps the session alive: report it on the pane
            // without touching `Stage`.
            Event::RdpMessage { pane, message } => {
                if let Some(tab) = self.tab_mut(pane).filter(|tab| !tab.ended()) {
                    tab.message = message;
                }
            }
            Event::RdpTextAccess {
                pane,
                policy,
                ready,
            } => {
                if let Some(tab) = self
                    .tab_mut(pane)
                    .filter(|tab| tab.stage == Stage::Connected)
                    && let Content::Desktop(view) = &mut tab.content
                {
                    view.set_text_access(policy, ready);
                }
            }
            Event::RdpDriveAccess { pane, access } => {
                if let Some(tab) = self
                    .tab_mut(pane)
                    .filter(|tab| tab.stage == Stage::Connected)
                    && let Content::Desktop(view) = &mut tab.content
                    && let Some(screen) = view.screen_id()
                {
                    view.set_drive_access(access);
                    if access.is_none() {
                        // Tabs can also be removed locally, without a Closed event.
                        self.drive
                            .absent
                            .retain(|id, _| self.tabs.iter().any(|tab| tab.id == *id));
                        self.drive.absent.insert(pane, screen);
                    } else {
                        self.drive.absent.remove(&pane);
                    }
                }
            }
            // The drive channel's own verdict, keyed by profile so the grant page
            // can show it without asking the session again.
            Event::RdpDrive {
                profile,
                folder,
                state,
            } => self.drive.record(profile, folder, state),
            // Measured numbers of a live desktop: a later reading replaces an
            // older one, and an absent value never becomes a zero.
            Event::RdpMetrics { pane, reading } => {
                if let Some(tab) = self.tab_mut(pane).filter(|tab| !tab.ended())
                    && let Content::Desktop(view) = &mut tab.content
                {
                    view.measure(reading);
                }
            }
            Event::Bytes { pane, bytes } => {
                if let Some(tab) = self
                    .tab_mut(pane)
                    .filter(|tab| tab.interactive.is_none() || tab.stage == Stage::Connected)
                {
                    let live = !tab.ended();
                    if let Some(journal) = tab.journal.as_mut() {
                        journal.output(bytes.len());
                    }
                    let answer = if let Some(shell) = tab.mux.shell.as_mut() {
                        shell.process(&bytes)
                    } else if let Some(term) = tab.term_mut() {
                        term.process(&bytes)
                    } else {
                        return;
                    };
                    if live && !answer.is_empty() {
                        // A primary VT query must never be redirected to the visible client.
                        let _ = self.tx.send(Command::Input {
                            pane,
                            bytes: answer,
                        });
                    }
                }
            }
            Event::Directory {
                pane,
                request,
                path,
                entries,
            } => {
                let lang = self.snapshot.settings.language;
                if let Some(t) = self
                    .tab_mut(pane)
                    .filter(|t| t.connected_ssh() && t.sftp.waiting_branch(request))
                {
                    t.sftp.finish_branch(request, &path, entries, lang);
                    return;
                }
                if let Some(tab) = self
                    .tab_mut(pane)
                    .filter(|t| t.connected_ssh() && t.sftp.pending == Some(request))
                {
                    tab.sftp.pending = None;
                    tab.sftp.deadline = None;
                    tab.sftp.address.clone_from(&path);
                    tab.sftp.path = path;
                    tab.sftp.listing = Some(request);
                    tab.sftp.entries = entries;
                }
            }
            Event::DirectoryError {
                pane,
                request,
                message,
            } => {
                let lang = self.snapshot.settings.language;
                if let Some(t) = self
                    .tab_mut(pane)
                    .filter(|t| t.connected_ssh() && t.sftp.waiting_branch(request))
                {
                    t.sftp.branch_pending = None;
                    t.sftp.message = if message.is_empty() {
                        lang.text("Папка недоступна.", "Folder unavailable.").into()
                    } else {
                        message
                    };
                    return;
                }
                if let Some(tab) = self
                    .tab_mut(pane)
                    .filter(|t| t.connected_ssh() && t.sftp.pending == Some(request))
                {
                    tab.sftp.pending = None;
                    tab.sftp.deadline = None;
                    tab.sftp.list_error = if message.trim().is_empty() {
                        lang.text("Не удалось открыть каталог.", "Could not open directory.")
                            .into()
                    } else {
                        message
                    };
                }
            }
            Event::Compared {
                pane,
                request,
                path,
                local,
                mut lines,
                skipped,
            } => {
                let Some(tab) = self.tab_mut(pane) else {
                    return;
                };
                // A result for a request the pane is not waiting for describes
                // a folder it may have already left: dropping it is the only
                // honest option, because its names are no longer shown.
                if !tab.connected_ssh() || tab.sftp.compare_pending != Some(request) {
                    return;
                }
                tab.sftp.compare_pending = None;
                ptsr_model::compare::order(&mut lines);
                let keep_filter = tab
                    .sftp
                    .compare
                    .as_ref()
                    .is_some_and(|c| c.only_conflicts && c.path == path && c.local == local);
                tab.sftp.compare = Some(CompareView {
                    request,
                    path,
                    local,
                    skipped,
                    lines,
                    only_conflicts: keep_filter,
                    bytes: ByteChecks::default(),
                });
            }
            Event::PairChecked {
                pane,
                request,
                equal,
            } => {
                if let Some(tab) = self.tab_mut(pane).filter(|tab| tab.connected_ssh())
                    && tab.sftp.compare_pending.is_none()
                    && let Some(view) = &mut tab.sftp.compare
                    && view.path == tab.sftp.path
                    && tab
                        .sftp
                        .local
                        .folder
                        .as_ref()
                        .is_some_and(|p| p.as_os_str() == std::ffi::OsStr::new(&view.local))
                    && let Some((_, _, status)) = view
                        .bytes
                        .rows
                        .iter_mut()
                        .find(|row| row.2 == ByteCheck::Pending(request))
                {
                    *status = ByteCheck::Finished(equal);
                    if view
                        .bytes
                        .rows
                        .iter()
                        .any(|row| row.2 == ByteCheck::Waiting)
                    {
                        let comparison = view.request;
                        let remaining = view.bytes.clone();
                        if !self.send_next_check(pane, comparison, remaining)
                            && let Some(view) = self
                                .tab_mut(pane)
                                .and_then(|t| t.sftp.compare.as_mut())
                                .filter(|v| v.request == comparison)
                        {
                            view.bytes.stop();
                        }
                    }
                }
            }
            Event::CompareFailed {
                pane,
                request,
                message,
            } => {
                let lang = self.snapshot.settings.language;
                let Some(tab) = self.tab_mut(pane) else {
                    return;
                };
                if tab.sftp.compare_pending != Some(request) {
                    return;
                }
                tab.sftp.compare_pending = None;
                // A failed refresh must not re-enable an earlier confirmation.
                tab.sftp.compare = None;
                tab.sftp.message = if message.trim().is_empty() {
                    lang.text("Сравнение не удалось.", "The comparison failed.")
                        .into()
                } else {
                    message
                };
            }
            Event::TunnelStatus { pane, ports } => {
                if let Some(tab) = self.tab_mut(pane).filter(|t| t.connected_ssh()) {
                    tab.sftp.tunnel_ports = ports;
                }
            }
            Event::Synced {
                pane,
                request,
                path,
                report,
                refused,
            } => {
                let lang = self.snapshot.settings.language;
                let Some(tab) = self.tab_mut(pane) else {
                    return;
                };
                // A count for a request this pane is not running describes a
                // confirmation that is already over: it must not overwrite the
                // answer of the run the person is actually waiting for.
                if tab.sftp.sync_pending != Some(request) {
                    return;
                }
                tab.sftp.sync_pending = None;
                tab.sftp.sync_target = None;
                let text = if refused.is_empty() {
                    format!(
                        "{}: {} {}, {} {}, {} {}",
                        lang.text("Синхронизировано", "Synchronised"),
                        report.files,
                        lang.text("файлов", "files"),
                        report.dirs,
                        lang.text("папок", "folders"),
                        report.bytes,
                        lang.text("байт", "bytes")
                    )
                } else {
                    // An empty file or directory still counts as a creation.
                    let outcome = if report.files == 0 && report.dirs == 0 {
                        lang.text("Не отправлено", "Not uploaded")
                    } else {
                        lang.text("Отправлено частично", "Partly uploaded")
                    };
                    let (name, reason) = (&refused[0].0, refused[0].1);
                    format!(
                        "{outcome}: {} {}, {} {}, {} {} · {} {} ({name}: {reason:?})",
                        report.files,
                        lang.text("файлов", "files"),
                        report.dirs,
                        lang.text("папок", "folders"),
                        report.bytes,
                        lang.text("байт", "bytes"),
                        refused.len(),
                        lang.text("отказов", "refused")
                    )
                };
                // The listing would otherwise still show the folder as it was
                // before the upload. A refresh replaces the comparison, because
                // its snapshot is now out of date by definition.
                if tab.sftp.listing_ready() && path == tab.sftp.path {
                    self.refresh_dir(pane, path);
                }
                if let Some(tab) = self.tab_mut(pane) {
                    tab.sftp.message = text;
                }
            }
            Event::SyncFailed {
                pane,
                request,
                message,
            } => {
                let lang = self.snapshot.settings.language;
                let Some(tab) = self.tab_mut(pane) else {
                    return;
                };
                if tab.sftp.sync_pending != Some(request) {
                    return;
                }
                tab.sftp.sync_pending = None;
                // A previous step (even just mkdir) may already have succeeded.
                // Retire this snapshot, never replay the write or undo navigation.
                if let Some((path, _)) = tab.sftp.sync_target.take()
                    && tab.sftp.listing_ready()
                    && tab.sftp.path == path
                {
                    self.refresh_dir(pane, path);
                }
                let Some(tab) = self.tab_mut(pane) else {
                    return;
                };
                tab.sftp.message = if message.trim().is_empty() {
                    lang.text("Синхронизация не удалась.", "The synchronisation failed.")
                        .into()
                } else {
                    message
                };
            }
            Event::SocksStatus { pane, port } => {
                if let Some(tab) = self.tab_mut(pane).filter(|t| t.connected_ssh()) {
                    tab.sftp.socks_port = port;
                }
            }
            Event::Transfer { pane, message } => {
                if let Some(tab) = self.tab_mut(pane).filter(|t| t.connected_ssh()) {
                    tab.sftp.message = message;
                }
            }
            Event::SelectionAdmission {
                pane,
                request,
                refusal,
            } => {
                if let Some(tab) = self.tab_mut(pane).filter(|tab| {
                    tab.connected_ssh() && tab.sftp.selection_pending == Some(request)
                }) {
                    let tree = &mut tab.sftp;
                    tree.selection_pending = None;
                    if let Some(message) = refusal {
                        tree.message = message;
                    } else {
                        tree.message.clear();
                        tree.selection_retry = None;
                        tree.invalidate_comparison();
                    }
                }
            }
            Event::DownloadRefused {
                pane,
                #[cfg(windows)]
                local,
                message,
                ..
            } => {
                if let Some(tab) = self.tab_mut(pane).filter(|tab| tab.connected_ssh()) {
                    let tree = &mut tab.sftp;
                    #[cfg(windows)]
                    if tree
                        .export
                        .as_ref()
                        .is_some_and(|export| export.awaiting(&local))
                    {
                        tree.export = None;
                    }
                    tree.message = message;
                }
            }
            Event::DownloadTarget {
                pane,
                transfer,
                local,
            } => {
                if let Some(tab) = self.tab_mut(pane).filter(|t| t.connected_ssh()) {
                    let tree = &mut tab.sftp;
                    if let Some(row) = tree.transfers.iter_mut().find(|row| {
                        row.id == transfer
                            && row.kind == ptsr_model::TransferKind::Download
                            && row.state.active()
                    }) {
                        row.download_folder = local.parent().map(std::path::Path::to_owned);
                    }
                    #[cfg(windows)]
                    if let Some(export) = &mut tree.export {
                        export.bind(transfer, &local, &tree.transfers);
                    }
                }
            }
            Event::TransferChannelClosed(pane) => {
                if let Some(tab) = self.tab_mut(pane) {
                    tab.sftp.retire_transfers();
                    // The SSH worker retires the old transport before announcing
                    // a retry. Only then may this pane accept login prompts again.
                    if tab.connected_ssh() {
                        // A retry reuses the pane, not the user's recording consent.
                        tab.stop_journal("disconnect");
                        tab.retire_transport();
                        tab.metrics = None;
                        tab.stage = Stage::Connecting;
                        tab.message.clear();
                        tab.mux_reset();
                        // A new PTY can be connected before the next frame. Never
                        // carry an unfinished paste or selection into that session.
                        if let Some(term) = tab.term_mut() {
                            term.mouse.deactivate();
                        }
                        let history = std::mem::take(&mut tab.sftp.transfers);
                        tab.sftp.reset_remote();
                        tab.sftp.transfers = history;
                    }
                }
            }
            Event::TransferUpdate {
                pane,
                transfer,
                kind,
                name,
                state,
            } => {
                let lang = self.snapshot.settings.language;
                if let Some(tab) = self.tab_mut(pane).filter(|t| t.connected_ssh()) {
                    let tree = &mut tab.sftp;
                    tree.apply_transfer(transfer, kind, name, state);
                    if kind == ptsr_model::TransferKind::Download
                        && !state.active()
                        && let Some(row) = tree
                            .transfers
                            .iter_mut()
                            .find(|row| row.id == transfer && row.state == state)
                        && let Some(folder) = row.download_folder.take()
                        && tree.local.folder.as_ref() == Some(&folder)
                        // A cancelled or failed folder may already contain published files.
                        && (state==ptsr_model::TransferState::Done || local_child(&folder,&row.name).is_some_and(|path|std::fs::symlink_metadata(path).is_ok_and(|m|m.is_dir())))
                    {
                        tree.invalidate_comparison();
                        tree.local.refresh(lang);
                    }
                }
            }
            Event::TransferProgress {
                pane,
                transfer,
                done,
                total,
                per_second,
                eta_secs,
            } => {
                if let Some(tab) = self.tab_mut(pane).filter(|t| t.connected_ssh()) {
                    tab.sftp.apply_progress(
                        transfer,
                        TransferProgress {
                            done,
                            total,
                            per_second,
                            eta_secs,
                        },
                    );
                }
            }
            Event::RemovalFinished {
                pane,
                root,
                listing,
                message,
            } => {
                let Some(tab) = self
                    .tab_mut(pane)
                    .filter(|tab| tab.connected_ssh() && tab.sftp.removing == Some(listing))
                else {
                    return;
                };
                tab.sftp.removing = None;
                // A failed operation can still have removed children. A refresh
                // must never navigate back from a more recent directory request.
                if tab.sftp.path == root && tab.sftp.listing == Some(listing) {
                    self.refresh_dir(pane, root);
                }
                if let Some(tab) = self.tab_mut(pane) {
                    tab.sftp.message = message;
                }
            }
            Event::Deleted { pane, dir, name } => {
                let lang = self.snapshot.settings.language;
                let target = format!("{}/{}", dir.trim_end_matches('/'), name);
                if let Some(tab) = self.tab_mut(pane).filter(|t| t.connected_ssh()) {
                    tab.sftp.message = format!("{}: {name}", lang.text("Удалено", "Deleted"));
                    if tab.sftp.selection.as_ref().is_some_and(|(d, n)| {
                        (d == &dir && n.as_deref() == Some(name.as_str()))
                            || (d == &target && n.is_none())
                    }) {
                        tab.sftp.selection = None;
                    }
                }
                self.refresh_dir(pane, dir);
            }
            Event::ModeChanged {
                pane,
                dir,
                name,
                mode,
            } => {
                let lang = self.snapshot.settings.language;
                let shown = ptsr_model::mode::symbolic(mode);
                if let Some(tab) = self.tab_mut(pane).filter(|t| t.connected_ssh()) {
                    tab.sftp.message = format!(
                        "{} {shown} · {name} · {mode:03o}",
                        lang.text("Права", "Mode")
                    );
                }
                self.refresh_dir(pane, dir);
            }
        }
    }
}
