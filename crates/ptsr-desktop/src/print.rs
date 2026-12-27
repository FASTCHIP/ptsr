//! Queue choice and one-shot delivery of a collected PRN1 print job.
//!
//! The bytes arrive through the RDP printer channel and live only in this
//! pane's memory. On explicit choice the stock [`QueueBackend`] offers
//! virtual PRN printers and, on Windows, local system queues.
//! Delivery happens only after the person chooses one offered queue,
//! checks it without sending a document, and explicitly allows one submission.
//!
//! Acceptance, completion and cancellation are separate facts. Only a receipt
//! naming this queue and a non-zero job id is shown as acceptance; acceptance
//! is not proof of printing. A final disposition is shown only when the queue
//! reports it for the same queue and job id.
#![forbid(unsafe_code)]

#[cfg(target_os = "linux")]
pub(crate) mod cups;
pub(crate) mod pdf;
mod preview;
pub(crate) fn can_export(data: &[u8]) -> bool {
    preview::layout(data).is_some()
}
mod queue;
pub(crate) mod spool;
#[cfg(any(windows, test))]
pub(crate) mod system;
#[cfg(test)]
mod system_tests;
#[cfg(test)]
mod tests;

use eframe::egui::{self, Ui};
use ptsr_model::Language;
use std::{
    sync::Arc,
    sync::mpsc::{Receiver, TryRecvError, sync_channel},
    time::{Duration, Instant},
};

#[cfg(test)]
pub(crate) use queue::JobEvent;
pub(crate) use queue::{
    Cancel, CancelEvent, CancelOutcome, Catalog, DirectoryBackend, JobId, JobState, MAX_JOB,
    PrintQueue, QueueBackend, QueueId, QueueInfo, QueueRefusal, Receipt, UnavailableReason,
};

/// Run one bounded background operation. A full or dropped receiver never
/// blocks the worker: the single slot is only read by the UI that started it.
fn worker<T: Send + 'static>(
    name: &str,
    task: impl FnOnce() -> T + Send + 'static,
) -> Option<Receiver<T>> {
    let (tx, rx) = sync_channel(1);
    std::thread::Builder::new()
        .name(name.to_owned())
        .spawn(move || {
            let _ = tx.send(task());
        })
        .ok()?;
    Some(rx)
}

/// Why a chosen queue cannot receive the job right now. Every variant leaves
/// the document in the pane (`Ready`); nothing was handed to a queue.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SelectionFailure {
    Probe(QueueRefusal),
    TooLarge {
        max: usize,
        job: usize,
    },
    /// The queue disappeared or another queue now answers at its destination.
    Changed,
    /// No valid check and explicit permission are present.
    NotConfirmed,
    /// The local submission could not be started at all.
    NotStarted,
    UnsupportedText,
}

impl SelectionFailure {
    pub(crate) fn message(self, lang: Language) -> String {
        let t = |a, b| lang.text(a, b);
        match self {
            Self::UnsupportedText => t(
                "Нужен текст UTF-8 (ASCII и русские буквы) без команд, до 8 страниц по 48 строк, до 72 знаков в строке. Задание осталось в памяти.",
                "Plain UTF-8 text (ASCII and Russian letters) without commands required. Up to 8 pages of 48 lines, 72 characters per line. Job kept in memory.",
            )
            .to_owned(),
            Self::Probe(QueueRefusal::Unavailable) => t(
                "Очередь недоступна или не принимает такие задания. Ничего не отправлено; задание осталось в памяти.",
                "Queue unavailable or incompatible. Nothing was sent; the job is still in memory.",
            )
            .to_owned(),
            Self::Probe(QueueRefusal::Closed) => t(
                "Очередь закрыта. Ничего не отправлено; задание осталось в памяти.",
                "The queue is closed. Nothing was sent; the job is still in memory.",
            )
            .to_owned(),
            Self::Probe(QueueRefusal::Full) => t(
                "Очередь переполнена. Ничего не отправлено; задание осталось в памяти.",
                "The queue is full. Nothing was sent; the job is still in memory.",
            )
            .to_owned(),
            Self::TooLarge { max, job } => match lang {
                Language::Ru => format!(
                    "Очередь принимает не более {max} байт, задание — {job} байт. Ничего не отправлено; задание осталось в памяти."
                ),
                Language::En => format!(
                    "The queue accepts at most {max} bytes; the job has {job} bytes. Nothing was sent; the job is still in memory."
                ),
            },
            Self::Changed => t(
                "Выбранная очередь исчезла или изменилась. Задание осталось в памяти; выберите и проверьте очередь заново.",
                "The chosen queue disappeared or changed. The job is still in memory; choose and check a queue again.",
            )
            .to_owned(),
            Self::NotConfirmed => t(
                "Отправка не разрешена. Ничего не отправлено; задание осталось в памяти.",
                "Sending is not allowed. Nothing was sent; the job is still in memory.",
            )
            .to_owned(),
            Self::NotStarted => t(
                "Не удалось начать передачу. Ничего не отправлено; задание осталось в памяти.",
                "The submission could not be started. Nothing was sent; the job is still in memory.",
            )
            .to_owned(),
        }
    }
}

