//! One explicitly granted, opaque print job. No paths, devices or OS spooler.
use super::rdpdr::{
    STATUS_INVALID_HANDLE, STATUS_INVALID_PARAMETER, STATUS_QUOTA_EXCEEDED, STATUS_SUCCESS,
    STATUS_UNSUCCESSFUL,
};
use ptsr_model::rdp::PrintStage;
use ptsr_model::rdp::rdpdr::{self, DeviceAnnounce};

pub(super) const DEVICE: u32 = 2;
const FILE: u32 = 1;
const LIMIT: usize = 1024 * 1024;

/// Synchronous, nonblocking acceptance of one complete job (at most 1 MiB).
/// Return false without publishing anything if the receiver is full or closed.
pub trait PrintSink: Send + Sync {
    fn accept(&mut self, job: &[u8]) -> bool;

    /// Lifecycle notification. The default keeps test sinks that only care
    /// about bytes unchanged; the stock sink forwards it to the pane.
    fn stage(&self, _stage: PrintStage) {}
}

pub(super) fn announce() -> DeviceAnnounce {
    let driver = "Generic / Text Only\0";
    let name = "PTSR Memory\0";
    let mut device_data = Vec::new();
    // Unicode, not default, no cached data. Lengths include UTF-16 terminators.
    let bytes = |s: &str| (s.encode_utf16().count() * 2) as u32;
    for value in [0, 0, 0, bytes(driver), bytes(name), 0] {
        device_data.extend_from_slice(&value.to_le_bytes());
    }
    for unit in driver.encode_utf16().chain(name.encode_utf16()) {
        device_data.extend_from_slice(&unit.to_le_bytes());
    }
    DeviceAnnounce {
        device_type: rdpdr::DTYP_PRINT,
        device_id: DEVICE,
        preferred_dos_name: *b"PRN1\0\0\0\0",
        device_data,
    }
}

