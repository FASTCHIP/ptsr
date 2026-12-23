#[path = "d5_print.rs"]
mod d5_print;

use super::tests::{click_text, fixture, frame, has_text, label};
use super::*;
use crate::{
    print::{
        Cancel, CancelEvent, CancelOutcome, Catalog, DirectoryBackend, JobEvent, JobId, JobState,
        MAX_JOB, PrintQueue, QueueBackend, QueueId, QueueInfo, QueueRefusal, Receipt,
    },
    rdp_view::PrintJob,
    state::{Content, RdpOnce},
};
use eframe::egui::{self, FullOutput, Pos2};
use ptsr_model::rdp::{PrintStage, PrintStageSender};
use ptsr_model::{Command, Event, Language, PaneId, ProfileMeta, Protocol, Stage};
use std::{
    collections::VecDeque,
    fs,
    path::PathBuf,
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
        mpsc::{Receiver, Sender, SyncSender, sync_channel},
    },
    time::Duration,
};

#[derive(Clone, Copy, PartialEq, Eq)]
enum Submit {
    Accept(JobId),
    Refuse,
    Unconfirmed,
    Block,
    Delayed(JobId),
    WrongQueue(JobId),
}

/// Independent queue simulator for the UI tests. It never touches a spooler,
/// printer, network or the built-in directory adapter.
struct Sim {
    info: QueueInfo,
    probes: AtomicUsize,
    probe: Mutex<Result<QueueInfo, QueueRefusal>>,
    submit: Mutex<Submit>,
    jobs: Mutex<Vec<Vec<u8>>>,
    events: Mutex<VecDeque<JobEvent>>,
    cancels: Mutex<VecDeque<CancelEvent>>,
    cancel_calls: Mutex<Vec<JobId>>,
    started: Mutex<Option<SyncSender<()>>>,
    done: Mutex<Option<SyncSender<()>>>,
    gate: Mutex<Option<Receiver<()>>>,
}

impl Sim {
    fn new(id: &str, name: &str, destination: &str, max_bytes: usize) -> Arc<Self> {
        let info = QueueInfo {
            id: QueueId::new(id),
            name: name.to_owned(),
            destination: destination.to_owned(),
            max_bytes,
        };
        Arc::new(Self {
            probe: Mutex::new(Ok(info.clone())),
            info,
            probes: AtomicUsize::new(0),
            submit: Mutex::new(Submit::Accept(42)),
            jobs: Mutex::new(Vec::new()),
            events: Mutex::new(VecDeque::new()),
            cancels: Mutex::new(VecDeque::new()),
            cancel_calls: Mutex::new(Vec::new()),
            started: Mutex::new(None),
            done: Mutex::new(None),
            gate: Mutex::new(None),
        })
    }

    /// A real worker that waits for the test's release before accepting.
    fn delayed(id: &str, name: &str, job: JobId) -> (Arc<Self>, Receiver<()>, SyncSender<()>) {
        let sim = Self::new(id, name, "sim://delayed", MAX_JOB);
        *sim.submit.lock().unwrap() = Submit::Delayed(job);
        let (started_tx, started) = sync_channel(1);
        let (release_tx, release) = sync_channel(1);
        *sim.started.lock().unwrap() = Some(started_tx);
        *sim.gate.lock().unwrap() = Some(release);
        (sim, started, release_tx)
    }

    fn accepting(id: &str, name: &str, destination: &str, job: JobId) -> Arc<Self> {
        let sim = Self::new(id, name, destination, MAX_JOB);
        *sim.submit.lock().unwrap() = Submit::Accept(job);
        sim
    }

    fn blocking(id: &str, name: &str) -> (Arc<Self>, Receiver<()>, Receiver<()>) {
        let sim = Self::new(id, name, "sim://blocking", MAX_JOB);
        *sim.submit.lock().unwrap() = Submit::Block;
        let (started_tx, started) = sync_channel(1);
        let (done_tx, done) = sync_channel(1);
        *sim.started.lock().unwrap() = Some(started_tx);
        *sim.done.lock().unwrap() = Some(done_tx);
        (sim, started, done)
    }

    fn jobs(&self) -> Vec<Vec<u8>> {
        self.jobs.lock().unwrap().clone()
    }

    fn probes(&self) -> usize {
        self.probes.load(Ordering::Relaxed)
    }

    fn cancel_calls(&self) -> Vec<JobId> {
        self.cancel_calls.lock().unwrap().clone()
    }

    fn set_probe(&self, result: Result<QueueInfo, QueueRefusal>) {
        *self.probe.lock().unwrap() = result;
    }

    fn set_submit(&self, behavior: Submit) {
        *self.submit.lock().unwrap() = behavior;
    }

    fn push_status(&self, event: JobEvent) {
        self.events.lock().unwrap().push_back(event);
    }

    fn push_cancel(&self, event: CancelEvent) {
        self.cancels.lock().unwrap().push_back(event);
    }
}

impl PrintQueue for Sim {
    fn info(&self) -> QueueInfo {
        self.info.clone()
    }

    fn synthetic(&self) -> bool {
        true
    }

    fn probe(&self) -> Result<QueueInfo, QueueRefusal> {
        self.probes.fetch_add(1, Ordering::Relaxed);
        self.probe.lock().unwrap().clone()
    }

    fn submit(&self, job: &[u8], cancel: &Cancel) -> Receipt {
        self.jobs.lock().unwrap().push(job.to_vec());
        let behavior = *self.submit.lock().unwrap();
        match behavior {
            Submit::Block => {
                if let Some(tx) = self.started.lock().unwrap().take() {
                    let _ = tx.send(());
                }
                while !cancel.is_cancelled() {
                    cancel.wait(Duration::from_millis(20));
                }
                if let Some(tx) = self.done.lock().unwrap().take() {
                    let _ = tx.send(());
                }
                Receipt::Unconfirmed
            }
            Submit::Accept(job) => Receipt::Accepted {
                queue: self.info.id.clone(),
                job,
            },
            Submit::Delayed(job) => {
                if let Some(tx) = self.started.lock().unwrap().take() {
                    let _ = tx.send(());
                }
                loop {
                    if cancel.is_cancelled() {
                        break Receipt::Unconfirmed;
                    }
                    let released = self
                        .gate
                        .lock()
                        .unwrap()
                        .as_ref()
                        .is_some_and(|rx| rx.try_recv().is_ok());
                    if released {
                        if let Some(tx) = self.done.lock().unwrap().take() {
                            let _ = tx.send(());
                        }
                        break Receipt::Accepted {
                            queue: self.info.id.clone(),
                            job,
                        };
                    }
                    std::thread::sleep(Duration::from_millis(5));
                }
            }
            Submit::Refuse => Receipt::Refused,
            Submit::Unconfirmed => Receipt::Unconfirmed,
            Submit::WrongQueue(job) => Receipt::Accepted {
                queue: QueueId::new("foreign"),
                job,
            },
        }
    }