struct Checked {
    index: usize,
    /// The exact object that was probed. No name lookup can replace it.
    queue: Arc<dyn PrintQueue>,
    info: QueueInfo,
}

type CheckInFlight = (
    usize,
    Arc<dyn PrintQueue>,
    Receiver<Result<QueueInfo, QueueRefusal>>,
);

/// One queue-selection dialog. Consent is never preselected and never saved:
/// it lasts for the single submission of the job shown in this dialog.
pub(crate) struct Selection {
    catalog: Catalog,
    loading: Option<Receiver<Catalog>>,
    verifying: Option<Receiver<Result<QueueInfo, QueueRefusal>>>,
    chosen: Option<usize>,
    checking: Option<CheckInFlight>,
    checked: Option<Checked>,
    consent: bool,
    preview: Option<usize>,
    failure: Option<SelectionFailure>,
}

impl Default for Selection {
    fn default() -> Self {
        Self::new(Catalog::default())
    }
}

impl Selection {
    pub(crate) fn load(backend: Option<Arc<dyn QueueBackend>>) -> Self {
        let Some(backend) = backend else {
            return Self::default();
        };
        let mut selection = Self::new(Catalog::unavailable(UnavailableReason::RootUnavailable));
        selection.loading = worker("ptsr-print-catalog", move || backend.catalog());
        selection
    }

    pub(crate) fn new(catalog: Catalog) -> Self {
        Self {
            catalog,
            loading: None,
            verifying: None,
            chosen: None,
            checking: None,
            checked: None,
            consent: false,
            preview: None,
            failure: None,
        }
    }

