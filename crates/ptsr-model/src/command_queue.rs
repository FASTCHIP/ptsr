//! Bounded window-to-controller mailbox. Only the consumer waits for work.
use crate::rdp::{DisplayAction, ScreenId};
use crate::{Command, PaneId};

#[cfg(test)]
mod p7_display;
#[cfg(test)]
mod tests;
use std::{
    collections::{BTreeMap, VecDeque},
    sync::{Arc, Condvar, Mutex},
};

pub const COMMAND_CAPACITY: usize = 64;
pub const MAX_PANES: usize = 32;
pub const MAX_RDP_INPUT: usize = 255;
pub const MAX_TERMINAL_INPUT: usize = 1024 * 1024;
pub const RDP_INPUT_CANCELLED: (&str, &str) = (
    "Ввод RDP отклонён. Соединение закрыто.",
    "RDP input rejected. Connection closed.",
);

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SubmitError {
    Busy,
    Disconnected,
    InvalidInput,
    PaneClosed,
    RdpCancelled(PaneId),
}

// Only the return value of take/recv: the FIFO stores Commands, not Deliveries.
// Boxing here would allocate on every input event without shrinking the queue.
#[cfg_attr(target_pointer_width = "64", expect(clippy::large_enum_variant))]
#[derive(Debug)]
pub enum Delivery {
    Command(Command),
    Close { pane: PaneId, input_rejected: bool },
    Shutdown,
}

#[derive(Clone, Copy, Eq, PartialEq)]
enum Pane {
    Opening,
    Live,
    Close(bool),
    Closing,
}

#[derive(Default)]
struct DisplayState {
    current: Option<ScreenId>,
    dropped: usize,
}

/// One per graphical route. Never hold across IO, event publication or await.
#[derive(Clone, Default)]
pub struct DisplayGate(Arc<Mutex<DisplayState>>);

impl DisplayGate {
    /// A new session has a screen of its own; commands bound to the old one
    /// stop being admissible from this moment.
    pub fn activate(&self, screen: ScreenId) {
        // Keep any drops counted while no screen was attached: they are still
        // input that never reached a desktop and are reported at the next pause.
        self.0.lock().unwrap().current = Some(screen);
    }

    /// The link went away. No screen is current until the next login shows one.
    pub fn disconnect(&self) {
        self.0.lock().unwrap().current = None;
    }

    pub fn take_dropped(&self) -> usize {
        std::mem::take(&mut self.0.lock().unwrap().dropped)
    }

    /// Only perform a nonblocking enqueue here. Disconnect must serialize with
    /// the send itself, not just with the identity check before it.
    pub fn admit<T>(&self, screen: &ScreenId, enqueue: impl FnOnce() -> T) -> Option<T> {
        let state = self.0.lock().unwrap();
        (state.current.as_ref() == Some(screen)).then(enqueue)
    }
}

/// Pixel space at event creation, not the possibly newer surface at dequeue.
/// Only the screen identity participates in admission.
#[derive(Clone, Copy)]
pub struct DisplayBinding {
    pub screen: ScreenId,
    pub source: Option<(u16, u16)>,
}

impl DisplayBinding {
    /// A receiver that consumes the command alone must retain the gate ID.
    /// Framed receivers also use the original pixel space for encoding.
    pub fn attach(self, command: Command) -> Command {
        let (pane, action) = match command {
            Command::RdpInput { pane, events } => (pane, DisplayAction::Input(events)),
            Command::RdpResize {
                pane,
                width,
                height,
            } => (pane, DisplayAction::Resize { width, height }),
            Command::RdpLayout { pane, layout } => (pane, DisplayAction::Layout(layout.into())),
            other => return other,
        };
        Command::RdpDisplay {
            pane,
            screen: self.screen,
            action,
        }
    }
}

struct Queued {
    command: Command,
    /// The attached screen this command was formed for, when its pane has a
    /// display gate. `None` for panes without one (terminals and tests).
    binding: Option<DisplayBinding>,
}

#[derive(Default)]
struct Queue {
    fifo: VecDeque<Queued>,
    displays: BTreeMap<PaneId, DisplayGate>,
    // Close slots are reserved when opens enter the FIFO, never on cancellation.
    panes: BTreeMap<PaneId, Pane>,
    shutdown: bool,
    disconnected: bool,
}

impl Queue {
    fn cancel(&mut self, pane: PaneId, input_rejected: bool) {
        match self.panes.get_mut(&pane) {
            Some(Pane::Opening) => {
                self.panes.remove(&pane);
            }
            Some(slot @ Pane::Live) => *slot = Pane::Close(input_rejected),
            _ => {}
        }
        // Also removes a queued open, so a close cannot race ahead of an open
        // and accidentally start the cancelled session later.
        self.fifo
            .retain(|queued| target(&queued.command) != Some(pane));
    }

