//! Headless PRN1 integration. Desktop has no dependency on the network crate:
//! compile just its pure Printer state machine, with the RDPDR status constants.
use super::*;
use crate::print::spool::{Spool, Target};
use ptsr_model::rdp::rdpdr::{IRP_CLOSE, IRP_CREATE, IRP_WRITE};

mod rdpdr {
    pub const STATUS_SUCCESS: u32 = 0;
    pub const STATUS_UNSUCCESSFUL: u32 = 0xC000_0001;
    pub const STATUS_INVALID_HANDLE: u32 = 0xC000_0008;
    pub const STATUS_INVALID_PARAMETER: u32 = 0xC000_000D;
    pub const STATUS_QUOTA_EXCEEDED: u32 = 0xC000_0044;
}

#[path = "../../../ptsr-rdp/src/session/printer.rs"]
mod printer;

struct PaneSink(SyncSender<Vec<u8>>, PrintStageSender);
impl printer::PrintSink for PaneSink {
    fn accept(&mut self, job: &[u8]) -> bool {
        self.0.try_send(job.to_vec()).is_ok()
    }
    fn stage(&self, stage: PrintStage) {
        let _ = self.1.try_send(stage);
    }
}

struct MemoryOutput {
    info: QueueInfo,
    probes: AtomicUsize,
    calls: Mutex<Vec<(JobId, Vec<u8>)>>,
    release: Mutex<Receiver<bool>>,
}

impl Target for MemoryOutput {
    fn probe(&self) -> Result<QueueInfo, QueueRefusal> {
        self.probes.fetch_add(1, Ordering::Relaxed);
        Ok(self.info.clone())
    }
    fn deliver(&self, id: JobId, bytes: &[u8]) -> Result<(), ()> {
        self.calls.lock().unwrap().push((id, bytes.to_vec()));
        match self
            .release
            .lock()
            .unwrap()
            .recv_timeout(Duration::from_secs(5))
        {
            Ok(true) => Ok(()),
            _ => Err(()),
        }
    }
}

fn endpoint(id: &str, hold: Duration) -> (Arc<Spool>, Arc<MemoryOutput>, SyncSender<bool>) {
    let (release, rx) = sync_channel(1);
    let target = Arc::new(MemoryOutput {
        info: QueueInfo {
            id: QueueId::new(id),
            name: "Desk".into(),
            destination: format!("memory:{id}"),
            max_bytes: MAX_JOB,
        },
        probes: AtomicUsize::new(0),
        calls: Mutex::default(),
        release: Mutex::new(rx),
    });
    (
        Arc::new(Spool::new(
            target.info.clone(),
            target.clone(),
            hold,
            Default::default(),
        )),
        target,
        release,
    )
}

fn compact_frame(h: &mut Harness, events: Vec<egui::Event>) -> FullOutput {
    h.now += 0.05;
    crate::app::tests::frame_at(&mut h.app, &h.ctx, h.now, events, egui::vec2(650., 420.))
}

fn visible_label(output: &FullOutput, name: &str) -> Option<Pos2> {
    let screen = egui::Rect::from_min_size(Pos2::ZERO, egui::vec2(650., 420.));
    output.shapes.iter().rev().find_map(|paint| {
        let egui::Shape::Text(text) = &paint.shape else {
            return None;
        };
        let rect = text.galley.rect.translate(text.pos.to_vec2());
        (text.galley.job.text == name && screen.intersect(paint.clip_rect).contains_rect(rect))
            .then(|| rect.center())
    })
}

fn compact_click(h: &mut Harness, name: &str, scroll: bool) {
    let mut previous = None;
    for step in 0..80 {
        let view = compact_frame(h, vec![]);
        let spot = visible_label(&view, name);
        if let Some(pos) = spot
            && previous == spot
        {
            compact_frame(h, pointer(pos, true));
            compact_frame(h, pointer(pos, false));
            return;
        }
        previous = spot;
        if scroll && spot.is_none() && step % 4 == 3 {
            compact_frame(
                h,
                vec![
                    egui::Event::PointerMoved(egui::pos2(325., 210.)),
                    egui::Event::MouseWheel {
                        unit: egui::MouseWheelUnit::Point,
                        delta: egui::vec2(0., -600.),
                        phase: egui::TouchPhase::Move,
                        modifiers: egui::Modifiers::NONE,
                    },
                ],
            );
        }
        std::thread::sleep(Duration::from_millis(2));
    }
    panic!("{name} unreachable at 650x420");
}