    /// Draw the dialog. Returns true only when the person pressed
    /// "Send once" for the checked queue with explicit consent ticked and the
    /// job size fits the queue's reported limit.
    pub(crate) fn ui(&mut self, ui: &mut Ui, lang: Language, size: usize) -> bool {
        let t = |a, b| lang.text(a, b);
        ui.heading(t("Выбор очереди печати", "Choose print queue"));
        ui.label(format!("PRN1 · {size} {}", t("байт", "bytes")));
        ui.label(t(
            "Данные сервера не проверены. Отправка необратима; подтверждение очереди не доказывает печать.",
            "Server data is untrusted. Submission cannot be undone; queue acceptance does not prove printing.",
        ));

        if let Some(rx) = self.loading.take() {
            match rx.try_recv() {
                Ok(catalog) => self.catalog = catalog,
                Err(TryRecvError::Disconnected) => (),
                Err(TryRecvError::Empty) => {
                    self.loading = Some(rx);
                    ui.spinner();
                    ui.small(t("Получение списка очередей…", "Loading queues…"));
                    return false;
                }
            }
        }
        if let Some(rx) = self.verifying.take() {
            let result = match rx.try_recv() {
                Ok(result) => result,
                Err(TryRecvError::Disconnected) => Err(QueueRefusal::Unavailable),
                Err(TryRecvError::Empty) => {
                    self.verifying = Some(rx);
                    ui.spinner();
                    ui.small(t("Повторная проверка очереди…", "Rechecking queue…"));
                    return false;
                }
            };
            if self.preflight(size, result) {
                return true;
            }
        }

        // A probe started by the previous click. Switching queues is disabled
        // while it runs, and a result for anything but the shown choice is
        // discarded instead of being inherited by another queue.
        if let Some((index, queue, rx)) = self.checking.take() {
            match rx.try_recv() {
                Ok(result) => {
                    if self.chosen == Some(index) {
                        match result {
                            Ok(info) if info == queue.info() => {
                                self.checked = Some(Checked { index, queue, info });
                                self.consent = false;
                                self.failure = None;
                            }
                            Ok(_) => {
                                self.checked = None;
                                self.consent = false;
                                self.failure = Some(SelectionFailure::Changed);
                            }
                            Err(refusal) => {
                                self.checked = None;
                                self.consent = false;
                                self.failure = Some(SelectionFailure::Probe(refusal));
                            }
                        }
                    } else {
                        self.checked = None;
                        self.consent = false;
                        self.failure = None;
                    }
                }
                Err(TryRecvError::Disconnected) => {
                    self.checked = None;
                    self.consent = false;
                    self.failure = Some(SelectionFailure::Probe(QueueRefusal::Unavailable));
                }
                Err(TryRecvError::Empty) => {
                    // Keep the disabled catalog in place so a slow probe does
                    // not collapse the scroll area and lose the selected row.
                    self.checking = Some((index, queue, rx));
                }
            }
        }

        if let Some(reason) = self.catalog.unavailable_reason() {
            ui.label(match reason {
                UnavailableReason::NoBackend => t(
                    "Локальный backend очередей не подключён. Печать недоступна; задание можно только сохранить в файл.",
                    "The local queue backend is not connected. Printing is unavailable; the job can only be saved to a file.",
                ),
                UnavailableReason::RootUnavailable => t(
                    "Локальный backend очередей недоступен: каталог очередей не найден или не читается. Печать недоступна; задание можно только сохранить в файл.",
                    "The local queue backend is unavailable: its queue folder is missing or unreadable. Printing is unavailable; the job can only be saved to a file.",
                ),
            });
            return false;
        }
        if self.catalog.queues().is_empty() {
            #[cfg(windows)]
            ui.small(t(
                "Windows: только локальные USB с драйверами HP LaserJet, HP Universal Printing PCL 6 или Microsoft IPP Class Driver.",
                "Windows: local USB only, with HP LaserJet, HP Universal Printing PCL 6 or Microsoft IPP Class Driver.",
            ));
            ui.label(t(
                "Нет доступных очередей. Задание можно только сохранить в файл.",
                "No queues are available. The job can only be saved to a file.",
            ));
            ui.small(t(
                "Для виртуального принтера нужна отдельная папка с уникальным id и файлом receiver со значением ptsr-prn-v1. Старые адресаты .job не используются.",
                "A virtual printer requires a dedicated folder with a unique id and a receiver file containing ptsr-prn-v1. Legacy .job destinations are not used.",
            ));
            return false;
        }
        ui.label(t(
            "Очереди, предложенные хостом",
            "Queues offered by the host",
        ));
        let checking = self.checking.is_some();
        let mut chosen = self.chosen;
        ui.add_enabled_ui(!checking, |ui| {
            for (index, queue) in self.catalog.queues().iter().enumerate() {
                let info = queue.info();
                ui.push_id(index, |ui| {
                    // Stable id in the clickable label: two queues may share a
                    // display name and must remain distinguishable by the user.
                    ui.radio_value(&mut chosen, Some(index), format!("{} · {}", info.name, info.id));
                    ui.small(format!(
                        "{}: {} · {}: {} {} {}",
                        t("адресат", "destination"),
                        info.destination,
                        t("лимит", "limit"),
                        t("до", "up to"),
                        info.max_bytes,
                        t("байт", "bytes")
                    ));
                    if queue.virtual_printer() {
                        ui.small(t(
                            "Виртуальный принтер: очередь в памяти, не ранее чем через 5 с — новый файл .prn в указанной папке. Не системная печать. Не закрывайте приложение до завершения.",
                            "Virtual printer: in-memory queue, then a new .prn file in this folder after at least 5 s. No system printing. Keep the application open until completion.",
                        ));
                    } else if queue.text_only() && info.id.as_str().starts_with("cups:") {
                        ui.small(t("Локальная очередь CUPS: текст будет преобразован в PDF. Проверьте назначение, включая сетевые принтеры.","Local CUPS queue: text is converted to PDF. Verify the destination, including network printers."));
                    } else if queue.text_only() {
                        ui.small(t(
                            "Windows USB · Системная печать UTF-8 (ASCII и русские буквы): до 8 страниц по 48 строк, до 72 знаков в строке, LF/CRLF, возможен конечный FF. Не RAW.",
                            "Windows USB · System printing of UTF-8 (ASCII and Russian letters): up to 8 pages of 48 lines, 72 characters per line, LF/CRLF, optional final FF. Not RAW.",
                        ));
                    } else if queue.synthetic() {
                        ui.small(t(
                            "Синтетическая очередь: подтверждает приём и ничего не печатает; данные не сохраняются.",
                            "Synthetic queue: acknowledges receipt and prints nothing; data is not kept.",
                        ));
                    }
                });
            }
        });
        if chosen != self.chosen {
            self.chosen = chosen;
            self.checked = None;
            self.consent = false;
            self.failure = None;
        }

        let can_check = self.chosen.is_some() && self.checking.is_none();
        if ui
            .add_enabled(
                can_check,
                egui::Button::new(t(
                    "Проверить без отправки задания",
                    "Check without sending job",
                )),
            )
            .clicked()
            && let Some(index) = self.chosen
        {
            let queue = self.catalog.queues()[index].clone();
            self.checked = None;
            self.consent = false;
            self.failure = None;
            self.checking = worker("ptsr-print-check", {
                let queue = queue.clone();
                move || queue.probe()
            })
            .map(|rx| (index, queue, rx));
            if self.checking.is_none() {
                self.failure = Some(SelectionFailure::Probe(QueueRefusal::Unavailable));
            }
            ui.ctx().request_repaint();
        }

        if self.checking.is_some() {
            ui.horizontal(|ui| {
                ui.spinner();
                ui.small(t("Проверка очереди…", "Checking queue…"));
            });
            ui.ctx().request_repaint_after(Duration::from_millis(50));
            return false;
        }

        // Compatibility is checked before any submission: a job larger than
        // the queue's reported limit is never offered for sending.
        if let Some(checked) = &self.checked
            && self.chosen == Some(checked.index)
            && self.checking.is_none()
        {
            let max = checked.info.max_bytes.min(MAX_JOB);
            if size == 0 || size > max {
                self.failure = Some(SelectionFailure::TooLarge { max, job: size });
            }
        }

        if let Some(failure) = self.failure {
            ui.label(failure.message(lang));
            return false;
        }
        if let (Some(index), Some(checked)) = (
            self.checked.as_ref().map(|c| c.index),
            self.checked.as_ref(),
        ) && self.chosen == Some(index)
            && self.checking.is_none()
        {
            ui.label(format!(
                "{}: {} · ID {} · {}: {} · {} {} {}",
                t("Очередь готова", "Queue ready"),
                checked.info.name,
                checked.info.id,
                t("адресат", "destination"),
                checked.info.destination,
                t("до", "up to"),
                checked.info.max_bytes,
                t("байт", "bytes")
            ));
            ui.checkbox(
                &mut self.consent,
                t(
                    "Разрешаю отправку в эту очередь",
                    "I allow sending to this queue",
                ),
            );
            if ui
                .add_enabled(
                    self.consent,
                    egui::Button::new(t("Отправить один раз", "Send once")),
                )
                .clicked()
            {
                let queue = checked.queue.clone();
                self.verifying = worker("ptsr-print-recheck", move || queue.probe());
                if self.verifying.is_none() {
                    self.consent = false;
                    self.failure = Some(SelectionFailure::NotStarted);
                }
                ui.ctx().request_repaint();
            }
        }
        false
    }

