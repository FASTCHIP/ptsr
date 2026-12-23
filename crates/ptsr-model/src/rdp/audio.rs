//! Per-login sound permissions. One atomic admission point per direction:
//! the first terminal outcome wins, and a control held by a pane cannot re-arm
//! a stopped, refused or finished direction.
use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering::SeqCst},
};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum State {
    Waiting,
    Streaming,
    /// The adapter could not open or keep its device.
    Failed,
    /// No mutually supported PCM format was negotiated.
    UnsupportedFormat,
    /// The server closed the channel or rejected the OPEN request.
    ServerRefused,
    /// The user switched the direction off.
    Stopped,
    /// A terminal outcome is set and an admitted operation is still running.
    Stopping,
    /// The login or pane ended without an earlier user or server reason.
    Finished,
}

// Low bits are sticky outcomes (the first one wins). High bits count
// operations that may still touch a device or write to the wire; the UI reads
// Stopping while any remain after a terminal outcome.
const STREAM: usize = 1;
const FAIL: usize = 2;
const STOP: usize = 4;
const FORMAT: usize = 8;
const SERVER: usize = 16;
const FINISH: usize = 32;
const TERMINAL: usize = FAIL | STOP | FORMAT | SERVER | FINISH;
const BUSY: usize = 64;

type Flush = Arc<std::sync::OnceLock<Box<dyn Fn() + Send + Sync>>>;
pub struct Control(Arc<AtomicUsize>, Flush);
pub struct Permit(Arc<AtomicUsize>, Flush, Option<Device>);

/// A single host registration, never persisted or sent on the wire. Two
/// registrations with the same display name are not interchangeable.
#[derive(Clone, Debug)]
pub struct Device(Arc<str>);

impl Device {
    pub fn new(label: &str) -> Self {
        Self(label.into())
    }

    pub fn label(&self) -> &str {
        &self.0
    }

    pub fn same_registration(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }
}

#[derive(Default)]
pub struct DeviceList {
    pub playback: Vec<Device>,
    pub capture: Vec<Device>,
}

#[must_use]
pub struct Activity(Arc<AtomicUsize>);

impl Drop for Activity {
    fn drop(&mut self) {
        self.0.fetch_sub(BUSY, SeqCst);
    }
}

/// Create one grant pair. The pane keeps `Control`, the queued command gets
/// `Permit`; neither side alone can make a finished direction active again.
pub fn once() -> (Control, Permit) {
    let state = Arc::new(AtomicUsize::new(0));
    let flush = Flush::default();
    (
        Control(state.clone(), flush.clone()),
        Permit(state, flush, None),
    )
}

/// A consent selection frozen for one login attempt on one pane.
pub struct Selection {
    pub output: Option<Control>,
    pub input: Option<Control>,
    pub command: crate::Command,
}

/// Build the one-shot connection command for the exact RDP target the user saw.
/// `None` means there is nothing worth asking for or the target is not RDP.
pub fn select(
    pane: crate::PaneId,
    target: crate::ProfileMeta,
    (cols, rows): (u16, u16),
    playback: bool,
    capture: bool,
) -> Option<Selection> {
    select_devices(pane, target, (cols, rows), playback, capture, [None, None])
}

/// The device choices carry no authority: only checked directions get permits.
pub fn select_devices(
    pane: crate::PaneId,
    target: crate::ProfileMeta,
    (cols, rows): (u16, u16),
    playback: bool,
    capture: bool,
    [speaker, mic]: [Option<Device>; 2],
) -> Option<Selection> {
    if target.protocol != crate::Protocol::Rdp || (!playback && !capture) {
        return None;
    }
    let grant = |device| {
        let (control, mut permit) = once();
        permit.2 = device;
        (control, permit)
    };
    let (output, playback) = playback.then(|| grant(speaker)).unzip();
    let (input, capture) = capture.then(|| grant(mic)).unzip();
    Some(Selection {
        output,
        input,
        command: crate::Command::ConnectAudioOnce {
            pane,
            target,
            cols,
            rows,
            playback,
            capture,
        },
    })
}

fn claim(state: &AtomicUsize, bits: usize) -> bool {
    let mut current = state.load(SeqCst);
    loop {
        if current & TERMINAL != 0 {
            return false;
        }
        match state.compare_exchange_weak(current, current | bits, SeqCst, SeqCst) {
            Ok(_) => return true,
            Err(observed) => current = observed,
        }
    }
}