    fn status(&self, job: JobId) -> Option<JobEvent> {
        let mut events = self.events.lock().unwrap();
        events.pop_front().or(Some(JobEvent {
            queue: self.info.id.clone(),
            job,
            state: JobState::Pending,
        }))
    }

    fn cancel(&self, job: JobId) -> CancelEvent {
        self.cancel_calls.lock().unwrap().push(job);
        self.cancels
            .lock()
            .unwrap()
            .pop_front()
            .unwrap_or(CancelEvent {
                queue: self.info.id.clone(),
                job,
                outcome: CancelOutcome::Cancelled,
            })
    }
}

impl Sim {
    // `status` above always returns Pending when no scripted event exists; this
    // keeps a delivery in the accepted-waiting state until the test decides.
}

struct FixedBackend {
    catalog: Catalog,
}

impl QueueBackend for FixedBackend {
    fn catalog(&self) -> Catalog {
        self.catalog.clone()
    }
}

fn backend(queues: Vec<Arc<dyn PrintQueue>>) -> Option<Arc<dyn QueueBackend>> {
    Some(Arc::new(FixedBackend {
        catalog: Catalog::from_queues(queues),
    }))
}

struct Harness {
    app: PtsrApp,
    ctx: egui::Context,
    /// Kept alive so the workspace event channel is never seen as closed.
    _events: Sender<Event>,
    commands: Receiver<Command>,
    profile: ProfileMeta,
    /// Monotonic frame time: egui refuses to move it backwards.
    now: f64,
}

impl Harness {
    fn new(lang: Language) -> Self {
        let (mut app, events, commands) = fixture();
        let ctx = egui::Context::default();
        ctx.enable_accesskit();
        frame(&mut app, &ctx, 0., vec![]);
        app.ws.snapshot.settings.language = lang;
        let mut profile = app.ws.snapshot.profiles[0].clone();
        profile.id = "print".into();
        profile.protocol = Protocol::Rdp;
        profile.port = Protocol::Rdp.default_port();
        profile.has_password = false;
        app.ws.snapshot.profiles.push(profile.clone());
        app.ws.pick(&profile.id);
        Self {
            app,
            ctx,
            _events: events,
            commands,
            profile,
            now: 0.,
        }
    }

    fn draw(&mut self, gap: f64, events: Vec<egui::Event>) -> FullOutput {
        self.now += gap;
        frame(&mut self.app, &self.ctx, self.now, events)
    }

    /// `click_text` starts 0.18 s before its nominal time and settles the
    /// layout; leave a wider gap so frame time stays monotonic.
    fn click(&mut self, name: &str) -> FullOutput {
        self.now += 0.25;
        let mut frame = click_text(&mut self.app, &self.ctx, self.now, name);
        // Let asynchronous catalogue and recheck replies reach the dialog.
        for _ in 0..200 {
            if !matches!(&self.app.dialog, Some(Dialog::ChoosePrinter { selection, .. }) if selection.awaiting_reply())
            {
                return frame;
            }
            std::thread::sleep(Duration::from_millis(5));
            frame = self.draw(0.01, vec![]);
        }
        panic!("printer dialog did not settle")
    }

    fn open(&mut self) -> (PaneId, SyncSender<Vec<u8>>, PrintStageSender) {
        self.app
            .ws
            .confirm_rdp_once(self.profile.clone(), RdpOnce::Print);
        loop {
            match self.commands.try_recv().expect("connect command") {
                Command::ConnectPrintOnce {
                    pane, job, stage, ..
                } => return (pane, job, stage),
                Command::SaveLayout(_) => {}
                _ => panic!("unexpected command while opening a print login"),
            }
        }
    }