    /// Check the queue identity again and the job size before taking `Ready`.
    /// On any failure the document stays in the pane and the dialog explains
    /// why nothing was sent.
    fn preflight(&mut self, size: usize, result: Result<QueueInfo, QueueRefusal>) -> bool {
        let Some(checked) = self
            .checked
            .as_ref()
            .filter(|c| Some(c.index) == self.chosen && self.consent && self.checking.is_none())
            .map(|c| (c.index, c.queue.clone(), c.info.clone()))
        else {
            self.failure = Some(SelectionFailure::NotConfirmed);
            return false;
        };
        let (index, queue, expected) = checked;
        match result {
            // It was checked successfully a moment ago; a missing instance is
            // reported as a disappearance, not as a generic probe failure.
            Err(QueueRefusal::Unavailable) => {
                self.checked = None;
                self.consent = false;
                self.failure = Some(SelectionFailure::Changed);
                false
            }
            Err(refusal) => {
                self.checked = None;
                self.consent = false;
                self.failure = Some(SelectionFailure::Probe(refusal));
                false
            }
            Ok(info)
                if info.id != expected.id
                    || info.destination != expected.destination
                    || info.name != expected.name =>
            {
                self.checked = None;
                self.consent = false;
                self.failure = Some(SelectionFailure::Changed);
                false
            }
            Ok(info) => {
                let max = info.max_bytes.min(MAX_JOB);
                if size == 0 || size > max {
                    self.checked = None;
                    self.consent = false;
                    self.failure = Some(SelectionFailure::TooLarge { max, job: size });
                    return false;
                }
                self.checked = Some(Checked { index, queue, info });
                true
            }
        }
    }

