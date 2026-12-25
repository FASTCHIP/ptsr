//! A rendezvous at the service boundary, not a PrintQueue substitute. Each
//! reply can be withheld while another real adapter operation enters.
use super::*;
use std::io::Write;
use std::sync::mpsc::{SyncSender, channel};
use std::time::Instant;

const LIMIT: Duration = Duration::from_secs(8);
const FOREIGN: &str = "PTSR-ffffffffffffffffffffffffffffffff";

// The same duplex transfer as the Windows worker, with memory pipes. Decode
// only granted extents, without calling the production layout routine.
struct PagePipe(SyncSender<Vec<u8>>);

impl Write for PagePipe {
    fn write(&mut self, data: &[u8]) -> std::io::Result<usize> {
        self.0.send(data.to_vec()).unwrap();
        Ok(data.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

struct Prompts(Receiver<Vec<u8>>);

impl std::io::Read for Prompts {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        let Ok(data) = self.0.recv_timeout(LIMIT) else {
            return Ok(0);
        };
        buf[..data.len()].copy_from_slice(&data);
        Ok(data.len())
    }
}

#[test]
fn d5_page_grants_busy_and_interrupt() {
    for mode in ["all", "interrupt", "wrong_index"] {
        let (tx, received) = sync_channel(1);
        let (prompt, rx) = sync_channel(1);
        let source = Mutex::new(Some((PagePipe(tx), Prompts(rx))));
        let service = move |request: String, token: Option<Cancel>| {
            if request == "list\n" {
                return Some(LAB.to_owned());
            }
            if request == format!("status\t{}\n", ours()) {
                return Some(format!("pending\t{}", ours()));
            }
            let (sink, pipe) = source.lock().unwrap().take().unwrap();
            system::print_transfer(sink, pipe, &request, &token.unwrap())
        };
        let catalog = system::connected(None, Arc::new(service)).catalog();
        let queue = &catalog.queues()[0];
        let pages = [
            format!("{}\r\n", "Я".repeat(72)).repeat(48),
            "\nTwo\n".repeat(24),
            "Ёж и ёлка".to_owned(),
        ];
        let text = pages.concat();
        let n = text.len();
        let mut delivery = Delivery::start(queue.clone(), text.into_bytes()).unwrap();
        let request = String::from_utf8(received.recv_timeout(LIMIT).unwrap()).unwrap();
        let (header, mut body) = request.split_once('\n').unwrap();
        assert_eq!(header, format!("send\t{LAB}\t{n}"));
        for (i, expected) in pages.iter().enumerate() {
            if i == 1 {
                assert_eq!(queue.submit(b"busy", &Cancel::default()), Receipt::NotSent);
                assert_eq!(queue.cancel(74).outcome, CancelOutcome::Unknown);
                if mode == "interrupt" {
                    delivery.interrupt();
                }
            }
            let number = if i == 1 && mode == "wrong_index" {
                1
            } else {
                i + 1
            };
            prompt.send(vec![number as u8]).unwrap();
            if i == 1 && mode != "all" {
                break;
            }
            let grant = received.recv_timeout(LIMIT).unwrap();
            let length = u16::from_le_bytes(grant.try_into().unwrap());
            let (page, rest) = body.split_at(usize::from(length));
            assert_eq!(page, expected);
            body = rest;
        }
        if mode == "all" {
            assert!(body.is_empty());
            for byte in format!("accepted\t{LAB}\t{n}\t73\t{DOC}").bytes() {
                prompt.send(vec![byte]).unwrap();
            }
        }
        drop(prompt);
        assert_eq!(
            received.recv_timeout(LIMIT),
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected)
        );
        wait_for(&mut delivery, |d| !d.is_submitting());
        if mode == "all" {
            assert_eq!(delivery.job(), Some((73, JobState::Pending)));
        } else {
            assert_eq!(delivery.receipt(), &Receipt::Unconfirmed);
        }
        assert_eq!(queue.submit(b"again", &Cancel::default()), Receipt::NotSent);
    }
}

type Reply = SyncSender<Option<String>>;

struct Spooler {
    requests: Receiver<(String, Reply)>,
    calls: Vec<String>,
    live: Vec<String>,
    cancelled: Vec<String>,
}

fn ours() -> String {
    format!("{LAB}\t73\t{DOC}")
}

impl Spooler {
    fn open() -> (Self, Arc<dyn PrintQueue>) {
        let (tx, requests) = channel();
        let service = move |request: String| {
            if request == "list\n" {
                return Some(LAB.to_owned());
            }
            let (reply, rx) = sync_channel(1);
            tx.send((request, reply)).ok()?;
            rx.recv_timeout(LIMIT).unwrap()
        };
        let catalog = system::combined(None, Arc::new(service)).catalog();
        let spooler = Self {
            requests,
            calls: Vec::new(),
            live: vec![format!("{LAB}\t74\t{FOREIGN}")],
            cancelled: Vec::new(),
        };
        (spooler, catalog.queues()[0].clone())
    }

