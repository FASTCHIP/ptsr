//! Stock-client diagnostics, separate from the optional, host-owned broker.
//! No device identifiers, names, credentials or card objects cross to the UI.
use super::{Language, Protocol, ProviderPanel, Target, egui};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};
use tokio::sync::oneshot;

#[cfg(windows)]
#[path = "windows.rs"]
mod platform;
#[cfg(test)]
#[path = "readers_tests.rs"]
mod tests;

pub(crate) fn builtin() -> impl ProviderPanel {
    #[cfg(windows)]
    let launch = Some(Box::new(platform::start) as Launch);
    #[cfg(not(windows))]
    let launch = None;
    Panel {
        launch,
        visible: None,
        drawn: false,
    }
}

const WAIT: Duration = Duration::from_secs(8);
const EXPIRY: Duration = Duration::from_secs(30);
const LIMIT: u32 = 64;

#[derive(Default, Debug, Eq, PartialEq)]
struct Counts {
    occupied: u32,
    empty: u32,
    unchecked: u32,
}
impl Counts {
    fn total(&self) -> Option<u32> {
        let count = self
            .occupied
            .checked_add(self.empty)?
            .checked_add(self.unchecked)?;
        (count <= LIMIT).then_some(count)
    }
}

type Reply = oneshot::Sender<Counts>;
/// WouldBlock means no query started: another worker still owns the slot.
type Start = std::io::Result<()>;
type Launch = Box<dyn FnMut(Reply) -> Start>;

#[derive(Default)]
enum Phase {
    #[default]
    Idle,
    Reading(Instant, oneshot::Receiver<Counts>),
    Snapshot(Instant, Counts, u32),
    Expired,
    Busy,
    Error,
}

struct Visit {
    target: Target,
    epoch: u64,
    phase: Phase,
}

fn widget_epoch() -> u64 {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    NEXT.fetch_add(1, Ordering::Relaxed)
}

impl Visit {
    fn transition(&mut self, phase: Phase) {
        // Dropping a pending receiver revokes delivery before the next request.
        self.phase = phase;
        self.epoch = widget_epoch();
    }

    fn advance(&mut self, now: Instant) {
        let next = match &mut self.phase {
            Phase::Reading(start, _) if now.duration_since(*start) >= WAIT => Phase::Error,
            Phase::Reading(start, rx) => match rx.try_recv() {
                Ok(counts) => match counts.total() {
                    Some(n) => Phase::Snapshot(*start, counts, n),
                    None => Phase::Error,
                },
                Err(oneshot::error::TryRecvError::Empty) => return,
                Err(oneshot::error::TryRecvError::Closed) => Phase::Error,
            },
            Phase::Snapshot(start, _, _) if now.duration_since(*start) >= EXPIRY => Phase::Expired,
            _ => return,
        };
        self.transition(next);
    }