    /// Hand the job to the one queue that was chosen, checked and allowed.
    /// Returns the bytes unchanged when nothing could be started.
    #[cfg(test)]
    pub(crate) fn send(&mut self, bytes: Vec<u8>) -> Result<Delivery, Vec<u8>> {
        let result = self
            .checked
            .as_ref()
            .map_or(Err(QueueRefusal::Unavailable), |c| c.queue.probe());
        if !self.preflight(bytes.len(), result) {
            return Err(bytes);
        }
        self.start_checked(bytes)
    }

    /// Start after [`preflight`](Self::preflight) already succeeded and the
    /// caller took the document out of `Ready`. No second probe is performed.
    pub(crate) fn start_checked(&mut self, bytes: Vec<u8>) -> Result<Delivery, Vec<u8>> {
        let consent = std::mem::take(&mut self.consent);
        let Some(checked) = self
            .checked
            .take()
            .filter(|c| consent && Some(c.index) == self.chosen && self.checking.is_none())
        else {
            self.failure = Some(SelectionFailure::NotConfirmed);
            return Err(bytes);
        };
        let max = checked.info.max_bytes.min(MAX_JOB);
        if !(1..=max).contains(&bytes.len()) {
            self.failure = Some(SelectionFailure::TooLarge {
                max,
                job: bytes.len(),
            });
            return Err(bytes);
        }
        if !checked.queue.supports(&bytes) {
            self.failure = Some(SelectionFailure::UnsupportedText);
            return Err(bytes);
        }
        match Delivery::start(checked.queue, bytes) {
            Ok(delivery) => Ok(delivery),
            Err(bytes) => {
                self.consent = false;
                self.failure = Some(SelectionFailure::NotStarted);
                Err(bytes)
            }
        }
    }

    pub(crate) fn awaiting_reply(&self) -> bool {
        self.loading.is_some() || self.verifying.is_some()
    }

    #[cfg(test)]
    pub(crate) fn failure(&self) -> Option<SelectionFailure> {
        self.failure
    }

    #[cfg(test)]
    pub(crate) fn choose(&mut self, index: usize) -> bool {
        if index < self.catalog.queues().len() {
            self.chosen = Some(index);
            self.checked = None;
            self.consent = false;
            self.failure = None;
            true
        } else {
            false
        }
    }

    #[cfg(test)]
    pub(crate) fn set_checked_for_test(&mut self, index: usize, info: QueueInfo) {
        let queue = self.catalog.queues()[index].clone();
        self.chosen = Some(index);
        self.checked = Some(Checked { index, queue, info });
        self.consent = true;
        self.failure = None;
    }
}

struct PendingSubmit {
    cancel: Cancel,
    rx: Receiver<Receipt>,
    cancelling: Option<Receiver<CancelEvent>>,
}

struct AcceptedJob {
    id: JobId,
    state: JobState,
    status_lost: bool,
    resolve_by: Option<Instant>,
    cancel: Option<Receiver<CancelEvent>>,
    cancel_outcome: Option<CancelOutcome>,
}

impl AcceptedJob {
    // Allow the other operation to finish (2 s status delay + 20 s service
    // budget and scheduling margin). Pending replies never renew this window.
    fn await_counterpart(&mut self) {
        let deadline = self
            .resolve_by
            .get_or_insert_with(|| Instant::now() + Duration::from_secs(25));
        if Instant::now() >= *deadline {
            self.state = JobState::Unknown;
        }
    }
}

/// One submission of the job to one chosen queue. The job is never replayed:
/// "Refused" and "Unconfirmed" are terminal. After acceptance the adapter is
/// kept to poll the addressed completion and to request an addressed cancel.
pub(crate) struct Delivery {
    id: QueueId,
    name: String,
    destination: String,
    limit: usize,
    queue: Option<Arc<dyn PrintQueue>>,
    submit: Option<PendingSubmit>,
    receipt: Receipt,
    job: Option<AcceptedJob>,
}

impl Delivery {
    /// Start one submission. `Err(bytes)` means nothing was handed to a queue
    /// and the caller can restore the document.
    pub(crate) fn start(queue: Arc<dyn PrintQueue>, bytes: Vec<u8>) -> Result<Self, Vec<u8>> {
        if !(1..=MAX_JOB).contains(&bytes.len()) {
            return Err(bytes);
        }
        let info = queue.info();
        let shared = Arc::new(bytes);
        let worker_bytes = shared.clone();
        let worker_queue = queue.clone();
        let cancel = Cancel::default();
        let worker_cancel = cancel.clone();
        let (tx, rx) = sync_channel(1);
        let spawned = std::thread::Builder::new()
            .name("ptsr-print".into())
            .spawn(move || {
                let _ = tx.send(worker_queue.submit(&worker_bytes, &worker_cancel));
            });
        if spawned.is_err() {
            return Err(Arc::try_unwrap(shared).unwrap_or_default());
        }
        drop(shared);
        Ok(Self {
            id: info.id,
            name: info.name,
            destination: info.destination,
            limit: info.max_bytes,
            queue: Some(queue),
            submit: Some(PendingSubmit {
                cancel,
                rx,
                cancelling: None,
            }),
            receipt: Receipt::NotSent,
            job: None,
        })
    }