    /// A full mailbox may be full of commands already bound to a screen that
    /// retired. Drop those instead of reporting false backpressure; their
    /// worker counts them as discarded input.
    fn reclaim_stale(&mut self) {
        let displays = &self.displays;
        let mut dropped: BTreeMap<PaneId, usize> = BTreeMap::new();
        self.fifo.retain(|queued| {
            let Some(binding) = queued.binding else {
                return true;
            };
            let pane = target(&queued.command).expect("a bound command names its pane");
            let current = displays
                .get(&pane)
                .and_then(|gate| gate.0.lock().unwrap().current);
            if current == Some(binding.screen) {
                true
            } else {
                *dropped.entry(pane).or_default() += 1;
                false
            }
        });
        for (pane, count) in dropped {
            if let Some(gate) = displays.get(&pane) {
                let mut state = gate.0.lock().unwrap();
                state.dropped = state.dropped.saturating_add(count);
            }
        }
    }

    #[cfg(test)]
    fn take_bound(&mut self) -> Option<(Delivery, Option<ScreenId>)> {
        self.take_framed()
            .map(|(item, binding)| (item, binding.map(|b| b.screen)))
    }

    fn take_framed(&mut self) -> Option<(Delivery, Option<DisplayBinding>)> {
        if self.shutdown {
            return Some((Delivery::Shutdown, None));
        }
        for (&pane, pending) in &mut self.panes {
            if let Pane::Close(input_rejected) = *pending {
                *pending = Pane::Closing;
                return Some((
                    Delivery::Close {
                        pane,
                        input_rejected,
                    },
                    None,
                ));
            }
        }
        let queued = self.fifo.pop_front()?;
        if let Some(pane) = opening(&queued.command)
            && let Some(slot @ Pane::Opening) = self.panes.get_mut(&pane)
        {
            *slot = Pane::Live;
        }
        Some((Delivery::Command(queued.command), queued.binding))
    }

    #[cfg(test)]
    fn take(&mut self) -> Option<Delivery> {
        self.take_bound().map(|(delivery, _)| delivery)
    }
}

pub fn opening(c: &Command) -> Option<PaneId> {
    match c {
        Command::OpenLocal { pane, .. }
        | Command::Connect { pane, .. }
        | Command::ConnectChecked { pane, .. }
        | Command::ConnectPrintOnce { pane, .. }
        | Command::ConnectRdpRestricted { pane, .. }
        | Command::ConnectPeripheralOnce { pane, .. }
        | Command::ConnectResources { pane, .. }
        | Command::ConnectWindowsCard { pane, .. }
        | Command::ConnectReaderOnce { pane, .. }
        | Command::ConnectToneOnce { pane, .. }
        | Command::ConnectDuplexOnce { pane, .. }
        | Command::ConnectAudioOnce { pane, .. }
        | Command::ConnectSoundOnce { pane, .. }
        | Command::ConnectAgent { pane, .. }
        | Command::ConnectInteractive { pane, .. } => Some(*pane),
        _ => None,
    }
}

fn target(c: &Command) -> Option<PaneId> {
    match c {
        Command::PlayMacro { pane, .. }
        | Command::AnswerJump { pane, .. }
        | Command::AnswerTrust { pane, .. }
        | Command::UseSavedRdpPassword { pane, .. }
        | Command::AnswerGatewayLogin { pane, .. }
        | Command::AnswerGatewayPassword { pane, .. }
        | Command::AnswerGatewayTrust { pane, .. }
        | Command::AnswerPassword { pane, .. }
        | Command::AnswerInteractive { pane, .. }
        | Command::AnswerKeyFile { pane, .. }
        | Command::RdpInput { pane, .. }
        | Command::RdpDisplay { pane, .. }
        | Command::RdpLayout { pane, .. }
        | Command::StopRdpText { pane }
        | Command::StopRdpDrive { pane }
        | Command::StopRdpPrinter { pane }
        | Command::RdpResize { pane, .. }
        | Command::Mux { pane, .. }
        | Command::Input { pane, .. }
        | Command::Resize { pane, .. }
        | Command::LocalTunnel { pane, .. }
        | Command::SocksTunnel { pane, .. }
        | Command::WatchMetrics { pane, .. }
        | Command::ListDir { pane, .. }
        | Command::OpenText { pane, .. }
        | Command::CheckText { pane, .. }
        | Command::SaveText { pane, .. }
        | Command::ForgetText { pane, .. }
        | Command::Upload { pane, .. }
        | Command::Download { pane, .. }
        | Command::ExportFile { pane, .. }
        | Command::DownloadFolder { pane, .. }
        | Command::DownloadSelection { pane, .. }
        | Command::PauseTransfer { pane, .. }
        | Command::CancelTransfer { pane, .. }
        | Command::DeleteSelection { pane, .. }
        | Command::Delete { pane, .. } => Some(*pane),
        _ => opening(c),
    }
}