// Only a live job owns the sink. Dropping it releases a waiting desktop
// receiver even when the RDP connection stays open after a failed write.
enum Job {
    Available(Box<dyn PrintSink>),
    Open(Box<dyn PrintSink>, Vec<u8>),
    Spent,
}
pub(super) struct Printer {
    confirmed: bool,
    job: Job,
}
impl Printer {
    pub(super) fn new(sink: Box<dyn PrintSink>) -> Self {
        sink.stage(PrintStage::Negotiating);
        Self {
            confirmed: false,
            job: Job::Available(sink),
        }
    }
    fn report(&self, stage: PrintStage) {
        match &self.job {
            Job::Available(sink) | Job::Open(sink, _) => sink.stage(stage),
            Job::Spent => {}
        }
    }
    fn take(&mut self, stage: PrintStage) {
        let job = std::mem::replace(&mut self.job, Job::Spent);
        match job {
            Job::Available(sink) | Job::Open(sink, _) => sink.stage(stage),
            Job::Spent => {}
        }
    }
    pub(super) fn confirm(&mut self, accepted: bool) {
        self.confirmed = accepted;
        if accepted {
            self.report(PrintStage::Confirmed);
        } else if matches!(self.job, Job::Open(..)) {
            // A reset while a job is open aborts that job; the receiver must
            // not keep waiting for a prefix that can no longer be committed.
            self.take(PrintStage::Aborted);
        } else {
            // A renegotiation reset before CREATE keeps the unused sink.
            self.report(PrintStage::Negotiating);
        }
    }
    /// An explicit server refusal burns even an unused one-shot grant. A later
    /// success reply or channel restart must not revive it.
    pub(super) fn reject(&mut self) {
        self.confirmed = false;
        self.take(PrintStage::Refused);
    }
    /// The server capability set omitted the required printer capability. The
    /// grant stays with the sink so a later capability set in the same
    /// handshake can still confirm it; the pane is told why it is still waiting.
    pub(super) fn capability_missing(&mut self) {
        self.report(PrintStage::CapabilityMissing);
    }
    /// The channel is advancing without PRN1. Publish the final reason before
    /// releasing the job sender, independent of any pending progress reports.
    pub(super) fn unsupported(&mut self) {
        self.confirmed = false;
        self.take(PrintStage::Unsupported);
    }
    /// Local revocation: deny CREATE/WRITE immediately and release the pane.
    pub(super) fn revoke(&mut self) {
        self.confirmed = false;
        self.take(PrintStage::Revoked);
    }
    pub(super) fn service(
        &mut self,
        major: u32,
        minor: u32,
        file: u32,
        body: &[u8],
    ) -> (u32, Vec<u8>) {
        let error = |s| (s, vec![0; 5]);
        if !self.confirmed {
            return error(STATUS_INVALID_HANDLE);
        }
        if major == rdpdr::IRP_CREATE {
            if file != 0 || minor != 0 || !matches!(self.job, Job::Available(_)) {
                return error(STATUS_INVALID_HANDLE);
            }
            if body.len() > 34
                || !rdpdr::parse_file_open(body)
                    .is_ok_and(|open| matches!(open.path.as_slice(), [] | [0, 0]))
            {
                return error(STATUS_INVALID_PARAMETER);
            }
            if let Job::Available(sink) = std::mem::replace(&mut self.job, Job::Spent) {
                sink.stage(PrintStage::Receiving);
                self.job = Job::Open(sink, Vec::new());
            }
            let mut out = FILE.to_le_bytes().to_vec();
            out.push(0);
            return (STATUS_SUCCESS, out);
        }
        if file != FILE || !matches!(major, rdpdr::IRP_WRITE | rdpdr::IRP_CLOSE) {
            return error(STATUS_INVALID_HANDLE);
        }
        // Consume on every failed write/close: a later CLOSE must never commit a prefix.
        let Job::Open(mut sink, mut job) = std::mem::replace(&mut self.job, Job::Spent) else {
            return error(STATUS_INVALID_HANDLE);
        };
        let abort = |sink: Box<dyn PrintSink>, status: u32| {
            sink.stage(PrintStage::Aborted);
            (status, vec![0; 5])
        };
        if minor != 0 {
            return abort(sink, STATUS_INVALID_PARAMETER);
        }
        if major == rdpdr::IRP_CLOSE {
            if body.len() != 32 || job.is_empty() {
                return abort(sink, STATUS_INVALID_PARAMETER);
            }
            let accepted = sink.accept(&job);
            sink.stage(if accepted {
                PrintStage::Received
            } else {
                PrintStage::DeliveryFailed
            });
            return (
                if accepted {
                    STATUS_SUCCESS
                } else {
                    STATUS_UNSUCCESSFUL
                },
                vec![0; 5],
            );
        }
        let Some((header, data)) = body.split_at_checked(32) else {
            return abort(sink, STATUS_INVALID_PARAMETER);
        };
        if header[..4] != (data.len() as u32).to_le_bytes()
            || header[4..12] != (job.len() as u64).to_le_bytes()
            || data.is_empty()
        {
            return abort(sink, STATUS_INVALID_PARAMETER);
        }
        if data.len() > LIMIT - job.len() {
            return abort(sink, STATUS_QUOTA_EXCEEDED);
        }
        job.extend_from_slice(data);
        self.job = Job::Open(sink, job);
        // FreeRDP's server callback checks Length bytes after the padding.
        let mut out = header[..4].to_vec();
        out.push(0);
        out.extend_from_slice(data);
        (STATUS_SUCCESS, out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    };
    struct Counter(Arc<AtomicUsize>);
    impl PrintSink for Counter {
        fn accept(&mut self, job: &[u8]) -> bool {
            assert_eq!(job.len(), LIMIT);
            self.0.fetch_add(1, Ordering::Relaxed);
            true
        }
    }
    fn write(offset: usize, n: usize) -> Vec<u8> {
        let mut b = vec![0; 32 + n];
        b[..4].copy_from_slice(&(n as u32).to_le_bytes());
        b[4..12].copy_from_slice(&(offset as u64).to_le_bytes());
        b
    }
    #[test]
    fn printer_no_prefix_after_failed_write_or_restart() {
        let calls = Arc::new(AtomicUsize::new(0));
        for case in 0..4 {
            let mut p = Printer::new(Box::new(Counter(calls.clone())));
            assert_eq!(
                p.service(rdpdr::IRP_CREATE, 0, 0, &[0; 32]).0,
                STATUS_INVALID_HANDLE
            );
            p.confirm(true);
            assert_eq!(p.service(rdpdr::IRP_CREATE, 0, 0, &[0; 32]).0, 0);
            assert_eq!(p.service(rdpdr::IRP_WRITE, 0, FILE, &write(0, LIMIT)).0, 0);
            match case {
                0 => assert_eq!(
                    p.service(rdpdr::IRP_WRITE, 0, FILE, &write(LIMIT, 1)).0,
                    STATUS_QUOTA_EXCEEDED
                ),
                1 => assert_eq!(
                    p.service(rdpdr::IRP_WRITE, 0, FILE, &[0; 31]).0,
                    STATUS_INVALID_PARAMETER
                ),
                2 => assert_eq!(
                    p.service(rdpdr::IRP_WRITE, 0, FILE, &write(0, 1)).0,
                    STATUS_INVALID_PARAMETER
                ),
                _ => {
                    p.confirm(false);
                    p.confirm(true);
                }
            }
            assert_eq!(
                p.service(rdpdr::IRP_CLOSE, 0, FILE, &[0; 32]).0,
                STATUS_INVALID_HANDLE
            );
            assert_eq!(
                p.service(rdpdr::IRP_CREATE, 0, 0, &[0; 32]).0,
                STATUS_INVALID_HANDLE
            );
        }
        assert_eq!(calls.load(Ordering::Relaxed), 0);
    }
    #[test]
    fn spent_job_disconnects_the_receiver_without_ending_the_session() {
        use std::sync::mpsc::{SyncSender, TryRecvError, sync_channel};

        struct Sink(SyncSender<Vec<u8>>);
        impl PrintSink for Sink {
            fn accept(&mut self, job: &[u8]) -> bool {
                self.0.try_send(job.to_vec()).is_ok()
            }
        }
        for case in 0..4 {
            let (tx, rx) = sync_channel(1);
            let mut p = Printer::new(Box::new(Sink(tx)));
            p.confirm(false);
            p.confirm(true);
            assert_eq!(
                p.service(rdpdr::IRP_CREATE, 0, 0, &[0; 32]).0,
                STATUS_SUCCESS
            );
            assert_eq!(
                p.service(rdpdr::IRP_WRITE, 0, FILE, &write(0, 5)).0,
                STATUS_SUCCESS
            );
            assert_eq!(rx.try_recv(), Err(TryRecvError::Empty));
            match case {
                0 => assert_eq!(
                    p.service(rdpdr::IRP_WRITE, 0, FILE, &write(4, 10)),
                    (STATUS_INVALID_PARAMETER, vec![0; 5])
                ),
                1 => assert_eq!(
                    p.service(rdpdr::IRP_CLOSE, 0, FILE, &[0; 31]).0,
                    STATUS_INVALID_PARAMETER
                ),
                2 => {
                    p.confirm(false);
                    p.confirm(true);
                }
                _ => {
                    assert_eq!(
                        p.service(rdpdr::IRP_CLOSE, 0, FILE, &[0; 32]).0,
                        STATUS_SUCCESS
                    );
                    assert_eq!(rx.try_recv(), Ok(vec![0; 5]));
                }
            }
            assert_eq!(rx.try_recv(), Err(TryRecvError::Disconnected));
            assert_eq!(
                p.service(rdpdr::IRP_CLOSE, 0, FILE, &[0; 32]),
                (STATUS_INVALID_HANDLE, vec![0; 5])
            );
        }
    }

    #[test]
    fn printer_limit_once_only_on_close() {
        let calls = Arc::new(AtomicUsize::new(0));
        let mut p = Printer::new(Box::new(Counter(calls.clone())));
        p.confirm(true);
        assert_eq!(p.service(rdpdr::IRP_CREATE, 0, 0, &[0; 32]).0, 0);
        assert_eq!(p.service(rdpdr::IRP_WRITE, 0, FILE, &write(0, LIMIT)).0, 0);
        assert_eq!(calls.load(Ordering::Relaxed), 0);
        assert_eq!(p.service(rdpdr::IRP_CLOSE, 0, FILE, &[0; 32]).0, 0);
        assert_eq!(
            p.service(rdpdr::IRP_CLOSE, 0, FILE, &[0; 32]).0,
            STATUS_INVALID_HANDLE
        );
        assert_eq!(calls.load(Ordering::Relaxed), 1);
    }

    #[test]
    fn team11_rejected_job_is_never_replayed() {
        struct Rejecting(Arc<AtomicUsize>);
        impl PrintSink for Rejecting {
            fn accept(&mut self, job: &[u8]) -> bool {
                self.0.fetch_add(1, Ordering::Relaxed);
                assert_eq!(job.len(), 5 + 7);
                assert_eq!(&job[..5], &[0xA1, 0xB2, 0xC3, 0xD4, 0xE5]);
                assert_eq!(&job[5..], &[0x11, 0x22, 0x33, 0x44, 0x55, 0x66, 0x77]);
                false
            }
        }
        let calls = Arc::new(AtomicUsize::new(0));
        let mut p = Printer::new(Box::new(Rejecting(calls.clone())));
        p.confirm(true);
        assert_eq!(p.service(rdpdr::IRP_CREATE, 0, 0, &[0; 32]).0, 0);
        let mut first = write(0, 5);
        first[32..].copy_from_slice(&[0xA1, 0xB2, 0xC3, 0xD4, 0xE5]);
        let mut second = write(5, 7);
        second[32..].copy_from_slice(&[0x11, 0x22, 0x33, 0x44, 0x55, 0x66, 0x77]);
        assert_eq!(p.service(rdpdr::IRP_WRITE, 0, FILE, &first).0, 0);
        assert_eq!(calls.load(Ordering::Relaxed), 0);
        assert_eq!(p.service(rdpdr::IRP_WRITE, 0, FILE, &second).0, 0);
        assert_eq!(calls.load(Ordering::Relaxed), 0);
        assert_eq!(
            p.service(rdpdr::IRP_CLOSE, 0, FILE, &[0; 32]).0,
            STATUS_UNSUCCESSFUL
        );
        assert_eq!(
            p.service(rdpdr::IRP_CLOSE, 0, FILE, &[0; 32]).0,
            STATUS_INVALID_HANDLE
        );
        assert_eq!(
            p.service(rdpdr::IRP_CREATE, 0, 0, &[0; 32]).0,
            STATUS_INVALID_HANDLE
        );
        assert_eq!(calls.load(Ordering::Relaxed), 1);
    }

    #[test]
    fn stages_report_negotiation_confirmation_assembly_and_receipt() {
        use std::sync::Mutex;

        struct Sink(Arc<Mutex<Vec<PrintStage>>>);
        impl PrintSink for Sink {
            fn accept(&mut self, _: &[u8]) -> bool {
                true
            }
            fn stage(&self, stage: PrintStage) {
                self.0.lock().unwrap().push(stage);
            }
        }
        let seen = Arc::new(Mutex::new(Vec::new()));
        let mut p = Printer::new(Box::new(Sink(seen.clone())));
        assert_eq!(*seen.lock().unwrap(), vec![PrintStage::Negotiating]);
        p.capability_missing();
        p.confirm(true);
        assert_eq!(
            p.service(rdpdr::IRP_CREATE, 0, 0, &[0; 32]).0,
            STATUS_SUCCESS
        );
        assert_eq!(
            p.service(rdpdr::IRP_WRITE, 0, FILE, &write(0, 5)).0,
            STATUS_SUCCESS
        );
        assert_eq!(
            p.service(rdpdr::IRP_CLOSE, 0, FILE, &[0; 32]).0,
            STATUS_SUCCESS
        );
        assert_eq!(
            *seen.lock().unwrap(),
            vec![
                PrintStage::Negotiating,
                PrintStage::CapabilityMissing,
                PrintStage::Confirmed,
                PrintStage::Receiving,
                PrintStage::Received
            ]
        );
    }

    #[test]
    fn revocation_and_abort_are_terminal_stages_and_deny_work() {
        use std::sync::Mutex;

        struct Sink(Arc<Mutex<Vec<PrintStage>>>);
        impl PrintSink for Sink {
            fn accept(&mut self, _: &[u8]) -> bool {
                true
            }
            fn stage(&self, stage: PrintStage) {
                self.0.lock().unwrap().push(stage);
            }
        }

        // Revocation before CREATE denies it and reports Revoked.
        let seen = Arc::new(Mutex::new(Vec::new()));
        let mut p = Printer::new(Box::new(Sink(seen.clone())));
        p.confirm(true);
        p.revoke();
        assert_eq!(
            p.service(rdpdr::IRP_CREATE, 0, 0, &[0; 32]).0,
            STATUS_INVALID_HANDLE
        );
        assert_eq!(seen.lock().unwrap().last(), Some(&PrintStage::Revoked));

        // A malformed WRITE aborts the open job and reports Aborted.
        let seen = Arc::new(Mutex::new(Vec::new()));
        let mut p = Printer::new(Box::new(Sink(seen.clone())));
        p.confirm(true);
        assert_eq!(
            p.service(rdpdr::IRP_CREATE, 0, 0, &[0; 32]).0,
            STATUS_SUCCESS
        );
        assert_eq!(
            p.service(rdpdr::IRP_WRITE, 0, FILE, &[0; 31]).0,
            STATUS_INVALID_PARAMETER
        );
        assert_eq!(seen.lock().unwrap().last(), Some(&PrintStage::Aborted));
        assert_eq!(
            p.service(rdpdr::IRP_CLOSE, 0, FILE, &[0; 32]).0,
            STATUS_INVALID_HANDLE
        );
    }

    #[test]
    fn explicit_refusal_releases_the_waiting_receiver_but_a_reset_does_not() {
        use std::sync::mpsc::{SyncSender, TryRecvError, sync_channel};

        struct Sink(SyncSender<Vec<u8>>);
        impl PrintSink for Sink {
            fn accept(&mut self, _: &[u8]) -> bool {
                self.0.try_send(Vec::new()).is_ok()
            }
        }
        let (tx, rx) = sync_channel(1);
        let mut p = Printer::new(Box::new(Sink(tx)));
        // A renegotiation reset keeps the unused sink for the new handshake.
        p.confirm(false);
        assert_eq!(rx.try_recv(), Err(TryRecvError::Empty));
        // An explicit refusal drops it, which disconnects a waiting UI at once.
        p.reject();
        assert_eq!(rx.try_recv(), Err(TryRecvError::Disconnected));
    }

    #[test]
    fn explicit_refusal_burns_an_unused_grant() {
        struct Sink;
        impl PrintSink for Sink {
            fn accept(&mut self, _: &[u8]) -> bool {
                panic!("no job after refusal")
            }
        }
        let mut p = Printer::new(Box::new(Sink));
        p.confirm(true);
        p.reject();
        p.confirm(true);
        assert_eq!(
            p.service(rdpdr::IRP_CREATE, 0, 0, &[0; 32]).0,
            STATUS_INVALID_HANDLE
        );
    }
}