    #[cfg(test)]
    pub(crate) fn queue_id(&self) -> &QueueId {
        &self.id
    }

    #[cfg(test)]
    pub(crate) fn queue_destination(&self) -> &str {
        &self.destination
    }

    #[cfg(test)]
    pub(crate) fn is_submitting(&self) -> bool {
        self.submit.is_some()
    }

    #[cfg(test)]
    pub(crate) fn receipt(&self) -> &Receipt {
        &self.receipt
    }

    #[cfg(test)]
    pub(crate) fn job(&self) -> Option<(JobId, JobState)> {
        self.job.as_ref().map(|j| (j.id, j.state))
    }

    #[cfg(test)]
    pub(crate) fn cancel_outcome(&self) -> Option<CancelOutcome> {
        self.job.as_ref().and_then(|j| j.cancel_outcome)
    }

    /// Take the worker's receipt if one arrived. A worker that vanished without
    /// a receipt leaves the outcome unknown, never accepted. Only a receipt
    /// naming this exact queue and a non-zero job becomes acceptance.
    fn poll(&mut self) {
        if let Some(pending) = &self.submit {
            let outcome = match pending.rx.try_recv() {
                Ok(receipt) => Ok(receipt),
                Err(TryRecvError::Disconnected) => Err(()),
                Err(TryRecvError::Empty) => return,
            };
            let pending = self.submit.take().expect("pending submission");
            let address = pending.cancel.committed_address();
            match outcome {
                Ok(Receipt::Accepted { queue, job })
                    if queue == self.id
                        && job != 0
                        && self.queue.is_some()
                        && address.is_none_or(|(q, id)| q == &queue && *id == job) =>
                {
                    self.receipt = Receipt::Accepted { queue, job };
                    self.job = Some(AcceptedJob {
                        id: job,
                        state: JobState::Pending,
                        status_lost: false,
                        resolve_by: None,
                        cancel: pending.cancelling,
                        cancel_outcome: None,
                    });
                }
                // A receipt about another queue or job names nothing here.
                Ok(Receipt::Accepted { .. }) => {
                    self.receipt = Receipt::Unconfirmed;
                    self.job = None;
                }
                Ok(receipt) => self.receipt = receipt,
                Err(()) => self.receipt = Receipt::Unconfirmed,
            }
        }
        let Some(job) = self.job.as_mut() else {
            return;
        };
        // Late cancellation cannot supersede a final delivery report.
        if job.state != JobState::Pending {
            return;
        }
        // Addressed cancellation report for this job only.
        if let Some(rx) = &job.cancel {
            let outcome = match rx.try_recv() {
                Ok(event) => Some(Some(event)),
                Err(TryRecvError::Disconnected) => Some(None),
                Err(TryRecvError::Empty) => None,
            };
            if let Some(event) = outcome {
                job.cancel = None;
                match event {
                    Some(e) if e.queue == self.id && e.job == job.id => {
                        job.cancel_outcome = Some(e.outcome);
                        if e.outcome == CancelOutcome::Cancelled {
                            job.state = JobState::Cancelled;
                        }
                    }
                    None => job.cancel_outcome = Some(CancelOutcome::Unknown),
                    Some(_) => {} // Not our job.
                }
            }
        }
        if job.state != JobState::Pending {
            return;
        }
        // Unknown describes only its own operation. A missing status may
        // still be explained by cancellation, and vice versa.
        if !job.status_lost {
            let status = self
                .queue
                .as_ref()
                .and_then(|queue| queue.status(job.id))
                .filter(|e| e.queue == self.id && e.job == job.id);
            match status.map(|e| e.state) {
                Some(JobState::Unknown) => job.status_lost = true,
                Some(JobState::Pending) if job.cancel_outcome == Some(CancelOutcome::Unknown) => {
                    job.await_counterpart();
                }
                Some(state) => job.state = state,
                None if job.cancel_outcome == Some(CancelOutcome::Unknown) => {
                    job.state = JobState::Unknown;
                }
                None => {}
            }
        }
        if job.status_lost {
            if job.cancel.is_some() {
                job.await_counterpart();
            } else {
                job.state = JobState::Unknown;
            }
        }
    }