impl Control {
    pub fn state(&self) -> State {
        let value = self.0.load(SeqCst);
        if value & TERMINAL != 0 && value >= BUSY {
            State::Stopping
        } else if value & FINISH != 0 {
            State::Finished
        } else if value & STOP != 0 {
            State::Stopped
        } else if value & SERVER != 0 {
            State::ServerRefused
        } else if value & FORMAT != 0 {
            State::UnsupportedFormat
        } else if value & FAIL != 0 {
            State::Failed
        } else if value & STREAM != 0 {
            State::Streaming
        } else {
            State::Waiting
        }
    }

    /// The user switched this direction off. The state becomes `Stopping`
    /// while any delivery is in flight, then `Stopped` when it returns.
    /// An earlier device failure, server refusal or session end is preserved.
    pub fn stop(&self) {
        self.revoke(STOP);
    }

    fn revoke(&self, reason: usize) {
        if claim(&self.0, reason)
            && let Some(flush) = self.1.get()
        {
            flush();
        }
    }

    /// Normal end of the login or pane: release the direction and remember
    /// that the session finished, unless the user stopped it earlier.
    pub fn finish(&self) {
        self.revoke(FINISH);
    }
}

impl Drop for Control {
    fn drop(&mut self) {
        self.finish();
    }
}

impl Permit {
    pub fn device(&self) -> Option<&Device> {
        self.2.as_ref()
    }

    /// Install before exposing an empty port. Capture a weak reference only;
    /// no adapter or transport calls belong in this queue cleanup hook.
    pub fn bind_flush(&self, flush: impl Fn() + Send + Sync + 'static) {
        let _ = self.1.set(Box::new(flush));
    }

    /// True while this direction may still carry audio. Any terminal outcome
    /// (device failure, stop, unsupported format, server refusal, finish)
    /// closes the gate permanently.
    pub fn allowed(&self) -> bool {
        self.0.load(SeqCst) & TERMINAL == 0
    }

    // Re-read on every lost CAS so a concurrent terminal outcome is observed
    // before an operation is admitted.
    fn update_if(&self, next: impl Fn(usize) -> Option<usize>) -> Option<()> {
        let mut current = self.0.load(SeqCst);
        loop {
            let value = next(current)?;
            match self.0.compare_exchange_weak(current, value, SeqCst, SeqCst) {
                Ok(_) => return Some(()),
                Err(observed) => current = observed,
            }
        }
    }

    /// Admit one bounded operation. The returned guard keeps the state in
    /// `Stopping` until the operation returns, even if a terminal outcome is
    /// recorded meanwhile.
    pub fn begin(&self) -> Option<Activity> {
        self.update_if(|v| {
            if v & TERMINAL == 0 {
                v.checked_add(BUSY)
            } else {
                None
            }
        })?;
        Some(Activity(self.0.clone()))
    }

    pub fn streaming(&self) {
        let _ = self.update_if(|v| (v & TERMINAL == 0).then_some(v | STREAM));
    }

    /// A new FORMATS list starts a fresh negotiation; an old stream flag must
    /// not keep the pane in `Streaming` before any block of the new format.
    pub fn renegotiated(&self) {
        let _ = self.update_if(|v| (v & TERMINAL == 0).then_some(v & !STREAM));
    }

    pub fn fail(&self) {
        let _ = claim(&self.0, FAIL);
    }

    pub fn unsupported_format(&self) {
        let _ = claim(&self.0, FORMAT);
    }

    pub fn server_stopped(&self) {
        let _ = claim(&self.0, SERVER);
    }

    /// Normal end of an endpoint: release it and record `Finished`, but never
    /// erase an earlier user stop, device failure or server refusal.
    pub fn finish(&self) {
        let _ = claim(&self.0, FINISH);
    }

    pub fn end(&self) {
        self.finish();
    }
}