    fn controls(&mut self, ui: &mut egui::Ui, lang: Language, launch: &mut Launch) {
        let t = |a, b| lang.text(a, b);
        let now = Instant::now();
        ui.push_id(("local-windows-readers", self.epoch), |ui| {
            let mut action = |name| {
                let button = ui.add(egui::Button::new(name).wrap());
                if button.gained_focus() {
                    button.scroll_to_me(None);
                }
                button.enabled() && button.clicked()
            };
            if matches!(self.phase, Phase::Reading(..)) {
                // A fresh user cancellation wins even when a result is already queued.
                if action(t("Отменить проверку", "Cancel reader check")) {
                    self.transition(Phase::Idle);
                } else {
                    self.advance(now);
                }
                ui.ctx().request_repaint_after(Duration::from_millis(50));
                return;
            }
            self.advance(now);
            let idle = matches!(self.phase, Phase::Idle);
            let name = if idle {
                t("Проверить считыватели на этом ПК", "Check local readers")
            } else {
                t("Проверить заново", "Check again")
            };
            if action(name) {
                let (tx, rx) = oneshot::channel();
                self.transition(match launch(tx) {
                    Ok(()) => Phase::Reading(now, rx),
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => Phase::Busy,
                    Err(_) => Phase::Error,
                });
                ui.ctx().request_repaint();
                return;
            }
            match &self.phase {
                Phase::Snapshot(_, c, total) => {
                    if *total == 0 {
                        ui.label(t(
                            "Windows не нашла считывателей.",
                            "Windows found no readers.",
                        ));
                    } else {
                        ui.label(format!(
                            "{}: {} · {}: {} · {}: {} · {}: {}",
                            t("На момент проверки", "At last check"),
                            total,
                            t("с картой", "with card"),
                            c.occupied,
                            t("пустые", "empty"),
                            c.empty,
                            t("не проверены", "not checked"),
                            c.unchecked
                        ));
                    }
                    ui.ctx().request_repaint_after(Duration::from_secs(1));
                }
                Phase::Expired => {
                    ui.label(t("Результат устарел.", "Check expired."));
                }
                Phase::Busy => {
                    ui.label(t(
                        "Предыдущая проверка ещё завершается. Повторите чуть позже.",
                        "Previous check is still finishing. Try again shortly.",
                    ));
                }
                Phase::Error => {
                    ui.label(t(
                        "Не удалось опросить Windows. Наличие карты неизвестно.",
                        "Windows check failed. Card presence is unknown.",
                    ));
                }
                _ => {}
            }
        });
    }
}

struct Panel {
    launch: Option<Launch>,
    visible: Option<Visit>,
    drawn: bool,
}
impl ProviderPanel for Panel {
    #[cfg(windows)]
    fn card_catalog(&self) -> Option<fn() -> Option<Vec<ptsr_model::rdp::card::Slot>>> {
        Some(|| ptsr_rdp::session::inserted_readers().ok())
    }
    fn rdp_only(&self) -> bool {
        true
    }

    fn show(&mut self, ui: &mut egui::Ui, lang: Language, target: Target) -> bool {
        if !ui.is_enabled()
            || matches!(&target, Target::Profile { id, protocol, .. }
            if id.trim().is_empty() || *protocol != Protocol::Rdp)
        {
            self.visible = None;
            return false;
        }
        let t = |a, b| lang.text(a, b);
        ui.separator();
        ui.strong(t("Смарт-карты Windows", "Windows smart cards"));
        let Some(launch) = &mut self.launch else {
            ui.label(t(
                "Локальная проверка доступна только в Windows.",
                "Local check is only available on Windows.",
            ));
            return true;
        };
        match &target {
            Target::Profile { .. } => ui.label(t(
                "Обычный вход по сертификату недоступен. В меню «RDP: смарт-карты Windows» отдельно выбирают Restricted Admin и доступ к считывателю. Проверка не подключается к серверу.",
                "Standard certificate sign-in is unavailable. RDP: Windows smart cards offers Restricted Admin and reader access separately. Checking does not connect to the server.",
            )),
            Target::Session { .. } => ui.label(t(
                "Подпись выполняет удалённая программа. Карта в этот сеанс не перенаправлена.",
                "Signing is done by the remote app. No card is redirected to this session.",
            )),
        };
        ui.small(t(
            "Только состояние на этом ПК. Без PIN и чтения сертификатов.",
            "Local status only. No PIN or certificate access.",
        ));
        self.drawn = true;
        if self.visible.as_ref().is_none_or(|v| v.target != target) {
            self.visible = Some(Visit {
                target,
                epoch: widget_epoch(),
                phase: Phase::Idle,
            });
        }
        if let Some(view) = self.visible.as_mut() {
            view.controls(ui, lang, launch);
        }
        true
    }

    fn end_pass(&mut self) {
        if !std::mem::take(&mut self.drawn) {
            self.visible = None;
        }
    }
}
