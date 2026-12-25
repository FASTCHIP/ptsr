use super::*;
use std::sync::Mutex;

mod observer;

const LAB: &str = "Lab\tUSB002\tHP LaserJet";
const DOC: &str = "PTSR-0123456789abcdef0123456789abcdef";

#[test]
fn d5_utf8_one_submission() {
    let text = format!("{}Ёж\n", "Строка\r\n".repeat(48));
    let n = text.len();
    let expected = format!("send\t{LAB}\t{n}\n{text}");
    let service = move |request: String| {
        if request == "list\n" {
            return Some(LAB.to_owned());
        }
        assert_eq!(request, expected);
        Some(format!("accepted\t{LAB}\t{n}\t73\t{DOC}"))
    };
    let catalog = system::combined(None, Arc::new(service)).catalog();
    let queue = &catalog.queues()[0];
    let submit = || queue.submit(text.as_bytes(), &Cancel::default());
    assert!(matches!(submit(), Receipt::Accepted { job: 73, .. }));
    assert_eq!(submit(), Receipt::NotSent);
}

#[test]
fn d5_whole_job_validation_before_send() {
    let service = |request: String| {
        assert_eq!(request, "list\n");
        Some(LAB.to_owned())
    };
    let catalog = system::combined(None, Arc::new(service)).catalog();
    let q = &catalog.queues()[0];
    assert!(q.supports("Я\r\n".repeat(384).as_bytes()));
    assert!(q.supports("Ё".repeat(72).as_bytes()));
    let full = format!("{}\n", "я".repeat(72)).repeat(225);
    let limit = q.info().max_bytes;
    let exact = format!("{full}{}A", "A\n".repeat((limit - full.len()) / 2));
    assert_eq!(exact.len(), limit);
    assert!(q.supports(exact.as_bytes()));
    let oversized = format!("{exact}B");
    assert_eq!(oversized.len(), limit + 1);
    for invalid in [
        oversized.into_bytes(),
        "x\n".repeat(385).into_bytes(),
        "Я".repeat(73).into_bytes(),
        b"\xD0".to_vec(),
        b"a\x7f".to_vec(),
        b"a\rb".to_vec(),
        b"a\tB".to_vec(),
        b"\x1b%-12345X".to_vec(),
        b"  @pjl JOB".to_vec(),
        b"%!PS".to_vec(),
        b"%PDF-1.7".to_vec(),
        b"^XA".to_vec(),
        "а\u{202e}б".as_bytes().to_vec(),
        [b"ok\n".repeat(48), vec![0]].concat(),
    ] {
        assert!(!q.supports(&invalid));
        assert_eq!(q.submit(&invalid, &Cancel::default()), Receipt::NotSent);
    }
    for (lang, expected) in [(Language::Ru, "8 страниц"), (Language::En, "8 pages")] {
        let message = SelectionFailure::UnsupportedText.message(lang);
        assert!(message.contains(expected) && message.contains("UTF-8"));
    }
}

#[test]
fn system_catalog_is_stable_by_queue_id() {
    let other = "Other\tUSB001\tHP LaserJet";
    for listing in [format!("{LAB}\n{other}"), format!("{other}\n{LAB}")] {
        let service = move |request: String| {
            assert_eq!(request, "list\n");
            Some(listing.clone())
        };
        let catalog = system::combined(None, Arc::new(service)).catalog();
        let names: Vec<_> = catalog.queues().iter().map(|q| q.info().name).collect();
        assert_eq!(names, ["Other", "Lab"]);
    }
}

#[derive(Default)]
struct ReceiverStub {
    calls: Mutex<Vec<String>>,
    partial: bool,
}

impl ReceiverStub {
    fn exchange(&self, request: String) -> Option<String> {
        self.calls.lock().unwrap().push(request.clone());
        match request.as_str() {
            "list\n" => Some(format!("Other\tUSB001\tHP LaserJet\n{LAB}\n")),
            s if s == format!("probe\t{LAB}\n") => Some(format!("ready\t{LAB}")),
            s if s == format!("send\t{LAB}\t5\nHello") => {
                let n = if self.partial { 4 } else { 5 };
                Some(format!("accepted\t{LAB}\t{n}\t73\t{DOC}"))
            }
            s if s == format!("status\t{LAB}\t73\t{DOC}\n") => {
                Some(format!("pending\t{LAB}\t73\t{DOC}"))
            }
            s if s == format!("cancel\t{LAB}\t73\t{DOC}\n") => {
                Some(format!("cancelled\t{LAB}\t73\t{DOC}"))
            }
            _ => None,
        }
    }
}