struct Mailbox {
    capacity: usize,
    queue: Mutex<Queue>,
    wake: Condvar,
}

/// The window owns this endpoint. Dropping it requests priority shutdown.
pub struct CommandSender(Arc<Mailbox>);
pub struct CommandReceiver(Arc<Mailbox>);

pub fn channel(capacity: usize) -> (CommandSender, CommandReceiver) {
    assert!(capacity > 0);
    let shared = Arc::new(Mailbox {
        capacity,
        queue: Mutex::new(Queue {
            fifo: VecDeque::with_capacity(capacity),
            ..Queue::default()
        }),
        wake: Condvar::new(),
    });
    (CommandSender(shared.clone()), CommandReceiver(shared))
}

impl CommandSender {
    /// Never waits for consumer progress or queue capacity. The lock only
    /// protects mailbox bookkeeping, never command execution or event delivery.
    pub fn send(&self, command: Command) -> Result<(), SubmitError> {
        self.send_inner(command, None)
    }

    /// Graphical input formed by the window carries the screen it was actually
    /// attached to. `Some(None)` means the window has no attached screen and a
    /// registered graphical route must refuse it; `None` is the direct sender
    /// used by callers that have no window surface (it binds the current gate).
    pub fn send_attached(
        &self,
        command: Command,
        screen: Option<ScreenId>,
    ) -> Result<(), SubmitError> {
        self.send_framed(
            command,
            screen.map(|screen| DisplayBinding {
                screen,
                source: None,
            }),
        )
    }

    pub fn send_framed(
        &self,
        command: Command,
        binding: Option<DisplayBinding>,
    ) -> Result<(), SubmitError> {
        self.send_inner(command, Some(binding))
    }