    fn next(&mut self, expected: &str) -> Reply {
        let (request, reply) = self.requests.recv_timeout(LIMIT).unwrap();
        assert_eq!(request, expected);
        self.calls.push(request);
        reply
    }

    fn assign(&mut self, reply: Reply) {
        self.live.push(ours());
        reply
            .send(Some(format!("accepted\t{LAB}\t5\t73\t{DOC}")))
            .unwrap();
    }

    // Separate arrival of a cancellation request, lookup at execution time,
    // actual removal, and the reply (which may itself be lost).
    fn execute_cancel(&mut self) -> Option<String> {
        let request = self.calls.last()?;
        let address = request.strip_prefix("cancel\t")?.strip_suffix('\n')?;
        let index = self.live.iter().position(|job| job == address)?;
        let target = self.live.remove(index);
        self.cancelled.push(target.clone());
        Some(format!("cancelled\t{target}"))
    }

    fn check(&self, order: &[&str], cancelled: &[String]) {
        assert!(self.requests.try_recv().is_err());
        let ops: Vec<_> = self
            .calls
            .iter()
            .map(|s| s.split_once('\t').unwrap().0)
            .collect();
        assert_eq!(ops, order);
        assert_eq!(self.cancelled, cancelled);
        assert!(self.live.contains(&format!("{LAB}\t74\t{FOREIGN}")));
    }
}

#[test]
fn withdraw_while_assigning_id() {
    for mode in ["accepted", "partial", "lost", "cancel_lost"] {
        let (mut spool, queue) = Spooler::open();
        let token = Cancel::default();
        let result = worker("assign", {
            let queue = queue.clone();
            let token = token.clone();
            move || queue.submit(b"Hello", &token)
        })
        .unwrap();
        let reply = spool.next(&format!("send\t{LAB}\t5\nHello"));
        assert!(token.withdraw());
        assert_eq!(queue.cancel(74).outcome, CancelOutcome::Unknown);
        match mode {
            "partial" => {
                let (_, body) = spool.calls[0].split_once('\n').unwrap();
                let mut sink = [0; 4];
                let n = sink.as_mut_slice().write(body.as_bytes()).unwrap();
                assert_eq!(&sink, b"Hell");
                reply
                    .send(Some(format!("accepted\t{LAB}\t{n}\t73\t{DOC}")))
                    .unwrap();
            }
            "lost" => reply.send(None).unwrap(),
            _ => {
                spool.assign(reply);
                let request = format!("cancel\t{}\n", ours());
                let ack = spool.next(&request);
                let response = spool.execute_cancel();
                ack.send(response.filter(|_| mode != "cancel_lost"))
                    .unwrap();
            }
        }
        assert_eq!(result.recv_timeout(LIMIT).unwrap(), Receipt::Unconfirmed);
        assert_eq!(queue.submit(b"Hello", &Cancel::default()), Receipt::NotSent);
        if matches!(mode, "partial" | "lost") {
            spool.check(&["send"], &[]);
        } else {
            spool.check(&["send", "cancel"], &[ours()]);
        }
    }
}

fn wait_for(delivery: &mut Delivery, ready: impl Fn(&Delivery) -> bool) {
    let deadline = Instant::now() + LIMIT;
    while !ready(delivery) {
        assert!(Instant::now() < deadline, "worker did not settle");
        delivery.poll();
        std::thread::yield_now();
    }
}

#[test]
fn completion_and_unknown_cancel_in_both_orders() {
    for cancel_first in [false, true] {
        let (mut spool, queue) = Spooler::open();
        let mut delivery = Delivery::start(queue, b"Hello".to_vec()).unwrap();
        let send = spool.next(&format!("send\t{LAB}\t5\nHello"));
        spool.assign(send);
        wait_for(&mut delivery, |d| !d.is_submitting());
        let status = spool.next(&format!("status\t{}\n", ours()));
        delivery.request_cancel();
        let cancel = spool.next(&format!("cancel\t{}\n", ours()));
        spool.live.retain(|job| job != &ours());
        let completed = Some(format!("completed\t{}", ours()));
        if cancel_first {
            cancel.send(spool.execute_cancel()).unwrap();
            wait_for(&mut delivery, |d| d.cancel_outcome().is_some());
            assert_eq!(delivery.cancel_outcome(), Some(CancelOutcome::Unknown));
            assert_eq!(delivery.job(), Some((73, JobState::Pending)));
            delivery.request_cancel();
            status.send(completed).unwrap();
        } else {
            status.send(completed).unwrap();
            wait_for(&mut delivery, |d| d.job() != Some((73, JobState::Pending)));
            assert_eq!(delivery.job(), Some((73, JobState::Completed)));
            cancel.send(spool.execute_cancel()).unwrap();
        }
        wait_for(&mut delivery, |d| d.job() != Some((73, JobState::Pending)));
        delivery.poll();
        assert_eq!(
            delivery.job(),
            Some((73, JobState::Completed)),
            "cancel_first={cancel_first}"
        );
        spool.check(&["send", "status", "cancel"], &[]);
    }
}

#[test]
fn unknown_cancel_wait_is_bounded() {
    let (mut spool, queue) = Spooler::open();
    let mut delivery = Delivery::start(queue, b"Hello".to_vec()).unwrap();
    let send = spool.next(&format!("send\t{LAB}\t5\nHello"));
    spool.assign(send);
    wait_for(&mut delivery, |d| !d.is_submitting());
    let status = spool.next(&format!("status\t{}\n", ours()));
    delivery.request_cancel();
    let cancel = spool.next(&format!("cancel\t{}\n", ours()));
    cancel.send(None).unwrap();
    wait_for(&mut delivery, |d| d.cancel_outcome().is_some());
    let deadline = delivery.job.as_ref().unwrap().resolve_by.unwrap();
    delivery.poll();
    assert_eq!(delivery.job.as_ref().unwrap().resolve_by, Some(deadline));
    assert_eq!(delivery.job(), Some((73, JobState::Pending)));
    // Keep the worker blocked. Advance the deadline, not the service reply.
    delivery.job.as_mut().unwrap().resolve_by = Some(Instant::now());
    delivery.poll();
    assert_eq!(delivery.job(), Some((73, JobState::Unknown)));
    delivery.request_cancel();
    status.send(None).unwrap();
    delivery.poll();
    assert_eq!(delivery.job(), Some((73, JobState::Unknown)));
    spool.check(&["send", "status", "cancel"], &[]);
}

#[test]
fn status_racing_cancel() {
    for mode in [
        "cancel_first",
        "completed",
        "reused",
        "status_lost",
        "both_lost",
    ] {
        let (mut spool, queue) = Spooler::open();
        let mut delivery = Delivery::start(queue.clone(), b"Hello".to_vec()).unwrap();
        let send = spool.next(&format!("send\t{LAB}\t5\nHello"));
        spool.assign(send);
        wait_for(&mut delivery, |d| !d.is_submitting());
        assert_eq!(delivery.job(), Some((73, JobState::Pending)));
        let status = spool.next(&format!("status\t{}\n", ours()));
        assert_eq!(queue.cancel(74).outcome, CancelOutcome::Unknown);
        delivery.request_cancel();
        delivery.request_cancel();
        let cancel = spool.next(&format!("cancel\t{}\n", ours()));
        match mode {
            "completed" => {
                spool.live.retain(|job| job != &ours());
                status.send(Some(format!("completed\t{}", ours()))).unwrap();
                wait_for(&mut delivery, |d| {
                    d.job() == Some((73, JobState::Completed))
                });
                cancel.send(spool.execute_cancel()).unwrap();
                delivery.poll();
                assert_eq!(delivery.job(), Some((73, JobState::Completed)));
                spool.check(&["send", "status", "cancel"], &[]);
            }
            "reused" => {
                let replacement = format!("{LAB}\t73\t{FOREIGN}");
                spool.live.retain(|job| job != &ours());
                spool.live.push(replacement.clone());
                cancel.send(spool.execute_cancel()).unwrap();
                wait_for(&mut delivery, |d| d.cancel_outcome().is_some());
                status
                    .send(Some(format!("completed\t{replacement}")))
                    .unwrap();
                wait_for(&mut delivery, |d| d.job() != Some((73, JobState::Pending)));
                delivery.poll();
                assert_eq!(delivery.job(), Some((73, JobState::Unknown)));
                assert!(spool.live.contains(&replacement));
                spool.check(&["send", "status", "cancel"], &[]);
            }
            _ => {
                let confirmation = spool.execute_cancel();
                if mode != "cancel_first" {
                    status.send(None).unwrap();
                    wait_for(&mut delivery, |d| d.job.as_ref().unwrap().status_lost);
                    assert_eq!(delivery.job(), Some((73, JobState::Pending)));
                }
                cancel
                    .send(confirmation.filter(|_| mode != "both_lost"))
                    .unwrap();
                wait_for(&mut delivery, |d| d.job() != Some((73, JobState::Pending)));
                if mode == "cancel_first" {
                    status.send(None).unwrap();
                }
                delivery.poll();
                let expected = if mode == "both_lost" {
                    JobState::Unknown
                } else {
                    JobState::Cancelled
                };
                assert_eq!(delivery.job(), Some((73, expected)));
                spool.check(&["send", "status", "cancel"], &[ours()]);
            }
        }
    }
}