#[test]
fn system_choice_and_addressed_cancel() {
    let service = Arc::new(ReceiverStub::default());
    let target = service.clone();
    let backend = system::combined(None, Arc::new(move |s| target.exchange(s)));
    assert!(service.calls.lock().unwrap().is_empty());
    let mut choice = Selection::load(Some(backend));
    if let Some(rx) = choice.loading.take() {
        choice.catalog = rx.recv_timeout(Duration::from_secs(2)).unwrap();
    }
    assert!(choice.chosen.is_none());
    assert!(choice.choose(1), "second system queue missing");
    assert!(choice.send(b"Hello".to_vec()).is_err());
    let queue = choice.catalog.queues()[1].clone();
    choice.set_checked_for_test(1, queue.probe().unwrap());
    let mut delivery = choice.send(b"Hello".to_vec()).unwrap();
    for _ in 0..200 {
        delivery.poll();
        if !delivery.is_submitting() {
            break;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(delivery.job(), Some((73, JobState::Pending)));
    assert_eq!(queue.cancel(74).outcome, CancelOutcome::Unknown);
    delivery.request_cancel();
    for _ in 0..200 {
        delivery.poll();
        if delivery.cancel_outcome().is_some() {
            break;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(delivery.job(), Some((73, JobState::Cancelled)));
    assert!(choice.send(b"Hello".to_vec()).is_err());
    let calls = service.calls.lock().unwrap();
    assert_eq!(calls.iter().filter(|s| s.starts_with("send")).count(), 1);
    assert_eq!(calls.iter().filter(|s| s.starts_with("cancel")).count(), 1);
}

#[test]
fn system_partial_write_is_terminal() {
    let request = format!("send\t{LAB}\t5\nHello");
    let reply = format!("accepted\t{LAB}\t5\t73\t{DOC}");
    let mut pipe = vec![0; request.len() - 1];
    assert!(system::transfer(&mut pipe[..], reply.as_bytes(), &request).is_none());
    assert_eq!(pipe, request.as_bytes()[..request.len() - 1]);
    pipe.push(0);
    assert_eq!(
        system::transfer(&mut pipe[..], reply.as_bytes(), &request),
        Some(reply)
    );
    assert_eq!(pipe, request.as_bytes());
    let service = Arc::new(ReceiverStub {
        partial: true,
        ..Default::default()
    });
    let target = service.clone();
    let backend = system::combined(None, Arc::new(move |s| target.exchange(s)));
    let queue = backend.catalog().queues()[1].clone();
    let mut selection = Selection::new(Catalog::from_queues(vec![queue.clone()]));
    for data in [b"Hi\x1bE".as_slice(), b"\x00", b"a\x0cb", &[b'x'; 73]] {
        selection.set_checked_for_test(0, queue.probe().unwrap());
        assert_eq!(selection.send(data.to_vec()).unwrap_err(), data);
        assert_eq!(selection.failure(), Some(SelectionFailure::UnsupportedText));
    }
    assert_eq!(
        queue.submit(b"Hello\x0c", &Cancel::default()),
        Receipt::Unconfirmed
    );
    assert_eq!(queue.submit(b"Hello", &Cancel::default()), Receipt::NotSent);
    assert_eq!(queue.cancel(73).outcome, CancelOutcome::Unknown);
    let calls = service.calls.lock().unwrap();
    assert_eq!(calls.iter().filter(|s| s.starts_with("send")).count(), 1);
    assert!(calls.contains(&format!("send\t{LAB}\t5\nHello")));
    assert!(!calls.iter().any(|s| s.starts_with("cancel")));
}

#[test]
fn system_status_and_cancel_reject_reused_id() {
    let receiver = ReceiverStub::default();
    let other = DOC.replace('0', "1");
    let service = move |s: String| {
        if s.starts_with("status") {
            return Some(format!("completed\t{LAB}\t73\t{other}"));
        }
        if s.starts_with("cancel") {
            return Some(format!("cancelled\t{LAB}\t73\t{other}"));
        }
        receiver.exchange(s)
    };
    let catalog = system::combined(None, Arc::new(service)).catalog();
    let queue = &catalog.queues()[1];
    assert!(matches!(
        queue.submit(b"Hello", &Cancel::default()),
        Receipt::Accepted { job: 73, .. }
    ));
    assert_eq!(queue.cancel(73).outcome, CancelOutcome::Unknown);
    assert_eq!(queue.status(73).unwrap().state, JobState::Pending);
    for _ in 0..500 {
        std::thread::sleep(Duration::from_millis(10));
        let state = queue.status(73).unwrap().state;
        if state != JobState::Pending {
            assert_eq!(state, JobState::Unknown);
            return;
        }
    }
    panic!("status worker did not answer");
}

#[test]
fn system_foreign_and_missing_replies_fail_closed() {
    for response in [
        None,
        Some(format!("accepted\t{LAB}\t5\t0\t{DOC}")),
        Some(format!(
            "accepted\tOther\tUSB001\tHP LaserJet\t5\t73\t{DOC}"
        )),
    ] {
        let service = move |s: String| match s.as_str() {
            "list\n" => Some(format!(
                "PDF\tFILE:\tHP LaserJet\nFile\tUSB001\tMicrosoft Print To PDF\n{LAB}"
            )),
            s if s.starts_with("send") => response.clone(),
            _ => None,
        };
        let catalog = system::combined(None, Arc::new(service)).catalog();
        assert_eq!(catalog.queues().len(), 1);
        let queue = &catalog.queues()[0];
        assert!(queue.probe().is_err());
        assert_eq!(
            queue.submit(b"Hello", &Cancel::default()),
            Receipt::Unconfirmed
        );
        assert_eq!(queue.cancel(73).outcome, CancelOutcome::Unknown);
    }
}