#[test]
fn d5_system_print_consent_ru_en() {
    for lang in [Language::Ru, Language::En] {
        let mut h = Harness::new(lang);
        let (tx, calls) = sync_channel(4);
        let key = "Lab\tUSB002\tHP LaserJet";
        let service = move |request: String| {
            if request == "list\n" {
                return Some(key.to_owned());
            }
            if request == format!("probe\t{key}\n") {
                return Some(format!("ready\t{key}"));
            }
            tx.try_send(request).unwrap();
            None
        };
        h.app.print_backend = Some(crate::print::system::combined(None, Arc::new(service)));
        let (pane, job, _stage) = h.open();
        let text = "Ёж\r\n".repeat(49);
        job.try_send(text.as_bytes().to_vec()).unwrap();
        drop(job);
        let t = |a, b| lang.text(a, b);
        h.wait(t("Выбрать принтер…", "Choose printer…"));
        h.click(t("Выбрать принтер…", "Choose printer…"));
        h.wait(t("Системная печать UTF-8", "System printing of UTF-8"));
        h.click("Lab · win:USB002:HP LaserJet:Lab");
        h.click(t(
            "Проверить без отправки задания",
            "Check without sending job",
        ));
        h.wait(t("Очередь готова", "Queue ready"));
        let send = t("Отправить один раз", "Send once");
        h.click(send);
        assert!(calls.try_recv().is_err());
        assert!(matches!(print_of(&h.app, pane), Some(PrintJob::Ready(_))));
        h.click(t(
            "Разрешаю отправку в эту очередь",
            "I allow sending to this queue",
        ));
        h.click(send);
        h.wait(t("Доставка не подтверждена", "Delivery unconfirmed"));
        assert_eq!(
            calls.try_recv().unwrap(),
            format!("send\t{key}\t{}\n{text}", text.len())
        );
        assert!(calls.try_recv().is_err());
    }
}