    /// Withdraw the one in-flight submission. The queue may already have taken
    /// the job; without its receipt the status can only be unconfirmed.
    fn interrupt(&mut self) {
        if let Some(pending) = &mut self.submit {
            if !pending.cancel.withdraw() {
                // Admission won. Cancel by the receiver's committed address now,
                // even if the pane won't poll the receipt again for a while.
                if pending.cancelling.is_none()
                    && let Some((destination, id)) = pending.cancel.committed_address()
                    && destination == &self.id
                    && let Some(queue) = self.queue.clone()
                {
                    let id = *id;
                    pending.cancelling = worker("ptsr-print-cancel", move || queue.cancel(id));
                }
                return;
            }
            self.submit = None;
            self.receipt = Receipt::Unconfirmed;
        }
    }

    /// Ask the queue to cancel the accepted job by its id. The outcome is
    /// shown only after the queue reports it for this same job.
    fn request_cancel(&mut self) {
        let Some(queue) = self.queue.clone() else {
            return;
        };
        let Some(job) = self.job.as_mut() else {
            return;
        };
        if job.state != JobState::Pending || job.cancel.is_some() || job.cancel_outcome.is_some() {
            return;
        }
        let id = job.id;
        match worker("ptsr-print-cancel", move || queue.cancel(id)) {
            Some(rx) => job.cancel = Some(rx),
            None => job.cancel_outcome = Some(CancelOutcome::Unknown),
        }
    }

    fn leave_waiting(&mut self, ui: &mut Ui, lang: Language, blocked: bool) -> bool {
        ui.small(lang.text(
            "Исход неизвестен. Выход не отменяет задание и не повторяет отправку.",
            "Outcome unknown. Leaving will neither cancel nor resend the job.",
        ));
        if ui
            .add_enabled(
                !blocked,
                egui::Button::new(lang.text("Прекратить ожидание", "Stop waiting")),
            )
            .clicked()
        {
            // Detach without Drop withdrawing this submission.
            if self.submit.take().is_some() {
                self.receipt = Receipt::Unconfirmed;
            }
            return true;
        }
        false
    }

    /// Only consulted on dismissal: a detached submission has no receipt yet.
    pub(crate) fn tracking_stopped(&self) -> bool {
        self.receipt == Receipt::Unconfirmed
            || self
                .job
                .as_ref()
                .is_some_and(|job| job.state == JobState::Pending)
    }

    /// Draw the status of this submission in the pane toolbar.
    /// Returns true when the person dismissed the result or stopped waiting.
    pub(crate) fn ui(&mut self, ui: &mut Ui, lang: Language, blocked: bool) -> bool {
        let t = |a, b| lang.text(a, b);
        self.poll();
        ui.small(format!(
            "{} {} · ID {} · {}: {} · {} {} {}",
            t("Очередь:", "Queue:"),
            self.name,
            self.id,
            t("адресат", "destination"),
            self.destination,
            t("до", "up to"),
            self.limit,
            t("байт", "bytes")
        ));
        if let Some(pending) = &self.submit {
            ui.ctx().request_repaint_after(Duration::from_millis(50));
            if pending.cancelling.is_some() {
                ui.small(t(
                    "Запрошена отмена. Ожидание квитанции очереди…",
                    "Cancellation requested. Waiting for the queue receipt…",
                ));
                return self.leave_waiting(ui, lang, blocked);
            }
            ui.small(t(
                "Передача задания в очередь…",
                "Submitting the job to the queue…",
            ));
            if ui
                .add_enabled(!blocked, egui::Button::new(t("Прервать", "Interrupt")))
                .clicked()
            {
                self.interrupt();
                return false;
            }
            return self.leave_waiting(ui, lang, blocked);
        }
        if let Some(job) = self
            .job
            .as_ref()
            .map(|j| (j.id, j.state, j.cancel.is_some(), j.cancel_outcome))
        {
            return self.ui_accepted(ui, lang, blocked, job);
        }
        let status = match &self.receipt {
            Receipt::Refused => t("Очередь отклонила задание", "Queue rejected job").to_owned(),
            Receipt::Unconfirmed => t(
                "Доставка не подтверждена. Повтора не будет.",
                "Delivery unconfirmed. No retry.",
            )
            .to_owned(),
            Receipt::NotSent => t("Не отправлено", "Not sent").to_owned(),
            Receipt::Accepted { job, .. } => format!(
                "{} #{job} ({})",
                t("Очередь приняла задание", "Queue accepted job"),
                t("это не подтверждение печати", "not proof of printing")
            ),
        };
        ui.label(status);
        ui.add_enabled(!blocked, egui::Button::new(t("Закрыть", "Dismiss")))
            .clicked()
    }