impl Drop for Permit {
    fn drop(&mut self) {
        self.finish();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn audio_activity_counter_refuses_at_the_limit_without_wrapping() {
        let (_ui, permit) = once();
        let full = (usize::MAX & !(BUSY - 1)) | STREAM;
        permit.0.store(full - BUSY, SeqCst);
        let last = permit.begin().unwrap();
        assert!(permit.begin().is_none());
        assert_eq!(permit.0.load(SeqCst), full);
        drop(last);
        assert_eq!(permit.0.load(SeqCst), full - BUSY);
    }

    #[test]
    fn audio_stop_races_endpoint_finish_and_activity_release() {
        let (ui, permit) = once();
        let owner = permit.begin().unwrap();
        let delivery = permit.begin().unwrap();
        let start = std::sync::Barrier::new(3);
        std::thread::scope(|scope| {
            let gate = &start;
            scope.spawn(move || {
                gate.wait();
                drop(delivery);
            });
            scope.spawn(|| {
                start.wait();
                permit.end();
            });
            start.wait();
            ui.stop();
            assert!(permit.begin().is_none());
        });
        assert_eq!(ui.state(), State::Stopping);
        drop(owner);
        assert!(matches!(ui.state(), State::Stopped | State::Finished));
        assert!(permit.begin().is_none());
    }

    #[test]
    fn audio_first_terminal_outcome_wins() {
        let (ui, permit) = once();
        let owner = permit.begin().unwrap();
        permit.unsupported_format();
        assert!(permit.begin().is_none());
        assert_eq!(ui.state(), State::Stopping);
        // A later device failure and normal end cannot rewrite the format result.
        permit.fail();
        drop(permit);
        drop(owner);
        assert_eq!(ui.state(), State::UnsupportedFormat);

        let (ui, permit) = once();
        permit.fail();
        permit.server_stopped();
        permit.end();
        assert_eq!(ui.state(), State::Failed);

        let (ui, permit) = once();
        permit.server_stopped();
        permit.end();
        assert_eq!(ui.state(), State::ServerRefused);

        let (ui, permit) = once();
        permit.end();
        ui.stop();
        assert_eq!(ui.state(), State::Finished);

        let (ui, permit) = once();
        ui.stop();
        permit.end();
        ui.finish();
        assert_eq!(ui.state(), State::Stopped);
    }

    #[test]
    fn audio_stop_waits_for_in_flight_delivery() {
        let (ui, permit) = once();
        let owner = permit.begin().unwrap();
        let send = permit.begin().unwrap();
        ui.stop();
        assert!(permit.begin().is_none());
        assert_eq!(ui.state(), State::Stopping);
        drop(owner);
        assert_eq!(ui.state(), State::Stopping);
        drop(send);
        assert_eq!(ui.state(), State::Stopped);
    }

    #[test]
    fn audio_renegotiation_clears_only_a_live_stream() {
        let (ui, permit) = once();
        permit.streaming();
        assert_eq!(ui.state(), State::Streaming);
        permit.renegotiated();
        assert_eq!(ui.state(), State::Waiting);
        let activity = permit.begin().unwrap();
        permit.streaming();
        permit.renegotiated();
        assert_eq!(ui.state(), State::Waiting);
        drop(activity);
        ui.stop();
        permit.streaming();
        permit.renegotiated();
        assert_eq!(ui.state(), State::Stopped);
    }

    #[test]
    fn audio_late_callbacks_cannot_rearm_or_cross_directions() {
        let (output, play) = once();
        let (input, record) = once();
        output.stop();
        play.streaming();
        play.fail();
        assert_eq!(output.state(), State::Stopped);
        assert!(!play.allowed() && record.allowed());
        record.streaming();
        assert_eq!(input.state(), State::Streaming);
        drop(input);
        assert!(!record.allowed());
        let (ui, permit) = once();
        drop(permit);
        assert_eq!(ui.state(), State::Finished);
    }

    #[test]
    fn audio_selection_is_rdp_only_and_requires_a_direction() {
        let target = crate::ProfileMeta {
            icon: None,
            resolution: Default::default(),
            rdp_options: Default::default(),
            gateway: None,
            tags: vec![],
            id: "audio".into(),
            name: "Synthetic".into(),
            folder: String::new(),
            protocol: crate::Protocol::Rdp,
            host: "fixture.invalid".into(),
            port: 3389,
            username: String::new(),
            has_password: false,
        };
        assert!(select(1, target.clone(), (80, 24), false, false).is_none());
        let selection = select(1, target.clone(), (80, 24), true, false).unwrap();
        assert!(selection.output.is_some() && selection.input.is_none());
        assert!(matches!(
            selection.command,
            crate::Command::ConnectAudioOnce {
                pane: 1,
                playback: Some(_),
                capture: None,
                ..
            }
        ));
        let selection = select(2, target.clone(), (80, 24), false, true).unwrap();
        assert!(selection.output.is_none() && selection.input.is_some());
        let mut ssh = target.clone();
        ssh.protocol = crate::Protocol::Ssh;
        assert!(select(1, ssh, (80, 24), true, true).is_none());
        let both = select(3, target, (80, 24), true, true).unwrap();
        assert!(both.output.is_some() && both.input.is_some());
    }
}