    fn send_inner(
        &self,
        mut command: Command,
        attached: Option<Option<DisplayBinding>>,
    ) -> Result<(), SubmitError> {
        let mut q = self.0.queue.lock().unwrap();
        if q.shutdown || q.disconnected {
            return Err(SubmitError::Disconnected);
        }
        if let Command::Close(pane) = command {
            q.cancel(pane, false);
            self.0.wake.notify_one();
            return Ok(());
        }
        // Preserve the texture dimensions supplied by the UI. A direct sender
        // without a view binds only the screen current at enqueue, never one
        // that might replace it before the worker gets around to receiving it.
        let display = match &command {
            Command::RdpInput { pane, .. }
            | Command::RdpResize { pane, .. }
            | Command::RdpLayout { pane, .. }
            | Command::RdpDisplay { pane, .. } => Some(*pane),
            _ => None,
        };
        let gate = display.and_then(|id| q.displays.get(&id).cloned());
        let mut guard = gate.as_ref().map(|gate| gate.0.lock().unwrap());
        let mut bound = None;
        if let (Some(pane), Some(state)) = (display, guard.as_mut()) {
            if q.panes.get(&pane) != Some(&Pane::Live) {
                return Err(SubmitError::PaneClosed);
            }
            let explicit = match &command {
                Command::RdpDisplay { screen, .. } => Some(*screen),
                _ => None,
            };
            let candidate = attached.unwrap_or_else(|| {
                state.current.map(|screen| DisplayBinding {
                    screen,
                    source: None,
                })
            });
            match candidate {
                Some(frame)
                    if Some(frame.screen) == state.current
                        && explicit.is_none_or(|id| id == frame.screen) =>
                {
                    bound = Some(frame)
                }
                _ => {
                    state.dropped = state.dropped.saturating_add(1);
                    // A UI planner must not remember an unsubmitted resize.
                    if explicit.is_some()
                        || matches!(command, Command::RdpLayout { .. })
                        || (attached.is_some() && matches!(command, Command::RdpResize { .. }))
                    {
                        return Err(SubmitError::PaneClosed);
                    }
                    return Ok(());
                }
            }
        } else if matches!(
            command,
            Command::RdpDisplay { .. } | Command::RdpLayout { .. }
        ) {
            return Err(SubmitError::PaneClosed);
        }
        // Validate first: an already rejected packet does not require space.
        // Do not hold the current screen lock while inspecting other gates.
        if q.fifo.len() == self.0.capacity {
            drop(guard);
            q.reclaim_stale();
            guard = gate.as_ref().map(|gate| gate.0.lock().unwrap());
            if let (Some(frame), Some(state)) = (bound, guard.as_mut())
                && state.current != Some(frame.screen)
            {
                state.dropped = state.dropped.saturating_add(1);
                return Err(SubmitError::PaneClosed);
            }
        }
        let full = q.fifo.len() == self.0.capacity;
        if let Command::AnswerInteractive { pane, answers, .. } = &mut command {
            if !matches!(q.panes.get(pane), Some(Pane::Live)) {
                return Err(SubmitError::PaneClosed);
            }
            if answers.len() > 8
                || answers.iter().any(|a| {
                    a.expose().len() > 4096
                        || a.0.capacity() > 8192
                        || a.expose().chars().any(char::is_control)
                })
            {
                return Err(SubmitError::InvalidInput);
            }
            // Trim only the outer container; do not reallocate or copy any secret string.
            *answers = std::mem::take(answers).into_boxed_slice().into_vec();
        }
        if let Command::RdpInput { pane, events }
        | Command::RdpDisplay {
            pane,
            action: DisplayAction::Input(events),
            ..
        } = &mut command
        {
            if !matches!(q.panes.get(pane), Some(Pane::Live)) {
                return Err(SubmitError::PaneClosed);
            }
            if full || events.is_empty() || events.len() > MAX_RDP_INPUT {
                q.cancel(*pane, true);
                self.0.wake.notify_one();
                return Err(SubmitError::RdpCancelled(*pane));
            }
            // Do not retain oversized backing allocations for small packets.
            *events = std::mem::take(events).into_boxed_slice().into_vec();
        }
        if let Command::Input { bytes, .. }
        | Command::Mux {
            request: crate::mux::Request::Keys { bytes, .. },
            ..
        } = &mut command
        {
            if bytes.len() > MAX_TERMINAL_INPUT {
                return Err(SubmitError::InvalidInput);
            }
            *bytes = std::mem::take(bytes).into_boxed_slice().into_vec();
        }
        if full {
            return Err(SubmitError::Busy);
        }
        if let Some(pane) = opening(&command) {
            if !q.panes.contains_key(&pane) && q.panes.len() == MAX_PANES + self.0.capacity {
                return Err(SubmitError::Busy);
            }
            q.panes.entry(pane).or_insert(Pane::Opening);
        }
        q.fifo.push_back(Queued {
            command,
            binding: bound,
        });
        drop(guard);
        self.0.wake.notify_one();
        Ok(())
    }

    pub fn shutdown(&self) {
        self.0.queue.lock().unwrap().shutdown = true;
        self.0.wake.notify_one();
    }
}

impl Drop for CommandSender {
    fn drop(&mut self) {
        self.shutdown();
    }
}

impl CommandReceiver {
    /// The controller also learns which attached screen the delivered
    /// graphical command was formed for. Non-graphical deliveries carry none.
    pub fn recv_bound(&self) -> (Delivery, Option<ScreenId>) {
        let (delivery, binding) = self.recv_framed();
        (delivery, binding.map(|b| b.screen))
    }

    pub fn recv_framed(&self) -> (Delivery, Option<DisplayBinding>) {
        let mut q = self.0.queue.lock().unwrap();
        loop {
            if let Some(item) = q.take_framed() {
                return item;
            }
            q = self.0.wake.wait(q).unwrap();
        }
    }

    pub fn recv(&self) -> Delivery {
        match self.recv_framed() {
            (Delivery::Command(c), Some(binding)) => Delivery::Command(binding.attach(c)),
            (other, _) => other,
        }
    }

    /// Registers the display gate of one graphical route. A pane that is not
    /// live yet keeps no gate, so a stray command cannot bind to nothing.
    pub fn register_display(&self, pane: PaneId) -> DisplayGate {
        let mut q = self.0.queue.lock().unwrap();
        let gate = DisplayGate::default();
        if q.panes.get(&pane) == Some(&Pane::Live) {
            q.displays.insert(pane, gate.clone());
        }
        gate
    }

    /// Releases the coalescing close slot once no controller route exists.
    pub fn retire(&self, pane: PaneId) {
        let mut q = self.0.queue.lock().unwrap();
        q.panes.remove(&pane);
        q.displays.remove(&pane);
    }
}

impl Drop for CommandReceiver {
    fn drop(&mut self) {
        let pending = {
            let mut q = self.0.queue.lock().unwrap();
            q.disconnected = true;
            std::mem::take(&mut q.fifo)
        };
        drop(pending);
    }
}