    fn ui_accepted(
        &mut self,
        ui: &mut Ui,
        lang: Language,
        blocked: bool,
        (id, state, cancelling, cancel_outcome): (JobId, JobState, bool, Option<CancelOutcome>),
    ) -> bool {
        let t = |a, b| lang.text(a, b);
        match state {
            JobState::Pending => {
                ui.ctx().request_repaint_after(Duration::from_millis(200));
                ui.label(match lang {
                    Language::Ru => format!("Очередь приняла задание #{id}. Ожидание завершения…"),
                    Language::En => format!("Queue accepted job #{id}. Waiting for completion…"),
                });
                if cancelling {
                    ui.ctx().request_repaint_after(Duration::from_millis(50));
                    ui.horizontal(|ui| {
                        ui.spinner();
                        ui.small(match lang {
                            Language::Ru => format!("Отмена задания #{id} в очереди…"),
                            Language::En => format!("Cancelling job #{id} in the queue…"),
                        });
                    });
                    return self.leave_waiting(ui, lang, blocked);
                }
                if cancel_outcome == Some(CancelOutcome::Unknown) {
                    ui.small(t(
                        "Отмена не подтверждена. Ожидание статуса задания…",
                        "Cancellation unconfirmed. Waiting for job status…",
                    ));
                    return self.leave_waiting(ui, lang, blocked);
                }
                if cancel_outcome == Some(CancelOutcome::TooLate) {
                    ui.small(match lang {
                        Language::Ru => format!(
                            "Очередь не подтвердила отмену: задание #{id} уже в работе. Исход ещё не подтверждён."
                        ),
                        Language::En => format!(
                            "The queue did not confirm cancellation: job #{id} is already in progress. Its outcome is not confirmed yet."
                        ),
                    });
                    ui.add_enabled(!blocked, egui::Button::new(t("Закрыть", "Dismiss")))
                        .clicked()
                } else {
                    if ui
                        .add_enabled(
                            !blocked,
                            egui::Button::new(t("Отменить в очереди", "Cancel in queue")),
                        )
                        .clicked()
                    {
                        self.request_cancel();
                    }
                    self.leave_waiting(ui, lang, blocked)
                }
            }
            JobState::Completed => {
                if let Some(name) = self.queue.as_ref().and_then(|q| q.output_name(id)) {
                    ui.small(format!(
                        "{} {name}",
                        t("Выход виртуального принтера:", "Virtual printer output:")
                    ));
                }
                ui.label(match lang {
                    Language::Ru => format!(
                        "Очередь сообщила о завершении задания #{id} (это не подтверждение физической печати)."
                    ),
                    Language::En => format!(
                        "The queue reported completion of job #{id} (not proof of physical printing)."
                    ),
                });
                ui.add_enabled(!blocked, egui::Button::new(t("Закрыть", "Dismiss")))
                    .clicked()
            }
            JobState::Failed => {
                ui.label(match lang {
                    Language::Ru => format!("Очередь сообщила об ошибке задания #{id}."),
                    Language::En => format!("The queue reported a failure of job #{id}."),
                });
                ui.add_enabled(!blocked, egui::Button::new(t("Закрыть", "Dismiss")))
                    .clicked()
            }
            JobState::Cancelled => {
                ui.label(match lang {
                    Language::Ru => format!("Очередь подтвердила отмену задания #{id}."),
                    Language::En => format!("The queue confirmed cancellation of job #{id}."),
                });
                ui.add_enabled(!blocked, egui::Button::new(t("Закрыть", "Dismiss")))
                    .clicked()
            }
            JobState::Unknown => {
                ui.label(match lang {
                    Language::Ru => format!("Исход задания #{id} неизвестен. Повтора не будет."),
                    Language::En => format!("The outcome of job #{id} is unknown. No retry."),
                });
                ui.add_enabled(!blocked, egui::Button::new(t("Закрыть", "Dismiss")))
                    .clicked()
            }
        }
    }
}

impl std::fmt::Debug for Delivery {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Delivery")
            .field("queue", &self.id)
            .field("receipt", &self.receipt)
            .field("job", &self.job.as_ref().map(|j| (j.id, j.state)))
            .field("submitting", &self.submit.is_some())
            .finish()
    }
}

impl Drop for Delivery {
    fn drop(&mut self) {
        if let Some(pending) = self.submit.take() {
            pending.cancel.cancel();
        }
    }
}