    fn wait(&mut self, text: &str) -> FullOutput {
        for _ in 0..200 {
            let view = self.draw(0.01, vec![]);
            if has_text(&view, text) {
                return view;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        panic!("missing {text}");
    }

    /// Choose a queue by its stable-id label, probe, allow and send once.
    fn send_through_dialog(&mut self, lang: Language, queue: &str, payload: Vec<u8>) -> PaneId {
        let (pane, job, _stage) = self.open();
        job.try_send(payload).unwrap();
        drop(job);
        let t = |a, b| lang.text(a, b);
        let choose = t("Выбрать принтер…", "Choose printer…");
        self.wait(choose);
        self.click(choose);
        self.click(queue);
        self.click(t(
            "Проверить без отправки задания",
            "Check without sending job",
        ));
        self.wait(t("Очередь готова", "Queue ready"));
        self.click(t(
            "Разрешаю отправку в эту очередь",
            "I allow sending to this queue",
        ));
        self.click(t("Отправить один раз", "Send once"));
        assert!(
            self.app.dialog.is_none(),
            "the dialog closes after submission"
        );
        pane
    }
}

fn print_of(app: &PtsrApp, pane: PaneId) -> Option<&PrintJob> {
    let Content::Desktop(view) = &app.ws.tab(pane)?.content else {
        return None;
    };
    view.print.as_ref()
}

fn pointer(pos: Pos2, pressed: bool) -> Vec<egui::Event> {
    vec![
        egui::Event::PointerMoved(pos),
        egui::Event::PointerButton {
            pos,
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: egui::Modifiers::NONE,
        },
    ]
}

fn pending_text(lang: Language, job: JobId) -> String {
    match lang {
        Language::Ru => format!("Очередь приняла задание #{job}. Ожидание завершения…"),
        Language::En => format!("Queue accepted job #{job}. Waiting for completion…"),
    }
}

fn completed_text(lang: Language, job: JobId) -> String {
    match lang {
        Language::Ru => {
            format!(
                "Очередь сообщила о завершении задания #{job} (это не подтверждение физической печати)."
            )
        }
        Language::En => {
            format!("The queue reported completion of job #{job} (not proof of physical printing).")
        }
    }
}

fn cancelled_text(lang: Language, job: JobId) -> String {
    match lang {
        Language::Ru => format!("Очередь подтвердила отмену задания #{job}."),
        Language::En => format!("The queue confirmed cancellation of job #{job}."),
    }
}

fn queue_label(id: &str, name: &str) -> String {
    format!("{name} · {id}")
}

/// Drain layout/input traffic and return the last addressed printer revocation.
fn stop_printer(h: &mut Harness) -> Option<PaneId> {
    let mut found = None;
    while let Ok(command) = h.commands.try_recv() {
        if let Command::StopRdpPrinter { pane } = command {
            found = Some(pane);
        }
    }
    found
}

#[test]
fn same_named_queues_are_chosen_by_id_and_completion_is_addressed() {
    for lang in [Language::En, Language::Ru] {
        let mut h = Harness::new(lang);
        let alpha = Sim::accepting("q-alpha", "Front desk", "sim://alpha", 42);
        let beta = Sim::accepting("q-beta", "Front desk", "sim://beta", 42);
        h.app.print_backend = backend(vec![alpha.clone(), beta.clone()]);
        let (pane, job, _stage) = h.open();
        let payload = vec![1, 0, 255, 3, 10, 13];
        job.try_send(payload.clone()).unwrap();
        drop(job);
        let t = |a, b| lang.text(a, b);
        let choose = t("Выбрать принтер…", "Choose printer…");
        let view = h.wait(choose);
        assert!(has_text(&view, t("Задание печати", "Print job")));
        h.click(choose);
        let view = h.draw(0.1, vec![]);
        // Same display name, different stable ids; the destination and limit
        // are visible for each offered queue.
        assert!(has_text(&view, &queue_label("q-alpha", "Front desk")));
        assert!(has_text(&view, &queue_label("q-beta", "Front desk")));
        assert!(has_text(&view, "sim://alpha"));
        assert!(has_text(&view, "sim://beta"));
        assert!(has_text(&view, t("лимит", "limit")));
        assert!(
            has_text(&view, "qa@fixture.invalid:3389"),
            "the repeated-login destination is shown in full"
        );
        let send = t("Отправить один раз", "Send once");
        assert!(!has_text(&view, send));
        assert!(
            h.app
                .ws
                .group(pane)
                .and_then(|g| g.target.as_ref())
                .is_some_and(|target| target.host == "fixture.invalid"),
            "the full repeated-login destination is available"
        );

        // Select the second same-named queue by its stable id.
        h.click(&queue_label("q-beta", "Front desk"));
        let view = h.draw(0.1, vec![]);
        assert!(!has_text(&view, send));
        assert_eq!(
            (alpha.probes(), beta.probes()),
            (0, 0),
            "offering queues probed them without a click"
        );
        h.click(t(
            "Проверить без отправки задания",
            "Check without sending job",
        ));
        let view = h.wait(t("Очередь готова", "Queue ready"));
        assert!(has_text(&view, "q-beta"));
        assert!(has_text(&view, "sim://beta"));
        assert_eq!((alpha.probes(), beta.probes()), (0, 1));
        assert!(
            alpha.jobs().is_empty() && beta.jobs().is_empty(),
            "probe sent a job"
        );

        // Send is visible but inert until the explicit permission is ticked.
        h.click(send);
        h.draw(0.1, vec![]);
        assert!(matches!(h.app.dialog, Some(Dialog::ChoosePrinter { .. })));
        assert!(beta.jobs().is_empty(), "send without permission submitted");
        h.click(t(
            "Разрешаю отправку в эту очередь",
            "I allow sending to this queue",
        ));
        h.click(send);
        assert!(h.app.dialog.is_none());
        h.wait(&pending_text(lang, 42));
        assert!(has_text(&h.draw(0.1, vec![]), "q-beta"));
        assert!(alpha.jobs().is_empty());
        assert_eq!(beta.jobs(), vec![payload]);

        // A foreign completion (another job id) and a foreign queue report are
        // ignored: acceptance alone is still pending.
        beta.push_status(JobEvent {
            queue: QueueId::new("q-beta"),
            job: 777,
            state: JobState::Completed,
        });
        let view = h.draw(0.1, vec![]);
        assert!(has_text(&view, &pending_text(lang, 42)));
        assert!(!has_text(&view, &completed_text(lang, 42)));
        beta.push_status(JobEvent {
            queue: QueueId::new("q-alpha"),
            job: 42,
            state: JobState::Completed,
        });
        let view = h.draw(0.1, vec![]);
        assert!(has_text(&view, &pending_text(lang, 42)));
        assert!(!has_text(&view, &completed_text(lang, 42)));
        // Only the report naming this queue and job completes it.
        beta.push_status(JobEvent {
            queue: QueueId::new("q-beta"),
            job: 42,
            state: JobState::Completed,
        });
        let view = h.wait(&completed_text(lang, 42));
        assert!(has_text(
            &view,
            t(
                "не подтверждение физической печати",
                "not proof of physical printing"
            )
        ));
        assert!(
            !has_text(&view, choose),
            "completed job offered for another send"
        );
        h.click(t("Закрыть", "Dismiss"));
        h.draw(0.1, vec![]);
        assert!(print_of(&h.app, pane).is_none());
        assert_eq!(beta.jobs().len(), 1, "the job was replayed");
    }
}

#[test]
fn missing_backend_is_explicitly_unavailable_and_keeps_the_job() {
    for lang in [Language::En, Language::Ru] {
        let mut h = Harness::new(lang);
        assert!(h.app.print_backend.is_none());
        let (pane, job, _stage) = h.open();
        job.try_send(vec![1, 2, 3]).unwrap();
        drop(job);
        let t = |a, b| lang.text(a, b);
        let choose = t("Выбрать принтер…", "Choose printer…");
        h.wait(choose);
        h.click(choose);
        let view = h.draw(0.1, vec![]);
        assert!(has_text(
            &view,
            t(
                "Локальный backend очередей не подключён",
                "The local queue backend is not connected"
            )
        ));
        assert!(!has_text(
            &view,
            t(
                "Проверить без отправки задания",
                "Check without sending job"
            )
        ));
        assert!(!has_text(&view, t("Очередь готова", "Queue ready")));
        h.click(t("Отмена", "Cancel"));
        let view = h.draw(0.1, vec![]);
        assert!(h.app.dialog.is_none());
        assert!(has_text(&view, t("Задание печати", "Print job")));
        assert!(matches!(print_of(&h.app, pane), Some(PrintJob::Ready(_))));
    }
}

#[test]
fn stock_directory_backend_without_folder_is_unavailable() {
    let mut h = Harness::new(Language::En);
    let missing = tempfile::tempdir().unwrap();
    let root = missing.path().join("absent-queues");
    h.app.print_backend = Some(Arc::new(DirectoryBackend::new(root)));
    let (_pane, job, _stage) = h.open();
    job.try_send(vec![1]).unwrap();
    drop(job);
    let choose = "Choose printer…";
    h.wait(choose);
    h.click(choose);
    let view = h.draw(0.1, vec![]);
    assert!(has_text(
        &view,
        "The local queue backend is unavailable: its queue folder is missing or unreadable"
    ));
    assert!(!has_text(&view, "Check without sending job"));
}

#[test]
fn stock_directory_queue_is_used_through_the_normal_frames() {
    let root = tempfile::tempdir().unwrap();
    let queue_dir = root.path().join("office");
    fs::create_dir(&queue_dir).unwrap();
    fs::write(queue_dir.join("id"), "q-file").unwrap();
    fs::write(queue_dir.join("receiver"), "ptsr-prn-v1").unwrap();
    fs::write(queue_dir.join("name"), "Office queue").unwrap();

    let mut h = Harness::new(Language::En);
    h.app.print_backend = Some(Arc::new(DirectoryBackend::new(root.path())));
    let payload = vec![9, 0, 255, 13, 10, 7];
    let (pane, job, _stage) = h.open();
    job.try_send(payload.clone()).unwrap();
    drop(job);
    let choose = "Choose printer…";
    h.wait(choose);
    h.click(choose);
    let view = h.draw(0.1, vec![]);
    assert!(has_text(&view, "Office queue · q-file"));
    assert!(has_text(&view, "destination:"));
    h.click("Office queue · q-file");
    h.click("Check without sending job");
    let view = h.wait("Queue ready");
    assert!(has_text(&view, "q-file"));
    h.click("I allow sending to this queue");
    h.click("Send once");
    let view = h.wait("Queue accepted job #");
    assert!(has_text(&view, "Waiting for completion…"));
    assert!(has_text(&view, "q-file"));
    // Wait for the actual virtual receiver, not a status written by the test.
    for _ in 0..800 {
        if has_text(
            &h.draw(0.02, vec![]),
            "The queue reported completion of job #",
        ) {
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    h.wait("The queue reported completion of job #");
    let files: Vec<PathBuf> = fs::read_dir(&queue_dir)
        .unwrap()
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|e| e == "prn"))
        .collect();
    assert_eq!(files.len(), 1);
    assert_eq!(fs::read(&files[0]).unwrap(), payload);
    assert!(!files[0].with_extension("status").exists());
    assert!(has_text(
        &h.draw(0.1, vec![]),
        files[0].file_name().unwrap().to_str().unwrap()
    ));
    assert!(has_text(
        &h.draw(0.1, vec![]),
        "not proof of physical printing"
    ));
    h.click("Dismiss");
    h.draw(0.1, vec![]);
    assert!(print_of(&h.app, pane).is_none());
}

#[test]
fn small_limit_is_refused_before_taking_ready_and_another_queue_works() {
    for lang in [Language::En, Language::Ru] {
        let mut h = Harness::new(lang);
        let small = Sim::new("q-small", "Small", "sim://small", 2);
        let big = Sim::accepting("q-big", "Big", "sim://big", 77);
        h.app.print_backend = backend(vec![small.clone(), big.clone()]);
        let (pane, job, _stage) = h.open();
        job.try_send(vec![1, 2, 3]).unwrap();
        drop(job);
        let choose = lang.text("Выбрать принтер…", "Choose printer…");
        h.wait(choose);
        h.click(choose);
        h.click(&queue_label("q-small", "Small"));
        h.click(lang.text(
            "Проверить без отправки задания",
            "Check without sending job",
        ));
        let view = h.wait(match lang {
            Language::En => "The queue accepts at most 2 bytes; the job has 3 bytes",
            Language::Ru => "Очередь принимает не более 2 байт, задание — 3 байт",
        });
        assert!(has_text(
            &view,
            lang.text(
                "Ничего не отправлено; задание осталось в памяти.",
                "Nothing was sent; the job is still in memory."
            )
        ));
        assert!(!has_text(
            &view,
            lang.text("Отправить один раз", "Send once")
        ));
        assert!(small.jobs().is_empty());
        assert!(
            matches!(print_of(&h.app, pane), Some(PrintJob::Ready(bytes)) if bytes == &[1, 2, 3])
        );

        // Still in the same dialog: choose another queue, check it and send.
        h.click(&queue_label("q-big", "Big"));
        h.click(lang.text(
            "Проверить без отправки задания",
            "Check without sending job",
        ));
        h.wait(lang.text("Очередь готова", "Queue ready"));
        h.click(lang.text(
            "Разрешаю отправку в эту очередь",
            "I allow sending to this queue",
        ));
        h.click(lang.text("Отправить один раз", "Send once"));
        h.wait(&pending_text(lang, 77));
        assert_eq!(big.jobs(), vec![vec![1, 2, 3]]);
        assert!(small.jobs().is_empty());
        big.push_status(JobEvent {
            queue: QueueId::new("q-big"),
            job: 77,
            state: JobState::Completed,
        });
        h.wait(&completed_text(lang, 77));
        h.click(lang.text("Закрыть", "Dismiss"));
    }
}

#[test]
fn full_and_closed_queues_say_so_and_send_nothing() {
    for lang in [Language::En, Language::Ru] {
        for (refusal, message) in [
            (
                QueueRefusal::Full,
                lang.text(
                    "Очередь переполнена. Ничего не отправлено",
                    "The queue is full. Nothing was sent",
                ),
            ),
            (
                QueueRefusal::Closed,
                lang.text(
                    "Очередь закрыта. Ничего не отправлено",
                    "The queue is closed. Nothing was sent",
                ),
            ),
        ] {
            let mut h = Harness::new(lang);
            let sim = Sim::accepting("q-x", "Queue X", "sim://x", 42);
            sim.set_probe(Err(refusal));
            h.app.print_backend = backend(vec![sim.clone()]);
            let (pane, job, _stage) = h.open();
            job.try_send(vec![1, 2]).unwrap();
            drop(job);
            let choose = lang.text("Выбрать принтер…", "Choose printer…");
            h.wait(choose);
            h.click(choose);
            h.click(&queue_label("q-x", "Queue X"));
            h.click(lang.text(
                "Проверить без отправки задания",
                "Check without sending job",
            ));
            let view = h.wait(message);
            assert!(!has_text(
                &view,
                lang.text("Отправить один раз", "Send once")
            ));
            assert!(sim.jobs().is_empty());
            assert!(matches!(print_of(&h.app, pane), Some(PrintJob::Ready(_))));
            h.click(lang.text("Отмена", "Cancel"));
        }
    }
}

#[test]
fn vanished_queue_is_not_replaced_by_a_same_named_one() {
    for lang in [Language::En, Language::Ru] {
        let mut h = Harness::new(lang);
        let gone = Sim::accepting("q-one", "Front desk", "sim://one", 1);
        let other = Sim::accepting("q-two", "Front desk", "sim://two", 2);
        h.app.print_backend = backend(vec![gone.clone(), other.clone()]);
        let (pane, job, _stage) = h.open();
        job.try_send(vec![4, 5, 6]).unwrap();
        drop(job);
        let choose = lang.text("Выбрать принтер…", "Choose printer…");
        h.wait(choose);
        h.click(choose);
        h.click(&queue_label("q-one", "Front desk"));
        h.click(lang.text(
            "Проверить без отправки задания",
            "Check without sending job",
        ));
        h.wait(lang.text("Очередь готова", "Queue ready"));
        h.click(lang.text(
            "Разрешаю отправку в эту очередь",
            "I allow sending to this queue",
        ));

        // The chosen queue disappears after the check, before the Send click.
        gone.set_probe(Err(QueueRefusal::Unavailable));
        h.click(lang.text("Отправить один раз", "Send once"));
        h.wait(lang.text(
            "Выбранная очередь исчезла или изменилась. Задание осталось в памяти; выберите и проверьте очередь заново.",
            "The chosen queue disappeared or changed. The job is still in memory; choose and check a queue again.",
        ));
        assert!(matches!(h.app.dialog, Some(Dialog::ChoosePrinter { .. })));
        assert!(
            matches!(print_of(&h.app, pane), Some(PrintJob::Ready(bytes)) if bytes == &[4, 5, 6])
        );
        assert!(gone.jobs().is_empty() && other.jobs().is_empty());

        // Explicitly choose the other same-named queue and send there.
        h.click(&queue_label("q-two", "Front desk"));
        h.click(lang.text(
            "Проверить без отправки задания",
            "Check without sending job",
        ));
        h.wait(lang.text("Очередь готова", "Queue ready"));
        h.click(lang.text(
            "Разрешаю отправку в эту очередь",
            "I allow sending to this queue",
        ));
        h.click(lang.text("Отправить один раз", "Send once"));
        h.wait(&pending_text(lang, 2));
        assert_eq!(other.jobs(), vec![vec![4, 5, 6]]);
        assert!(gone.jobs().is_empty());
        other.push_status(JobEvent {
            queue: QueueId::new("q-two"),
            job: 2,
            state: JobState::Completed,
        });
        h.wait(&completed_text(lang, 2));
        h.click(lang.text("Закрыть", "Dismiss"));
    }
}

#[test]
fn accepted_job_can_be_cancelled_in_the_queue_with_its_outcome() {
    for lang in [Language::En, Language::Ru] {
        let mut h = Harness::new(lang);
        let sim = Sim::accepting("q-a", "Lab", "sim://lab", 42);
        h.app.print_backend = backend(vec![sim.clone()]);
        let pane = h.send_through_dialog(lang, &queue_label("q-a", "Lab"), vec![1, 2]);
        h.wait(&pending_text(lang, 42));
        h.click(lang.text("Отменить в очереди", "Cancel in queue"));
        // The queue answers for the addressed job id.
        h.wait(&cancelled_text(lang, 42));
        assert_eq!(sim.cancel_calls(), vec![42]);
        assert!(has_text(&h.draw(0.1, vec![]), "q-a"));
        h.click(lang.text("Закрыть", "Dismiss"));
        assert!(print_of(&h.app, pane).is_none());
        assert_eq!(sim.jobs().len(), 1, "cancelled job was not replayed");
    }
}

#[test]
fn late_cancellation_keeps_tracking_until_the_queue_reports_completion() {
    for lang in [Language::En, Language::Ru] {
        let mut h = Harness::new(lang);
        let sim = Sim::accepting("q-a", "Lab", "sim://lab", 42);
        sim.push_cancel(CancelEvent {
            queue: QueueId::new("q-a"),
            job: 42,
            outcome: CancelOutcome::TooLate,
        });
        h.app.print_backend = backend(vec![sim.clone()]);
        let _pane = h.send_through_dialog(lang, &queue_label("q-a", "Lab"), vec![1]);
        h.wait(&pending_text(lang, 42));
        h.click(lang.text("Отменить в очереди", "Cancel in queue"));
        let view = h.wait(lang.text(
            "Очередь не подтвердила отмену: задание #42 уже в работе",
            "The queue did not confirm cancellation: job #42 is already in progress",
        ));
        assert!(has_text(&view, &pending_text(lang, 42)));
        assert!(has_text(&view, lang.text("Закрыть", "Dismiss")));
        sim.push_status(JobEvent {
            queue: QueueId::new("q-a"),
            job: 42,
            state: JobState::Completed,
        });
        let view = h.wait(&completed_text(lang, 42));
        assert!(!has_text(
            &view,
            lang.text("Очередь не подтвердила отмену", "does not confirm")
        ));
        h.click(lang.text("Закрыть", "Dismiss"));
    }
}

#[test]
fn refusal_unconfirmed_and_foreign_acceptance_receipts_are_not_acceptance() {
    for lang in [Language::En, Language::Ru] {
        for (behavior, expected) in [
            (
                Submit::Refuse,
                lang.text("Очередь отклонила задание", "Queue rejected job"),
            ),
            (
                Submit::Unconfirmed,
                lang.text(
                    "Доставка не подтверждена. Повтора не будет.",
                    "Delivery unconfirmed. No retry.",
                ),
            ),
            (
                Submit::WrongQueue(42),
                lang.text(
                    "Доставка не подтверждена. Повтора не будет.",
                    "Delivery unconfirmed. No retry.",
                ),
            ),
        ] {
            let mut h = Harness::new(lang);
            let sim = Sim::accepting("q-r", "Lab", "sim://lab", 42);
            sim.set_submit(behavior);
            h.app.print_backend = backend(vec![sim.clone()]);
            let pane = h.send_through_dialog(lang, &queue_label("q-r", "Lab"), vec![1, 2]);
            let view = h.wait(expected);
            assert!(!has_text(&view, &pending_text(lang, 42)));
            assert!(!has_text(
                &view,
                lang.text("Очередь приняла задание", "Queue accepted job")
            ));
            assert_eq!(sim.jobs(), vec![vec![1, 2]], "receipt changed the sent job");
            // Nothing accepted means nothing to poll or cancel and no retry.
            let view = h.draw(0.1, vec![]);
            assert!(has_text(&view, expected));
            assert!(!has_text(
                &view,
                lang.text("Отменить в очереди", "Cancel in queue")
            ));
            h.click(lang.text("Закрыть", "Dismiss"));
            assert!(print_of(&h.app, pane).is_none());
            assert_eq!(sim.jobs().len(), 1);
        }
    }
}

#[test]
fn submission_interrupt_releases_a_real_waiting_worker_without_retry() {
    for lang in [Language::En, Language::Ru] {
        let mut h = Harness::new(lang);
        let (sim, started, done) = Sim::blocking("q-slow", "Slow");
        h.app.print_backend = backend(vec![sim.clone()]);
        let (pane, job, _stage) = h.open();
        job.try_send(vec![8, 9]).unwrap();
        drop(job);
        let t = |a, b| lang.text(a, b);
        let choose = t("Выбрать принтер…", "Choose printer…");
        h.wait(choose);
        h.click(choose);
        h.click(&queue_label("q-slow", "Slow"));
        h.click(t(
            "Проверить без отправки задания",
            "Check without sending job",
        ));
        h.wait(t("Очередь готова", "Queue ready"));
        h.click(t(
            "Разрешаю отправку в эту очередь",
            "I allow sending to this queue",
        ));
        h.click(t("Отправить один раз", "Send once"));
        started
            .recv_timeout(Duration::from_secs(2))
            .expect("adapter worker started");
        let view = h.draw(0.1, vec![]);
        assert!(has_text(
            &view,
            t(
                "Передача задания в очередь…",
                "Submitting the job to the queue…"
            )
        ));
        h.click(t("Прервать", "Interrupt"));
        let unconfirmed = t(
            "Доставка не подтверждена. Повтора не будет.",
            "Delivery unconfirmed. No retry.",
        );
        let view = h.draw(0.1, vec![]);
        assert!(has_text(&view, unconfirmed));
        done.recv_timeout(Duration::from_secs(2))
            .expect("real waiting worker woke after interrupt");
        assert_eq!(sim.jobs(), vec![vec![8, 9]]);
        h.click(t("Закрыть", "Dismiss"));
        h.draw(0.1, vec![]);
        assert_eq!(sim.jobs().len(), 1, "interrupted job was retried");
        assert!(print_of(&h.app, pane).is_none());
    }
}

#[test]
fn stages_are_distinct_and_revocation_is_reported_by_the_rdp_worker() {
    let mut h = Harness::new(Language::En);
    let (pane, job, stage) = h.open();
    let view = h.draw(0.1, vec![]);
    assert!(has_text(&view, "Negotiating the print channel…"));
    stage.try_send(PrintStage::Confirmed).unwrap();
    let view = h.draw(0.1, vec![]);
    assert!(has_text(
        &view,
        "The server confirmed the printer device; waiting for a job…"
    ));
    stage.try_send(PrintStage::CapabilityMissing).unwrap();
    let view = h.draw(0.1, vec![]);
    assert!(has_text(
        &view,
        "The server did not offer printer support; no job will be accepted without a new capability."
    ));
    // The grant is still present; a later capability set may recover it.
    stage.try_send(PrintStage::Confirmed).unwrap();
    let view = h.draw(0.1, vec![]);
    assert!(has_text(
        &view,
        "The server confirmed the printer device; waiting for a job…"
    ));
    assert!(matches!(print_of(&h.app, pane), Some(PrintJob::Waiting(_))));

    // Revocation is an addressed RDP command, not just dropping the receiver.
    h.click("Revoke receipt");
    assert_eq!(
        stop_printer(&mut h),
        Some(pane),
        "revocation must reach the RDP worker before CREATE/WRITE"
    );
    assert!(matches!(print_of(&h.app, pane), Some(PrintJob::Waiting(_))));
    stage.try_send(PrintStage::Revoked).unwrap();
    let view = h.wait("Receipt revoked.");
    assert!(!has_text(&view, "Waiting for a job…"));
    assert!(job.try_send(vec![1]).is_err());
    assert!(print_of(&h.app, pane).is_none());
}

#[test]
fn refusal_and_connection_loss_are_different_notices() {
    // Device refused by the server.
    let mut h = Harness::new(Language::En);
    let (pane, job, stage) = h.open();
    h.draw(0.1, vec![]);
    stage.try_send(PrintStage::Refused).unwrap();
    let view = h.wait("The server refused the printer device.");
    assert!(job.try_send(vec![1]).is_err());
    assert!(print_of(&h.app, pane).is_none());
    drop(view);

    // Link lost while the receiver was still waiting.
    let mut h = Harness::new(Language::En);
    let (pane, job, stage) = h.open();
    h.draw(0.1, vec![]);
    h.app.ws.event(Event::State {
        pane,
        stage: Stage::Failed,
        message: "link lost".into(),
    });
    drop(job);
    drop(stage);
    let view = h.wait("Connection lost: no job received.");
    assert!(has_text(&view, "RDP ·"));
    assert!(print_of(&h.app, pane).is_none());

    // A receiver closed while the session itself is alive is another notice.
    let mut h = Harness::new(Language::En);
    let (_pane, job, _stage) = h.open();
    h.draw(0.1, vec![]);
    drop(job);
    h.wait("The receiver was closed before a job arrived.");
}

#[test]
fn cancel_waits_for_the_worker_and_a_different_pane_is_not_touched() {
    let mut h = Harness::new(Language::En);
    let (a, job_a, stage_a) = h.open();
    let (b, job_b, stage_b) = h.open();
    assert_ne!(a, b);
    h.app.ws.set_active(Some(a));
    let view = h.wait("Revoke receipt");
    let pos = label(&view, "Revoke receipt");
    h.draw(0.02, pointer(pos, true));
    // The active pane changes while the primary button is still held.
    h.app.ws.set_active(Some(b));
    h.draw(0.02, vec![]);
    h.draw(0.02, pointer(pos, false));
    assert!(
        matches!(print_of(&h.app, a), Some(PrintJob::Waiting(_))),
        "a release in another pane revoked the first pane"
    );
    assert!(matches!(print_of(&h.app, b), Some(PrintJob::Waiting(_))));
    assert!(
        !h.commands
            .try_iter()
            .any(|c| matches!(c, Command::StopRdpPrinter { .. })),
        "a stale release sent a revocation"
    );

    // A fresh click on the shown pane reaches only that pane.
    h.click("Revoke receipt");
    assert_eq!(
        stop_printer(&mut h),
        Some(b),
        "the click did not address pane B"
    );
    stage_b.try_send(PrintStage::Revoked).unwrap();
    let view = h.draw(0.1, vec![]);
    assert!(has_text(&view, "Receipt revoked."));
    assert!(
        job_b.try_send(vec![3]).is_err(),
        "pane B receiver was not released"
    );
    job_a.try_send(vec![1]).unwrap();
    h.app.ws.set_active(Some(a));
    let view = h.draw(0.1, vec![]);
    assert!(has_text(&view, "Print job: 1 bytes"));
    assert!(matches!(print_of(&h.app, a), Some(PrintJob::Ready(_))));
    drop(stage_a);
}

// ---------------------------------------------------------------------------
// Two panes, a lost link and recovery after a real waiting worker.
// ---------------------------------------------------------------------------

#[test]
fn two_panes_keep_wrong_and_correct_receipts_apart() {
    let mut h = Harness::new(Language::En);
    let qa = Sim::accepting("q-a", "Shared", "sim://a", 7);
    let qb = Sim::accepting("q-b", "Shared", "sim://b", 8);
    h.app.print_backend = backend(vec![qa.clone(), qb.clone()]);

    let a = h.send_through_dialog(Language::En, &queue_label("q-a", "Shared"), vec![1]);
    h.wait(&pending_text(Language::En, 7));
    let b = h.send_through_dialog(Language::En, &queue_label("q-b", "Shared"), vec![2]);
    h.wait(&pending_text(Language::En, 8));
    assert_ne!(a, b);

    // Pane A receives a completion for job 7 from queue B and one for job 8
    // from queue A: both are foreign addressed receipts and change nothing.
    h.app.ws.set_active(Some(a));
    qa.push_status(JobEvent {
        queue: QueueId::new("q-b"),
        job: 7,
        state: JobState::Completed,
    });
    qa.push_status(JobEvent {
        queue: QueueId::new("q-a"),
        job: 8,
        state: JobState::Completed,
    });
    let view = h.draw(0.1, vec![]);
    assert!(has_text(&view, &pending_text(Language::En, 7)));
    assert!(!has_text(&view, &completed_text(Language::En, 7)));
    assert!(has_text(&view, "q-a"));

    // Pane B is still waiting for its own job 8.
    h.app.ws.set_active(Some(b));
    let view = h.draw(0.1, vec![]);
    assert!(has_text(&view, &pending_text(Language::En, 8)));
    assert!(!has_text(&view, &completed_text(Language::En, 8)));

    // A's own receipt completes only A; B remains pending until its own one.
    qa.push_status(JobEvent {
        queue: QueueId::new("q-a"),
        job: 7,
        state: JobState::Completed,
    });
    h.app.ws.set_active(Some(a));
    h.wait(&completed_text(Language::En, 7));
    h.app.ws.set_active(Some(b));
    let view = h.draw(0.1, vec![]);
    assert!(has_text(&view, &pending_text(Language::En, 8)));
    assert!(!has_text(&view, &completed_text(Language::En, 8)));
    qb.push_status(JobEvent {
        queue: QueueId::new("q-b"),
        job: 8,
        state: JobState::Completed,
    });
    h.wait(&completed_text(Language::En, 8));
    h.click("Dismiss");
}

#[test]
fn delivery_survives_link_loss_and_completes_when_the_waiting_worker_answers() {
    for lang in [Language::En, Language::Ru] {
        let mut h = Harness::new(lang);
        let (sim, started, release) = Sim::delayed("q-delay", "Delayed", 55);
        h.app.print_backend = backend(vec![sim.clone()]);
        let pane = h.send_through_dialog(lang, &queue_label("q-delay", "Delayed"), vec![1, 2, 3]);
        started
            .recv_timeout(Duration::from_secs(2))
            .expect("real worker is waiting for the queue receipt");
        let t = |a, b| lang.text(a, b);
        let view = h.draw(0.1, vec![]);
        assert!(has_text(
            &view,
            t(
                "Передача задания в очередь…",
                "Submitting the job to the queue…"
            )
        ));

        // The RDP link dies while the local worker has not answered yet. The
        // local queue delivery is not cancelled and never replayed.
        h.app.ws.event(Event::State {
            pane,
            stage: Stage::Failed,
            message: "link lost".into(),
        });
        let view = h.draw(0.1, vec![]);
        assert!(has_text(
            &view,
            t(
                "Передача задания в очередь…",
                "Submitting the job to the queue…"
            )
        ));
        assert!(sim.jobs() == vec![vec![1, 2, 3]]);

        // The waiting worker answers after the link is gone.
        release.send(()).unwrap();
        let view = h.wait(&pending_text(lang, 55));
        assert!(has_text(&view, "q-delay"));
        sim.push_status(JobEvent {
            queue: QueueId::new("q-delay"),
            job: 55,
            state: JobState::Completed,
        });
        h.wait(&completed_text(lang, 55));
        assert_eq!(sim.jobs().len(), 1, "delivery was replayed after link loss");
        h.click(t("Закрыть", "Dismiss"));
    }
}

#[test]
fn d5_detach_before_receipt_does_not_withdraw_or_replay() {
    let mut h = Harness::new(Language::En);
    let (sim, started, release) = Sim::delayed("Q2", "Lab", 71);
    let (completed, done) = sync_channel(1);
    *sim.done.lock().unwrap() = Some(completed);
    h.app.print_backend = backend(vec![sim.clone()]);
    let pane = h.send_through_dialog(Language::En, "Lab · Q2", vec![0, 7]);
    started.recv_timeout(Duration::from_secs(2)).unwrap();
    h.app.ws.event(Event::State {
        pane,
        stage: Stage::Failed,
        message: "lost".into(),
    });
    let view = h.wait("Stop waiting");
    assert!(!has_text(&view, "Queue accepted"));
    h.click("Stop waiting");
    h.wait("Stopped waiting. Outcome unknown");
    h.app.ws.reconnect_rdp(pane);
    let replacement = h.app.ws.active.unwrap();
    assert_ne!(replacement, pane);
    assert!(
        h.commands
            .try_iter()
            .any(|cmd| matches!(cmd, Command::ConnectChecked { pane, .. } if pane == replacement))
    );
    release.send(()).unwrap();
    done.recv_timeout(Duration::from_secs(2)).unwrap();
    let view = h.draw(0.1, vec![]);
    assert!(print_of(&h.app, replacement).is_none());
    assert!(!has_text(&view, "Queue accepted job #71"));
    assert_eq!(sim.jobs(), vec![vec![0, 7]]);
    assert!(sim.cancel_calls().is_empty());
}

#[test]
fn d5_no_reply_leave_without_cancel_and_reconnect() {
    for lang in [Language::En, Language::Ru] {
        let mut h = Harness::new(lang);
        let sim = Sim::accepting("q2", "Lab", "sim://lab", 27);
        h.app.print_backend = backend(vec![sim.clone()]);
        let pane = h.send_through_dialog(lang, "Lab · q2", vec![4, 0, 255]);
        h.wait(&pending_text(lang, 27));
        h.app.ws.event(Event::State {
            pane,
            stage: Stage::Failed,
            message: "lost".into(),
        });
        h.wait(lang.text("Исход неизвестен", "Outcome unknown"));
        h.click(lang.text("Прекратить ожидание", "Stop waiting"));
        assert!(print_of(&h.app, pane).is_none());
        h.wait(lang.text("Ожидание остановлено", "Stopped waiting"));
        h.app.ws.reconnect_rdp(pane);
        let mut fresh = None;
        while let Ok(command) = h.commands.try_recv() {
            match command {
                Command::ConnectChecked { pane, .. } => fresh = Some(pane),
                Command::ConnectPrintOnce { .. } => panic!("inherited grant"),
                _ => {}
            }
        }
        let new_pane = fresh.unwrap();
        assert_ne!(pane, new_pane);
        assert!(print_of(&h.app, new_pane).is_none());
        assert_eq!(sim.jobs(), vec![vec![4, 0, 255]]);
        assert!(sim.cancel_calls().is_empty());
    }
}

#[test]
fn connection_loss_then_reconnect_has_no_printer_and_a_fresh_login_recovers() {
    let mut h = Harness::new(Language::En);
    let sim = Sim::accepting("q-a", "Lab", "sim://lab", 42);
    h.app.print_backend = backend(vec![sim.clone()]);
    let (pane, job, stage) = h.open();
    h.draw(0.1, vec![]);
    h.app.ws.event(Event::State {
        pane,
        stage: Stage::Failed,
        message: "link lost".into(),
    });
    drop(job);
    drop(stage);
    h.wait("Connection lost: no job received.");
    assert!(print_of(&h.app, pane).is_none());

    // Reconnect is a normal login for the same pane id; it never inherits the
    // lost print grant.
    h.app.ws.set_active(Some(pane));
    h.app.ws.reconnect_rdp(pane);
    let mut fresh = None;
    while let Ok(command) = h.commands.try_recv() {
        match command {
            Command::ConnectChecked { pane: id, .. } => fresh = Some(id),
            Command::ConnectPrintOnce { .. } => panic!("reconnect inherited a printer grant"),
            _ => {}
        }
    }
    assert_ne!(fresh, Some(pane));
    let fresh = fresh.expect("replacement pane");
    assert!(print_of(&h.app, fresh).is_none());

    // A new explicit print login, queue choice and consent work again.
    let p = h.send_through_dialog(Language::En, &queue_label("q-a", "Lab"), vec![6]);
    h.wait(&pending_text(Language::En, 42));
    sim.push_status(JobEvent {
        queue: QueueId::new("q-a"),
        job: 42,
        state: JobState::Completed,
    });
    let view = h.wait(&completed_text(Language::En, 42));
    assert!(has_text(&view, "ID q-a"));
    assert_eq!(sim.jobs(), vec![vec![6]]);
    h.click("Dismiss");
    assert!(print_of(&h.app, p).is_none());
    let _ = pane;
}

#[test]
fn choosing_a_queue_is_discarded_when_another_pane_becomes_active() {
    let mut h = Harness::new(Language::En);
    let sim = Sim::accepting("q-a", "Lab", "sim://lab", 42);
    h.app.print_backend = backend(vec![sim.clone()]);
    let (pane, job, _stage) = h.open();
    let (other, job_b, _stage_b) = h.open();
    assert_ne!(pane, other);
    h.app.ws.set_active(Some(pane));
    job.try_send(vec![1, 2]).unwrap();
    drop(job);
    let choose = "Choose printer…";
    h.wait(choose);
    h.click(choose);
    h.draw(0.1, vec![]);
    assert!(matches!(
        h.app.dialog,
        Some(Dialog::ChoosePrinter { pane: p, .. }) if p == pane
    ));

    // Leaving the pane discards the selection before anything could be sent.
    h.app.ws.set_active(Some(other));
    let view = h.draw(0.1, vec![]);
    assert!(h.app.dialog.is_none());
    assert!(!has_text(&view, "Choose print queue"));

    // Returning shows the untouched local job and no reopened dialog.
    h.app.ws.set_active(Some(pane));
    let view = h.draw(0.1, vec![]);
    assert!(!has_text(&view, "Choose print queue"));
    assert!(has_text(&view, "Print job: 2 bytes"));
    assert!(sim.jobs().is_empty());
    job_b.try_send(vec![9]).unwrap();
}