#[test]
fn d5_compact_long_catalog_cancel_then_deliver_only_to_last_queue() {
    let mut h = Harness::new(Language::En);
    let outputs: Vec<_> = (1..=64)
        .map(|n| endpoint(&format!("Q{n:02}"), Duration::ZERO))
        .collect();
    h.app.print_backend = backend(
        outputs
            .iter()
            .map(|(q, _, _)| q.clone() as Arc<dyn PrintQueue>)
            .collect(),
    );
    let (pane, job, _stage) = h.open();
    job.try_send(vec![7, 0]).unwrap();
    drop(job);
    for cancel in [true, false] {
        compact_click(&mut h, "Choose printer…", false);
        compact_click(&mut h, "Desk · Q64", true);
        compact_click(&mut h, "Check without sending job", true);
        compact_click(&mut h, "Send once", true);
        assert!(
            outputs
                .iter()
                .all(|(_, t, _)| t.calls.lock().unwrap().is_empty())
        );
        assert!(matches!(print_of(&h.app, pane), Some(PrintJob::Ready(v)) if v == &[7, 0]));
        compact_click(&mut h, "I allow sending to this queue", false);
        if cancel {
            compact_click(&mut h, "Cancel", false);
            assert!(h.app.dialog.is_none());
            assert!(matches!(print_of(&h.app, pane), Some(PrintJob::Ready(v)) if v == &[7, 0]));
            assert!(
                outputs
                    .iter()
                    .all(|(_, t, _)| t.calls.lock().unwrap().is_empty())
            );
        }
    }
    compact_click(&mut h, "Send once", false);
    let (_, last, release) = &outputs[63];
    for _ in 0..200 {
        let view = compact_frame(&mut h, vec![]);
        if has_text(&view, "Queue accepted job #") && !last.calls.lock().unwrap().is_empty() {
            break;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    let Some(PrintJob::Delivery(delivery)) = print_of(&h.app, pane) else {
        panic!("no delivery")
    };
    let (id, state) = delivery.job().unwrap();
    assert_ne!(id, 0);
    assert_eq!(state, JobState::Pending);
    assert_eq!(*last.calls.lock().unwrap(), vec![(id, vec![7, 0])]);
    release.send(true).unwrap();
    for _ in 0..200 {
        if has_text(
            &compact_frame(&mut h, vec![]),
            &completed_text(Language::En, id),
        ) {
            assert_eq!(last.calls.lock().unwrap().len(), 1);
            assert!(
                outputs[..63]
                    .iter()
                    .all(|(_, t, _)| t.probes.load(Ordering::Relaxed) == 0
                        && t.calls.lock().unwrap().is_empty())
            );
            return;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    panic!("completion not shown");
}

fn d5_check_terminal_notice(reason: PrintStage, between_polls: bool, lang: Language) {
    let mut h = Harness::new(lang);
    let (queue, target, _release) = endpoint("Q2", Duration::ZERO);
    h.app.print_backend = backend(vec![queue]);
    let (a, job, stage) = h.open();
    let mut p = printer::Printer::new(Box::new(PaneSink(job, stage)));
    let (b, other, _other_stage) = h.open();
    other.try_send(vec![9, 0, 7]).unwrap();
    h.wait(lang.text("Выбрать принтер…", "Choose printer…"));
    assert!(matches!(print_of(&h.app, b), Some(PrintJob::Ready(v)) if v == &[9, 0, 7]));
    for _ in 0..if between_polls { 1 } else { 64 } {
        p.confirm(reason != PrintStage::Unsupported);
    }
    let mut finish = move || {
        match reason {
            PrintStage::Unsupported => p.unsupported(),
            PrintStage::Refused => p.reject(),
            PrintStage::Revoked => p.revoke(),
            PrintStage::Aborted => {
                assert_eq!(p.service(IRP_CREATE, 0, 0, &[0; 32]).0, 0);
                p.confirm(false);
            }
            _ => unreachable!(),
        }
        p.confirm(true);
        for (request, file) in [(IRP_CREATE, 0), (IRP_CLOSE, 1)] {
            assert_eq!(
                p.service(request, 0, file, &[0; 32]).0,
                rdpdr::STATUS_INVALID_HANDLE
            );
        }
    };
    if between_polls {
        let Content::Desktop(view) = &mut h.app.ws.tab_mut(a).unwrap().content else {
            panic!()
        };
        let Some(PrintJob::Waiting(wait)) = &mut view.print else {
            panic!()
        };
        wait.before_job_poll = Some(Box::new(finish));
    } else {
        finish();
    }
    h.app.ws.set_active(Some(a));
    let expected = match reason {
        PrintStage::Unsupported => lang.text(
            "Сервер не предложил печать. Приём завершён без задания.",
            "Server did not offer printing. Receipt ended without a job.",
        ),
        PrintStage::Revoked => lang.text("Приём отозван.", "Receipt revoked."),
        PrintStage::Refused => lang.text(
            "Сервер отклонил устройство печати.",
            "The server refused the printer device.",
        ),
        PrintStage::Aborted => lang.text("Сервер прервал задание.", "The server aborted the job."),
        _ => unreachable!(),
    };
    let view = h.draw(0.1, vec![]);
    let closed = lang.text("Приёмник закрыт", "The receiver was closed");
    assert!(!has_text(&view, closed), "lost {reason:?}: receiver closed");
    assert!(has_text(&view, expected), "missing {expected}");
    assert!(print_of(&h.app, a).is_none());
    assert!(matches!(print_of(&h.app, b), Some(PrintJob::Ready(v)) if v == &[9, 0, 7]));
    assert_eq!(target.probes.load(Ordering::Relaxed), 0);
    assert!(target.calls.lock().unwrap().is_empty());
}

#[test]
fn d5_printer_capability_progress_is_not_a_stop_reason() {
    let mut h = Harness::new(Language::En);
    let (pane, job, stage) = h.open();
    let mut p = printer::Printer::new(Box::new(PaneSink(job, stage)));
    p.capability_missing();
    h.wait("The server did not offer printer support");
    assert!(matches!(print_of(&h.app, pane), Some(PrintJob::Waiting(_))));
    drop(p);
    let view = h.draw(0.1, vec![]);
    assert!(!has_text(&view, "Server did not offer printing."));
    assert!(has_text(
        &view,
        "The receiver was closed before a job arrived."
    ));
    assert!(print_of(&h.app, pane).is_none());
}

#[test]
fn d5_printer_capability_exclusion_reaches_only_its_pane() {
    d5_check_terminal_notice(PrintStage::Unsupported, false, Language::Ru);
    d5_check_terminal_notice(PrintStage::Unsupported, true, Language::En);
}

#[test]
fn d5_terminal_full_progress_channel() {
    d5_check_terminal_notice(PrintStage::Refused, false, Language::En);
    d5_check_terminal_notice(PrintStage::Revoked, false, Language::Ru);
    d5_check_terminal_notice(PrintStage::Aborted, false, Language::En);
}

#[test]
fn d5_terminal_between_stage_and_job_polls() {
    d5_check_terminal_notice(PrintStage::Revoked, true, Language::En);
    d5_check_terminal_notice(PrintStage::Refused, true, Language::Ru);
}

// Delay only the return of the receipt, not admission or the FIFO consumer.
struct D5ReceiptGate {
    spool: Arc<Spool>,
    accepted: SyncSender<JobId>,
    resume: Mutex<Receiver<()>>,
    cancellations: Mutex<Vec<JobId>>,
}

impl PrintQueue for D5ReceiptGate {
    fn info(&self) -> QueueInfo {
        self.spool.info()
    }

    fn synthetic(&self) -> bool {
        true
    }

    fn probe(&self) -> Result<QueueInfo, QueueRefusal> {
        self.spool.probe()
    }

    fn submit(&self, bytes: &[u8], grant: &Cancel) -> Receipt {
        let receipt = self.spool.submit(bytes, grant);
        if let Receipt::Accepted { job, .. } = receipt {
            self.accepted.send(job).unwrap();
            self.resume
                .lock()
                .unwrap()
                .recv_timeout(Duration::from_secs(5))
                .unwrap();
        }
        receipt
    }

    fn status(&self, job: JobId) -> Option<JobEvent> {
        self.spool.status(job)
    }

    fn cancel(&self, job: JobId) -> CancelEvent {
        self.cancellations.lock().unwrap().push(job);
        self.spool.cancel(job)
    }
}

#[test]
fn d5_interrupt_before_receipt_survives_profile_switch() {
    for in_progress in [false, true] {
        let lang = if in_progress {
            Language::En
        } else {
            Language::Ru
        };
        let mut h = Harness::new(lang);
        let (q1, one, _unused) = endpoint("Q1", Duration::ZERO);
        let hold = if in_progress {
            Duration::ZERO
        } else {
            Duration::from_secs(10)
        };
        let (spool, two, finish) = endpoint("Q2", hold);
        let (accepted, admission) = sync_channel(1);
        let (release, resume) = sync_channel(1);
        let q2 = Arc::new(D5ReceiptGate {
            spool,
            accepted,
            resume: Mutex::new(resume),
            cancellations: Mutex::default(),
        });
        h.app.print_backend = backend(vec![q1, q2.clone()]);
        let bytes = vec![0, 254, 1, 0];
        let old = h.send_through_dialog(lang, "Desk · Q2", bytes.clone());
        let id = admission.recv_timeout(Duration::from_secs(2)).unwrap();
        let interrupt = lang.text("Прервать", "Interrupt");
        let view = h.wait(interrupt);
        assert!(!has_text(&view, &pending_text(lang, id)));
        if in_progress {
            for _ in 0..200 {
                if !two.calls.lock().unwrap().is_empty() {
                    break;
                }
                std::thread::sleep(Duration::from_millis(5));
            }
            assert_eq!(*two.calls.lock().unwrap(), vec![(id, bytes.clone())]);
        }
        h.click(interrupt);
        let view = h.wait(lang.text("Запрошена отмена", "Cancellation requested"));
        assert!(!has_text(&view, interrupt));
        assert!(!has_text(&view, &cancelled_text(lang, id)));
        h.profile.id = "d5-other".into();
        h.app.ws.snapshot.profiles.push(h.profile.clone());
        h.app.ws.pick(&h.profile.id);
        let (new, job, _stage) = h.open();
        assert_ne!(old, new);
        job.try_send(vec![9]).unwrap();
        h.wait(lang.text("Выбрать принтер…", "Choose printer…"));
        // The old pane isn't drawn. Cancellation must not depend on repaint.
        for _ in 0..200 {
            if !q2.cancellations.lock().unwrap().is_empty() {
                break;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(*q2.cancellations.lock().unwrap(), vec![id]);
        release.send(()).unwrap();
        if in_progress {
            finish.send(false).unwrap();
        }
        let expected = if in_progress {
            JobState::Failed
        } else {
            JobState::Cancelled
        };
        for _ in 0..200 {
            if q2.status(id).is_some_and(|e| e.state == expected) {
                break;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(q2.status(id).unwrap().state, expected);
        let view = h.draw(0.1, vec![]);
        assert!(!has_text(&view, &format!("#{id}")));
        assert!(matches!(print_of(&h.app, new), Some(PrintJob::Ready(v)) if v == &[9]));
        h.app.ws.set_active(Some(old));
        if in_progress {
            h.wait(&format!("The queue reported a failure of job #{id}"));
            assert_eq!(*two.calls.lock().unwrap(), vec![(id, bytes)]);
        } else {
            h.wait(&cancelled_text(lang, id));
            assert!(two.calls.lock().unwrap().is_empty());
        }
        assert_eq!(*q2.cancellations.lock().unwrap(), vec![id]);
        assert_eq!(one.probes.load(Ordering::Relaxed), 0);
        assert!(one.calls.lock().unwrap().is_empty());
    }
}

#[test]
fn d5_revoking_open_prn1_burns_the_prefix() {
    let mut h = Harness::new(Language::En);
    let (pane, job, stage) = h.open();
    let mut p = printer::Printer::new(Box::new(PaneSink(job, stage)));
    p.confirm(true);
    assert_eq!(p.service(IRP_CREATE, 0, 0, &[0; 32]).0, 0);
    let mut frame = [0; 33];
    frame[0] = 1;
    frame[32] = 255;
    assert_eq!(p.service(IRP_WRITE, 0, 1, &frame).0, 0);
    h.wait("Receiving the job…");
    h.click("Revoke receipt");
    assert_eq!(stop_printer(&mut h), Some(pane));
    p.revoke();
    p.confirm(true);
    assert_eq!(
        p.service(IRP_CLOSE, 0, 1, &[0; 32]).0,
        rdpdr::STATUS_INVALID_HANDLE
    );
    assert_eq!(
        p.service(IRP_CREATE, 0, 0, &[0; 32]).0,
        rdpdr::STATUS_INVALID_HANDLE
    );
    let view = h.wait("Receipt revoked.");
    assert!(!has_text(&view, "Choose printer…"));
    assert!(print_of(&h.app, pane).is_none());
}

#[test]
fn d5_fifo_detached_owner_and_cancelled_middle_job() {
    let (_, target, release) = endpoint("Q2", Duration::ZERO);
    let scheduler = crate::print::spool::Scheduler::default();
    let open = |byte| {
        let queue = Spool::new(
            target.info.clone(),
            target.clone(),
            Duration::ZERO,
            scheduler.clone(),
        );
        let Receipt::Accepted {
            queue: destination,
            job,
        } = queue.submit(&[byte], &Cancel::default())
        else {
            panic!()
        };
        assert_eq!(destination, target.info.id);
        (queue, job)
    };
    let (first, a) = open(1);
    let (second, b) = open(2);
    let (third, c) = open(3);
    assert!(a < b && b < c);
    assert_eq!(third.cancel(a).outcome, CancelOutcome::Unknown);
    assert_eq!(second.cancel(b).outcome, CancelOutcome::Cancelled);
    drop(first);
    for _ in 0..200 {
        if !target.calls.lock().unwrap().is_empty() {
            break;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(*target.calls.lock().unwrap(), vec![(a, vec![1])]);
    assert_eq!(third.status(c).unwrap().state, JobState::Pending);
    release.send(true).unwrap();
    for _ in 0..200 {
        if target.calls.lock().unwrap().len() == 2 {
            break;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(
        *target.calls.lock().unwrap(),
        vec![(a, vec![1]), (c, vec![3])]
    );
    release.send(true).unwrap();
    for _ in 0..200 {
        if third
            .status(c)
            .is_some_and(|e| e.state == JobState::Completed)
        {
            return;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    panic!("last job not delivered");
}

#[test]
fn d5_two_writes_close_only_q2_then_late_cancel_and_loss() {
    let mut h = Harness::new(Language::En);
    let (q1, one, _unused) = endpoint("Q1", Duration::ZERO);
    let (q2, two, finish) = endpoint("Q2", Duration::ZERO);
    h.app.print_backend = backend(vec![q1, q2.clone()]);
    let (pane, job, stage) = h.open();
    assert_eq!(printer::announce().device_id, printer::DEVICE);
    let mut p = printer::Printer::new(Box::new(PaneSink(job, stage)));
    p.confirm(true);
    assert_eq!(p.service(IRP_CREATE, 0, 0, &[0; 32]).0, 0);
    let mut payload = Vec::new();
    for part in [&[0, 1, 255][..], &[4, 0, 10, 13][..]] {
        let mut frame = vec![0; 32];
        frame[..4].copy_from_slice(&(part.len() as u32).to_le_bytes());
        frame[4..12].copy_from_slice(&(payload.len() as u64).to_le_bytes());
        frame.extend_from_slice(part);
        payload.extend_from_slice(part);
        assert_eq!(p.service(IRP_WRITE, 0, 1, &frame).0, 0);
        h.draw(0.01, vec![]);
        assert!(matches!(print_of(&h.app, pane), Some(PrintJob::Waiting(_))));
    }
    assert_eq!(p.service(IRP_CLOSE, 0, 1, &[0; 32]).0, 0);
    assert_eq!(
        p.service(IRP_CLOSE, 0, 1, &[0; 32]).0,
        rdpdr::STATUS_INVALID_HANDLE
    );
    h.wait("Choose printer…");
    assert!(matches!(print_of(&h.app, pane), Some(PrintJob::Ready(v)) if *v == payload));
    h.click("Choose printer…");
    h.click("Desk · Q2");
    h.click("Check without sending job");
    h.wait("Queue ready");
    h.click("Send once");
    assert!(two.calls.lock().unwrap().is_empty());
    h.click("I allow sending to this queue");
    h.click("Send once");
    h.wait("Queue accepted job #");
    let Some(PrintJob::Delivery(delivery)) = print_of(&h.app, pane) else {
        panic!("missing delivery")
    };
    let (id, state) = delivery.job().unwrap();
    assert_ne!(id, 0);
    assert_eq!(state, JobState::Pending);
    for _ in 0..200 {
        if !two.calls.lock().unwrap().is_empty() {
            break;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(*two.calls.lock().unwrap(), vec![(id, payload.clone())]);
    h.click("Cancel in queue");
    h.wait("already in progress");
    h.app.ws.event(Event::State {
        pane,
        stage: Stage::Failed,
        message: "lost".into(),
    });
    finish.send(true).unwrap();
    h.wait(&completed_text(Language::En, id));
    assert_eq!(q2.submit(&payload, &Cancel::default()), Receipt::Refused);
    assert_eq!(*two.calls.lock().unwrap(), vec![(id, payload)]);
    assert_eq!(one.probes.load(Ordering::Relaxed), 0);
    assert!(one.calls.lock().unwrap().is_empty());
}

#[test]
fn d5_receiver_cancel_before_dequeue_and_delivery_failure() {
    for fail in [false, true] {
        let hold = if fail {
            Duration::ZERO
        } else {
            Duration::from_secs(10)
        };
        let (queue, target, finish) = endpoint("Q2", hold);
        let mut h = Harness::new(Language::En);
        h.app.print_backend = backend(vec![queue.clone()]);
        let pane = h.send_through_dialog(Language::En, "Desk · Q2", vec![7, 0]);
        h.wait("Queue accepted job #");
        let Some(PrintJob::Delivery(delivery)) = print_of(&h.app, pane) else {
            panic!()
        };
        let (id, state) = delivery.job().unwrap();
        assert_eq!(state, JobState::Pending);
        assert_eq!(queue.cancel(0).outcome, CancelOutcome::Unknown);
        if fail {
            finish.send(false).unwrap();
            h.wait(&format!("The queue reported a failure of job #{id}"));
            assert_eq!(*target.calls.lock().unwrap(), vec![(id, vec![7, 0])]);
        } else {
            h.click("Cancel in queue");
            h.wait(&cancelled_text(Language::En, id));
            assert_eq!(queue.status(id).unwrap().state, JobState::Cancelled);
            assert!(target.calls.lock().unwrap().is_empty());
        }
        assert_eq!(queue.submit(&[7, 0], &Cancel::default()), Receipt::Refused);
        h.click("Dismiss");
        assert!(print_of(&h.app, pane).is_none());
    }
}

#[test]
fn print_preview_is_local_optional_and_uses_same_pages_as_queue() {
    for lang in [Language::Ru, Language::En] {
        let mut h = Harness::new(lang);
        let (_pane, job, _stage) = h.open();
        let body = format!("{}Вторая страница", "Текст\r\n".repeat(48));
        job.try_send(body.into_bytes()).unwrap();
        drop(job);
        let t = |a, b| lang.text(a, b);
        let choose = t("Выбрать принтер…", "Choose printer…");
        h.wait(choose);
        h.click(choose);
        let view = t("Предпросмотр", "Preview");
        h.wait(view);
        h.click(view);
        h.wait(t("Страница 1 из 2", "Page 1 of 2"));
        h.click(t("Следующая", "Next page"));
        h.wait("Вторая страница");
        h.click(t("К очередям", "Back to queues"));
        h.wait(view);
        assert!(matches!(print_of(&h.app, _pane), Some(PrintJob::Ready(_))));
    }
}
#[test]
fn print_pdf_keeps_the_job_on_collision_and_exports_on_explicit_save() {
    for lang in [Language::Ru, Language::En] {
        let t = |r, e| lang.text(r, e);
        #[cfg(windows)]
        let root = crate::rdp_delivery::file_clip::drop_fixture();
        #[cfg(not(windows))]
        let root = tempfile::tempdir().unwrap();
        let old = root.path().join("already.pdf");
        std::fs::write(&old, b"test").unwrap();
        let new = root.path().join("test.pdf");
        let mut h = Harness::new(lang);
        let (pane, job, _stage) = h.open();
        let body = format!(
            "{}Вторая страница: Ёж 42 (A) / B",
            "Строка 17\r\n".repeat(48)
        );
        job.try_send(body.as_bytes().to_vec()).unwrap();
        drop(job);
        let button = t("В PDF…", "Save PDF…");
        h.wait(t("Выбрать принтер…", "Choose printer…"));
        assert!(has_text(&h.draw(0.1, vec![]), button));
        h.click(button);
        let save = t("Сохранить новый файл", "Save new file");
        for path in [&old, &new] {
            if let Some(Dialog::SavePrint { selection, .. }) = &mut h.app.dialog {
                selection.inject(path.to_path_buf());
            } else {
                panic!("no dialog")
            }
            h.click(save);
            if path == &old {
                assert_eq!(std::fs::read(path).unwrap(), b"test");
                assert!(matches!(print_of(&h.app, pane), Some(PrintJob::Ready(_))));
                assert!(!new.exists());
            }
        }
        let result = std::fs::read(&new).unwrap();
        assert!(result.starts_with(b"%PDF-1.4"));
        assert!(result.ends_with(b"%%EOF\n"));
        assert!(result.windows(8).any(|s| s == b"/Count 2"));
        assert!(print_of(&h.app, pane).is_none());
        let (next, j, _s) = h.open();
        j.try_send(b"%PDF-1.7 untrusted".to_vec()).unwrap();
        drop(j);
        h.wait(t("Выбрать принтер…", "Choose printer…"));
        assert!(!has_text(&h.draw(0.1, vec![]), button));
        assert!(matches!(print_of(&h.app, next), Some(PrintJob::Ready(_))));
    }
}
