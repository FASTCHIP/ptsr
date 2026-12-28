use super::*;
use crate::routing::{Bus, answer};
use ptsr_model::rdp::gateway::Gateway;
use ptsr_model::{Event, Language};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc::{Receiver, Sender, TryRecvError, sync_channel};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::sync::watch;
use tokio::task::JoinHandle;

#[path = "adapter_checks/mod.rs"]
mod adapter;

#[derive(Default)]
struct StoreState {
    cancel_on_refresh: Option<watch::Sender<bool>>,
    route: Option<Gateway>,
    pin: Option<String>,
    remembered: usize,
}

#[derive(Clone)]
struct FakeStore(Arc<Mutex<StoreState>>);

impl FakeStore {
    fn new(route: Option<Gateway>, pin: Option<&str>) -> Self {
        Self(Arc::new(Mutex::new(StoreState {
            cancel_on_refresh: None,
            route,
            pin: pin.map(str::to_owned),
            remembered: 0,
        })))
    }

    fn change_route(&self, route: Option<Gateway>) {
        self.0.lock().unwrap().route = route;
    }

    fn remembered(&self) -> usize {
        self.0.lock().unwrap().remembered
    }

    fn pin(&self) -> Option<String> {
        self.0.lock().unwrap().pin.clone()
    }
}

impl TargetStore for FakeStore {
    fn current(&mut self) -> Result<(Option<Gateway>, Option<String>)> {
        let mut state = self.0.lock().unwrap();
        if let Some(halt) = state.cancel_on_refresh.take() {
            halt.send(true).unwrap();
        }
        Ok((state.route, state.pin.clone()))
    }

    fn remember(&mut self, lane: &Lane, fp: &str) -> Result<()> {
        let mut state = self.0.lock().unwrap();
        check_pin(lane, state.pin.as_deref(), None)?;
        state.pin = Some(fp.to_owned());
        state.remembered += 1;
        Ok(())
    }
}

#[derive(Default)]
struct LinkCounters {
    inspect: AtomicUsize,
    requests: AtomicUsize,
    cancelled: AtomicUsize,
    close: AtomicUsize,
    drop: AtomicUsize,
}

impl LinkCounters {
    fn inspect(&self) -> usize {
        self.inspect.load(Ordering::SeqCst)
    }
    fn close(&self) -> usize {
        self.close.load(Ordering::SeqCst)
    }
    fn drop_count(&self) -> usize {
        self.drop.load(Ordering::SeqCst)
    }
}

struct FakeLink {
    response: &'static [u8],
    counters: Arc<LinkCounters>,
    wait: bool,
    cancel: watch::Receiver<bool>,
}

impl std::io::Read for FakeLink {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        self.counters.inspect.fetch_add(1, Ordering::SeqCst);
        if self.wait {
            tokio::runtime::Handle::current().block_on(async {
                let _signal = timeout(Duration::from_secs(4), self.cancel.wait_for(|v| *v))
                    .await
                    .unwrap()
                    .unwrap();
            });
            self.counters.cancelled.fetch_add(1, Ordering::SeqCst);
        }
        self.response.read(buf)
    }
}

impl std::io::Write for FakeLink {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        assert!(bytes.starts_with(&[3, 0]));
        self.counters.requests.fetch_add(1, Ordering::SeqCst);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl peer::Transport for FakeLink {
    fn local_addr(&self) -> std::io::Result<std::net::SocketAddr> {
        panic!("login must not start on EOF")
    }
    fn set_read_timeout(&self, limit: Option<Duration>) -> std::io::Result<()> {
        assert!(limit.is_some());
        Ok(())
    }
    fn set_write_timeout(&self, limit: Option<Duration>) -> std::io::Result<()> {
        assert!(limit.is_some());
        Ok(())
    }
    fn shutdown(&self, how: Shutdown) -> std::io::Result<()> {
        assert_eq!(how, Shutdown::Both);
        self.counters.close.fetch_add(1, Ordering::SeqCst);
        Ok(())
    }
}

impl Drop for FakeLink {
    fn drop(&mut self) {
        self.counters.drop.fetch_add(1, Ordering::SeqCst);
    }
}

struct BackendState {
    response: &'static [u8],
    presented: String,
    name_matches: bool,
    cancel: Option<watch::Receiver<bool>>,
    wait_read: bool,
    stages: Vec<String>,
    auth: Result<AuthGrant, Fault>,
    auth_wait: Option<Receiver<Result<AuthGrant, Fault>>>,
    auth_calls: usize,
    open_calls: usize,
    open_wait: Option<Receiver<()>>,
    open_fault: Option<Fault>,
    candidate: Result<TargetCertificate, InspectFault>,
    link: Arc<LinkCounters>,
    auth_completed: Arc<AtomicUsize>,
}

struct FakeBackend(Mutex<BackendState>);

impl FakeBackend {
    fn new(candidate: TargetCertificate) -> Arc<Self> {
        Arc::new(Self(Mutex::new(BackendState {
            response: &[],
            presented: "ac".repeat(32),
            name_matches: true,
            cancel: None,
            wait_read: false,
            stages: vec![],
            auth: Ok(AuthGrant::Separate),
            auth_wait: None,
            auth_calls: 0,
            open_calls: 0,
            open_wait: None,
            open_fault: None,
            candidate: Ok(candidate),
            link: Arc::default(),
            auth_completed: Arc::default(),
        })))
    }

    fn refusing() -> Arc<Self> {
        let backend = Self::new(fixed_cert("11"));
        backend.0.lock().unwrap().auth = Err(Fault::AuthRefused);
        backend
    }

    fn waiting(
        candidate: TargetCertificate,
    ) -> (
        Arc<Self>,
        Sender<Result<AuthGrant, Fault>>,
        Arc<AtomicUsize>,
    ) {
        let (tx, rx) = std::sync::mpsc::channel();
        let backend = Self::new(candidate);
        let completed = Arc::clone(&backend.0.lock().unwrap().auth_completed);
        backend.0.lock().unwrap().auth_wait = Some(rx);
        (backend, tx, completed)
    }

    fn open_fault(self: &Arc<Self>, fault: Fault) -> Arc<Self> {
        self.0.lock().unwrap().open_fault = Some(fault);
        Arc::clone(self)
    }

    fn inspect_fault(self: &Arc<Self>, fault: InspectFault) -> Arc<Self> {
        self.0.lock().unwrap().candidate = Err(fault);
        Arc::clone(self)
    }

    fn auth_calls(&self) -> usize {
        self.0.lock().unwrap().auth_calls
    }
    fn open_calls(&self) -> usize {
        self.0.lock().unwrap().open_calls
    }
    fn link(&self) -> Arc<LinkCounters> {
        Arc::clone(&self.0.lock().unwrap().link)
    }
}

impl Backend for FakeBackend {
    fn verify(
        &self,
        host: &str,
        port: u16,
        _pin: &str,
        cancel: watch::Receiver<bool>,
    ) -> Result<GatewayEvidence, Fault> {
        let mut state = self.0.lock().unwrap();
        state.stages.push(format!("verify {host}:{port}"));
        state.cancel = Some(cancel);
        Ok(GatewayEvidence {
            leaf_hex: state.presented.clone(),
            name_matches: state.name_matches,
        })
    }

    fn authorize(
        &self,
        _route: Gateway,
        target_host: &str,
        target_port: u16,
        _input: Option<SecretText>,
    ) -> Result<AuthGrant, Fault> {
        let wait = {
            let mut state = self.0.lock().unwrap();
            state
                .stages
                .push(format!("auth {target_host}:{target_port}"));
            state.auth_calls += 1;
            state.auth_wait.take()
        };
        if let Some(rx) = wait {
            let result = rx.recv().unwrap_or(Err(Fault::Worker));
            self.0
                .lock()
                .unwrap()
                .auth_completed
                .fetch_add(1, Ordering::SeqCst);
            return result;
        }
        self.0.lock().unwrap().auth
    }

    fn open(
        &self,
        _route: Gateway,
        _grant: AuthGrant,
        target_host: &str,
        target_port: u16,
    ) -> Result<peer::Channel, Fault> {
        let mut state = self.0.lock().unwrap();
        state
            .stages
            .push(format!("open {target_host}:{target_port}"));
        state.open_calls += 1;
        if let Some(wait) = state.open_wait.take() {
            drop(state);
            wait.recv_timeout(Duration::from_secs(4)).unwrap();
            state = self.0.lock().unwrap();
        }
        if let Some(fault) = state.open_fault {
            return Err(fault);
        }
        Ok(peer::Channel::new(Box::new(FakeLink {
            response: state.response,
            counters: Arc::clone(&state.link),
            cancel: state.cancel.clone().unwrap(),
            wait: state.wait_read,
        })))
    }
}

fn route(endpoint: &str, byte: &str) -> Gateway {
    Gateway::try_from(format!("{endpoint} {}", byte.repeat(32))).unwrap()
}

async fn until(mut ready: impl FnMut() -> bool) {
    timeout(Duration::from_secs(2), async {
        while !ready() {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn gateway_late_open_is_closed_once_without_inspection() {
    let g = route("gw.invalid:443", "ac");
    let backend = FakeBackend::new(fixed_cert("ab"));
    let (release, wait) = std::sync::mpsc::channel();
    backend.0.lock().unwrap().open_wait = Some(wait);
    let counters = backend.link();
    let (lane, halt, mut rx) = fixture(Language::En);
    let direct = Arc::new(AtomicUsize::new(0));
    let task = client(
        lane.clone(),
        FakeStore::new(Some(g), None),
        backend.clone(),
        Some(g),
        direct.clone(),
    );
    let mut statuses = vec![];
    answer_trust(&lane, &await_prompt(&mut rx, &mut statuses).await, true);
    answer_login(&lane, &await_prompt(&mut rx, &mut statuses).await, true);
    until(|| backend.open_calls() == 1).await;
    halt.send(true).unwrap();
    let error = finish(task).await.unwrap_err();
    assert_eq!(error.downcast_ref::<Fault>(), Some(&Fault::Cancelled));
    assert!(*backend.0.lock().unwrap().cancel.as_ref().unwrap().borrow());
    release.send(()).unwrap();
    until(|| counters.drop_count() == 1).await;
    assert_eq!(direct.load(Ordering::SeqCst), 0);
    assert_eq!(counters.requests.load(Ordering::SeqCst), 0);
    assert_eq!(counters.inspect(), 0);
    assert_eq!(counters.close(), 1);
    no_more_prompts(&mut rx, &mut statuses);
}

fn fixed_cert(byte: &str) -> TargetCertificate {
    TargetCertificate {
        fingerprint: format!("SHA256:{}", byte.repeat(32)),
        name_mismatch: false,
    }
}

fn fixture(lang: Language) -> (Lane, watch::Sender<bool>, Receiver<Event>) {
    let (tx, rx) = sync_channel(64);
    let (halt, stop) = watch::channel(false);
    let lane = Lane {
        id: 33,
        lang,
        bus: Bus(tx),
        stop,
        gate: Arc::default(),
        ready: Arc::default(),
        connected_at: Arc::default(),
    };
    (lane, halt, rx)
}

fn start_flow(
    lane: Lane,
    store: FakeStore,
    backend: Arc<FakeBackend>,
    route: Gateway,
    target_host: &str,
    target_port: u16,
    activation: Arc<AtomicUsize>,
) -> JoinHandle<Result<()>> {
    let host = target_host.to_owned();
    backend.0.lock().unwrap().presented = route.parts().unwrap().2.into();
    tokio::spawn(async move {
        let mut store = store;
        let model = backend.clone();
        let (_stop, link, fp) = establish(
            &lane,
            route,
            &host,
            target_port,
            &mut store,
            backend,
            move |link, _known| {
                model.link().inspect.fetch_add(1, Ordering::SeqCst);
                let cert = model.0.lock().unwrap().candidate.clone()?;
                Ok((link, cert))
            },
        )
        .await?;
        assert_eq!(store.pin(), Some(fp));
        activation.fetch_add(1, Ordering::SeqCst);
        drop(link);
        Ok(())
    })
}

async fn await_prompt(rx: &mut Receiver<Event>, statuses: &mut Vec<String>) -> Event {
    tokio::time::timeout(Duration::from_secs(2), async {
        loop {
            match rx.try_recv() {
                Ok(Event::State { message, .. }) => statuses.push(message),
                Ok(event) => return event,
                Err(TryRecvError::Empty) => {
                    tokio::time::sleep(Duration::from_millis(1)).await;
                }
                Err(TryRecvError::Disconnected) => panic!("event bus disconnected"),
            }
        }
    })
    .await
    .expect("timed out waiting for a prompt")
}

fn answer_trust(lane: &Lane, event: &Event, accept: bool) {
    let Event::GatewayTrust {
        request,
        fingerprint,
        ..
    } = event
    else {
        panic!("expected trust prompt");
    };
    answer(
        &lane.gate,
        Reply::GatewayTrust {
            request: *request,
            fingerprint: fingerprint.clone(),
            accept,
        },
    )
    .unwrap();
}

fn answer_login(lane: &Lane, event: &Event, accept: bool) {
    let Event::GatewayLogin { request, .. } = event else {
        panic!("expected sign-in prompt");
    };
    answer(
        &lane.gate,
        Reply::GatewayLogin {
            request: *request,
            accept,
        },
    )
    .unwrap();
}

fn no_more_prompts(rx: &mut Receiver<Event>, statuses: &mut Vec<String>) {
    while let Ok(event) = rx.try_recv() {
        match event {
            Event::State { message, .. } => statuses.push(message),
            other => panic!("unexpected prompt {other:?}"),
        }
    }
}

async fn wait_auth_calls(backend: &FakeBackend) {
    for _ in 0..200 {
        if backend.auth_calls() > 0 {
            return;
        }
        tokio::time::sleep(Duration::from_millis(1)).await;
    }
    panic!("authorize was not entered");
}

async fn finish(task: JoinHandle<Result<()>>) -> Result<()> {
    tokio::time::timeout(Duration::from_secs(2), task)
        .await
        .expect("flow task did not finish")
        .expect("flow task panicked")
}

#[tokio::test]
async fn installed_backend_blocks_after_gateway_trust_and_names_missing_api() {
    let g = route("gw.invalid:443", "aa");
    let store = FakeStore::new(Some(g), None);
    let (lane, halt, mut rx) = fixture(Language::Ru);
    let activation = Arc::new(AtomicUsize::new(0));
    let task = client(
        lane.clone(),
        store.clone(),
        installed(),
        Some(g),
        activation.clone(),
    );
    let mut statuses = vec![];
    let event = await_prompt(&mut rx, &mut statuses).await;
    let Event::GatewayTrust {
        host,
        port,
        fingerprint,
        name_mismatch,
        ..
    } = &event
    else {
        panic!("expected gateway route trust, got {event:?}");
    };
    assert_eq!(host, "RD Gateway gw.invalid:443 → node.invalid");
    assert_eq!(*port, 3389);
    assert_eq!(
        fingerprint,
        &format!("RD Gateway SHA256:{}", "aa".repeat(32))
    );
    assert!(name_mismatch.is_none());
    answer_trust(&lane, &event, true);
    let error = finish(task).await.unwrap_err();
    assert_eq!(
        error.downcast_ref::<Fault>(),
        Some(&Fault::AuthUnavailable(AUTH_API))
    );
    let text = format!("{error:#}");
    assert!(
        text.contains("Не настроен отдельный вход RD Gateway"),
        "{text}"
    );
    assert!(text.contains(AUTH_API), "{text}");
    assert!(
        text.contains("GwClient") && text.contains("SHA256"),
        "{text}"
    );
    assert!(text.contains("Без повтора и прямого подключения"), "{text}");
    assert_eq!(activation.load(Ordering::SeqCst), 0);
    no_more_prompts(&mut rx, &mut statuses);
    halt.send(true).unwrap();
}

#[tokio::test]
async fn d8_diagnostics_installed_route_matches_editor_in_both_languages() {
    for lang in [Language::Ru, Language::En] {
        for required in [false, true] {
            let mut g = route("edge.invalid:8443", "ac");
            g.set_required(required);
            let (lane, _halt, mut rx) = fixture(lang);
            let direct = Arc::new(AtomicUsize::new(0));
            let task = client(
                lane.clone(),
                FakeStore::new(Some(g), None),
                installed(),
                Some(g),
                direct.clone(),
            );
            let mut statuses = vec![];
            answer_trust(&lane, &await_prompt(&mut rx, &mut statuses).await, true);
            let err = finish(task).await.unwrap_err();
            assert_eq!(
                err.downcast_ref::<Fault>(),
                Some(&Fault::AuthUnavailable(AUTH_API))
            );
            let message = err.to_string();
            assert!(message.contains(ptsr_model::rdp::gateway::pin_consent_limitation(lang)));
            assert!(message.contains(lang.text("Вход не выполнялся", "No sign-in")));
            assert!(message.contains(lang.text(
                "Без повтора и прямого подключения",
                "No retry or direct fallback"
            )));
            assert_eq!(direct.load(Ordering::SeqCst), 0);
            no_more_prompts(&mut rx, &mut statuses);
        }
    }
}

#[tokio::test]
async fn gateway_sign_in_refusal_after_route_trust_never_touches_target() {
    for (accepted, expected_fault) in [(true, Fault::AuthRefused), (false, Fault::LoginDeclined)] {
        let g = route("gw.invalid:443", "ab");
        let store = FakeStore::new(Some(g), None);
        let backend = FakeBackend::refusing();
        let (lane, _halt, mut rx) = fixture(Language::Ru);
        let activation = Arc::new(AtomicUsize::new(0));
        let task = start_flow(
            lane.clone(),
            store.clone(),
            backend.clone(),
            g,
            "node.invalid",
            3389,
            Arc::clone(&activation),
        );
        let mut statuses = vec![];
        let event = await_prompt(&mut rx, &mut statuses).await;
        answer_trust(&lane, &event, true);
        let event = await_prompt(&mut rx, &mut statuses).await;
        let Event::GatewayLogin { host, port, .. } = &event else {
            panic!("expected separate gateway sign-in prompt, got {event:?}");
        };
        assert_eq!(host, "gw.invalid");
        assert_eq!(*port, 443);
        assert!(
            statuses
                .iter()
                .any(|m| m.contains("отдельное подтверждение входа"))
        );
        answer_login(&lane, &event, accepted);
        let error = finish(task).await.unwrap_err();
        assert_eq!(error.downcast_ref::<Fault>(), Some(&expected_fault));
        if accepted {
            assert_eq!(backend.auth_calls(), 1);
            assert!(format!("{error:#}").contains("отклонил вход на RD Gateway"));
        } else {
            assert!(format!("{error:#}").contains("Вход на шлюз отклонён"));
            assert_eq!(backend.auth_calls(), 0);
        }
        assert_eq!(backend.open_calls(), 0);
        assert_eq!(activation.load(Ordering::SeqCst), 0);
        no_more_prompts(&mut rx, &mut statuses);
    }
}

#[tokio::test]
async fn gateway_target_refusal_closes_channel_without_nla_or_activation() {
    let g = route("gw.invalid:443", "ac");
    let target = fixed_cert("bb");
    let store = FakeStore::new(Some(g), None);
    let backend = FakeBackend::new(target.clone());
    let counters = backend.link();
    let (lane, _halt, mut rx) = fixture(Language::Ru);
    let activation = Arc::new(AtomicUsize::new(0));
    let task = start_flow(
        lane.clone(),
        store.clone(),
        backend.clone(),
        g,
        "node.invalid",
        3389,
        Arc::clone(&activation),
    );
    let mut statuses = vec![];
    let event = await_prompt(&mut rx, &mut statuses).await;
    answer_trust(&lane, &event, true);
    answer_login(&lane, &await_prompt(&mut rx, &mut statuses).await, true);
    let event = await_prompt(&mut rx, &mut statuses).await;
    let Event::GatewayTrust {
        name_mismatch: Some(false),
        host,
        port,
        fingerprint,
        ..
    } = &event
    else {
        panic!("expected target certificate prompt, got {event:?}");
    };
    assert_eq!(host, "node.invalid");
    assert_eq!(*port, 3389);
    assert_eq!(fingerprint, &target.fingerprint);
    answer_trust(&lane, &event, false);
    let error = finish(task).await.unwrap_err();
    assert_eq!(error.downcast_ref::<Fault>(), Some(&Fault::TargetDenied));
    let text = format!("{error:#}");
    assert!(
        text.contains("Канал RD Gateway закрыт, NLA не начиналась"),
        "{text}"
    );
    assert_eq!(backend.auth_calls(), 1);
    assert_eq!(backend.open_calls(), 1);
    assert_eq!(counters.inspect(), 1);
    assert_eq!(counters.close(), 1);
    assert_eq!(activation.load(Ordering::SeqCst), 0);
    assert_eq!(store.pin(), None);
    assert_eq!(store.remembered(), 0);
    no_more_prompts(&mut rx, &mut statuses);
}

#[tokio::test]
async fn gateway_model_both_consents_return_one_owned_channel() {
    let g = route("gw.invalid:443", "ad");
    let target = fixed_cert("cd");
    let store = FakeStore::new(Some(g), None);
    let backend = FakeBackend::new(target.clone());
    let counters = backend.link();
    let (lane, _halt, mut rx) = fixture(Language::Ru);
    let activation = Arc::new(AtomicUsize::new(0));
    let task = start_flow(
        lane.clone(),
        store.clone(),
        backend.clone(),
        g,
        "node.invalid",
        3389,
        Arc::clone(&activation),
    );
    let mut statuses = vec![];
    let first = await_prompt(&mut rx, &mut statuses).await;
    assert!(matches!(
        first,
        Event::GatewayTrust {
            name_mismatch: None,
            ..
        }
    ));
    answer_trust(&lane, &first, true);
    let second = await_prompt(&mut rx, &mut statuses).await;
    assert!(matches!(second, Event::GatewayLogin { .. }));
    answer_login(&lane, &second, true);
    let third = await_prompt(&mut rx, &mut statuses).await;
    let third_host = match &third {
        Event::GatewayTrust {
            host,
            name_mismatch: Some(false),
            ..
        } => host.clone(),
        other => panic!("expected target trust, got {other:?}"),
    };
    assert_eq!(third_host, "node.invalid");
    answer_trust(&lane, &third, true);
    finish(task).await.unwrap();
    no_more_prompts(&mut rx, &mut statuses);
    assert_eq!(activation.load(Ordering::SeqCst), 1);
    assert_eq!(backend.auth_calls(), 1);
    assert_eq!(backend.open_calls(), 1);
    assert_eq!(counters.inspect(), 1);
    assert_eq!(counters.close(), 1);
    assert_eq!(counters.drop_count(), 1);
    assert_eq!(store.pin(), Some(target.fingerprint.clone()));
    assert_eq!(store.remembered(), 1);
    assert!(
        statuses
            .iter()
            .any(|m| m.contains("оба доверия подтверждены"))
    );
}

#[tokio::test]
async fn gateway_channel_and_target_inspection_errors_are_distinct() {
    for (fault, expected, other) in [
        (
            InspectFault::Channel("read"),
            "Канал RD Gateway прерван во время проверки цели",
            "Проверка цели не пройдена",
        ),
        (
            InspectFault::Target("certificate"),
            "Проверка цели не пройдена",
            "Канал RD Gateway прерван",
        ),
    ] {
        let g = route("gw.invalid:443", "ae");
        let store = FakeStore::new(Some(g), None);
        let backend = FakeBackend::new(fixed_cert("cc")).inspect_fault(fault);
        let counters = backend.link();
        let (lane, _halt, mut rx) = fixture(Language::Ru);
        let activation = Arc::new(AtomicUsize::new(0));
        let task = start_flow(
            lane.clone(),
            store.clone(),
            backend,
            g,
            "node.invalid",
            3389,
            Arc::clone(&activation),
        );
        let mut statuses = vec![];
        let event = await_prompt(&mut rx, &mut statuses).await;
        answer_trust(&lane, &event, true);
        answer_login(&lane, &await_prompt(&mut rx, &mut statuses).await, true);
        let error = finish(task).await.unwrap_err();
        assert_eq!(error.downcast_ref::<Fault>(), Some(&Fault::Inspect(fault)));
        let text = format!("{error:#}");
        assert!(text.contains(expected), "{text}");
        assert!(!text.contains(other), "{text}");
        assert_eq!(counters.close(), 1);
        assert_eq!(activation.load(Ordering::SeqCst), 0);
        no_more_prompts(&mut rx, &mut statuses);
    }
}

#[tokio::test]
async fn gateway_open_failure_is_channel_specific_and_never_target() {
    let g = route("gw.invalid:443", "af");
    let store = FakeStore::new(Some(g), None);
    let backend = FakeBackend::new(fixed_cert("dd")).open_fault(Fault::Channel("HTTPS"));
    let (lane, _halt, mut rx) = fixture(Language::Ru);
    let activation = Arc::new(AtomicUsize::new(0));
    let task = start_flow(
        lane.clone(),
        store.clone(),
        backend.clone(),
        g,
        "node.invalid",
        3389,
        Arc::clone(&activation),
    );
    let mut statuses = vec![];
    let event = await_prompt(&mut rx, &mut statuses).await;
    answer_trust(&lane, &event, true);
    answer_login(&lane, &await_prompt(&mut rx, &mut statuses).await, true);
    let error = finish(task).await.unwrap_err();
    assert_eq!(
        error.downcast_ref::<Fault>(),
        Some(&Fault::Channel("HTTPS"))
    );
    let text = format!("{error:#}");
    assert!(
        text.contains("Канал RD Gateway прерван на этапе HTTPS"),
        "{text}"
    );
    assert_eq!(backend.open_calls(), 1);
    assert_eq!(activation.load(Ordering::SeqCst), 0);
    assert_eq!(store.pin(), None);
}

#[tokio::test]
async fn gateway_cancel_during_sign_in_discards_late_result() {
    let g = route("gw.invalid:443", "ba");
    let store = FakeStore::new(Some(g), None);
    let (backend, provider_tx, completed) = FakeBackend::waiting(fixed_cert("ee"));
    let (lane, halt, mut rx) = fixture(Language::Ru);
    let activation = Arc::new(AtomicUsize::new(0));
    let task = start_flow(
        lane.clone(),
        store.clone(),
        backend.clone(),
        g,
        "node.invalid",
        3389,
        Arc::clone(&activation),
    );
    let mut statuses = vec![];
    let event = await_prompt(&mut rx, &mut statuses).await;
    answer_trust(&lane, &event, true);
    answer_login(&lane, &await_prompt(&mut rx, &mut statuses).await, true);
    wait_auth_calls(&backend).await;
    halt.send(true).unwrap();
    let error = finish(task).await.unwrap_err();
    assert_eq!(error.downcast_ref::<Fault>(), Some(&Fault::Cancelled));
    assert!(format!("{error:#}").contains("отменено"));
    provider_tx.send(Ok(AuthGrant::Separate)).unwrap();
    for _ in 0..200 {
        if completed.load(Ordering::SeqCst) == 1 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(1)).await;
    }
    assert_eq!(completed.load(Ordering::SeqCst), 1, "worker returns late");
    tokio::time::sleep(Duration::from_millis(20)).await;
    assert_eq!(activation.load(Ordering::SeqCst), 0);
    assert_eq!(backend.open_calls(), 0);
    no_more_prompts(&mut rx, &mut statuses);
}

#[tokio::test]
async fn gateway_cancel_at_sign_in_prompt_never_authorizes() {
    let g = route("gw.invalid:443", "bb");
    let store = FakeStore::new(Some(g), None);
    let backend = FakeBackend::new(fixed_cert("ef"));
    let (lane, halt, mut rx) = fixture(Language::Ru);
    let activation = Arc::new(AtomicUsize::new(0));
    let task = start_flow(
        lane.clone(),
        store.clone(),
        backend.clone(),
        g,
        "node.invalid",
        3389,
        Arc::clone(&activation),
    );
    let mut statuses = vec![];
    let event = await_prompt(&mut rx, &mut statuses).await;
    answer_trust(&lane, &event, true);
    let event = await_prompt(&mut rx, &mut statuses).await;
    assert!(matches!(event, Event::GatewayLogin { .. }));
    halt.send(true).unwrap();
    let error = finish(task).await.unwrap_err();
    assert_eq!(error.downcast_ref::<Fault>(), Some(&Fault::Cancelled));
    assert_eq!(backend.auth_calls(), 0);
    assert_eq!(backend.open_calls(), 0);
    assert_eq!(activation.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn gateway_route_change_requires_new_trust_and_discards_old_authorization() {
    let g1 = route("gw1.invalid:443", "bc");
    let g2 = route("gw2.invalid:443", "bd");
    let target = fixed_cert("fa");
    let store = FakeStore::new(Some(g1), None);
    let (backend, provider_tx, completed) = FakeBackend::waiting(target.clone());
    let (lane, _halt, mut rx) = fixture(Language::Ru);
    let activation = Arc::new(AtomicUsize::new(0));
    let task = start_flow(
        lane.clone(),
        store.clone(),
        backend.clone(),
        g1,
        "node.invalid",
        3389,
        Arc::clone(&activation),
    );
    let mut statuses = vec![];
    let event = await_prompt(&mut rx, &mut statuses).await;
    answer_trust(&lane, &event, true);
    answer_login(&lane, &await_prompt(&mut rx, &mut statuses).await, true);
    wait_auth_calls(&backend).await;
    store.change_route(Some(g2));
    provider_tx.send(Ok(AuthGrant::Separate)).unwrap();
    for _ in 0..200 {
        if completed.load(Ordering::SeqCst) == 1 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(1)).await;
    }
    let error = finish(task).await.unwrap_err();
    assert_eq!(error.downcast_ref::<Fault>(), Some(&Fault::RouteChanged));
    assert!(format!("{error:#}").contains("Маршрут RD Gateway изменён"));
    assert_eq!(activation.load(Ordering::SeqCst), 0);
    assert_eq!(backend.open_calls(), 0);

    let backend2 = FakeBackend::new(target.clone());
    let activation2 = Arc::new(AtomicUsize::new(0));
    let task2 = start_flow(
        lane.clone(),
        store.clone(),
        backend2.clone(),
        g2,
        "node.invalid",
        3389,
        Arc::clone(&activation2),
    );
    let event = await_prompt(&mut rx, &mut statuses).await;
    let Event::GatewayTrust {
        host, fingerprint, ..
    } = &event
    else {
        panic!("expected new route trust for G2");
    };
    assert!(host.contains("gw2.invalid:443"));
    assert_eq!(
        fingerprint,
        &format!("RD Gateway SHA256:{}", "bd".repeat(32))
    );
    answer_trust(&lane, &event, true);
    let event = await_prompt(&mut rx, &mut statuses).await;
    assert!(matches!(event, Event::GatewayLogin { .. }));
    answer_login(&lane, &event, true);
    let event = await_prompt(&mut rx, &mut statuses).await;
    answer_trust(&lane, &event, true);
    finish(task2).await.unwrap();
    assert_eq!(activation2.load(Ordering::SeqCst), 1);
    assert_eq!(backend2.open_calls(), 1);
    assert_eq!(store.pin(), Some(target.fingerprint));
}

fn synthetic_target() -> ProfileMeta {
    ProfileMeta {
        id: "direct".into(),
        name: "PRIVATE".into(),
        folder: String::new(),
        protocol: ptsr_model::Protocol::Rdp,
        host: "node.invalid".into(),
        port: 3389,
        username: "user".into(),
        has_password: false,
        gateway: None,
        icon: None,
        resolution: Default::default(),
        rdp_options: Default::default(),
        tags: vec![],
    }
}

#[test]
fn a2_factory_requires_both_explicit_policies_and_distinct_prompts() {
    let mut profile = synthetic_target();
    profile.username = "desk@LAB.INVALID".into();
    profile.rdp_options.nla = Nla::SystemKerberosOnly;
    let mut gw = route("edge.invalid:8443", "ac");
    assert!(gw.set_identity("entry@LAB.INVALID"));
    assert_eq!(strict_pair(&profile, gw, true), Err(Fault::KerberosPolicy));
    assert_eq!(strict_pair(&profile, gw, false), Ok(false));
    gw.set_system_http(true);
    profile.rdp_options.rd_gateway = Some(gw);
    let saved = serde_json::to_vec(&profile.rdp_options).unwrap();
    let decoded: ptsr_model::rdp::Options = serde_json::from_slice(&saved).unwrap();
    assert_eq!(decoded, profile.rdp_options);
    assert_eq!(
        ironrdp_mstsgu::GwClient::system_kerberos_available(),
        cfg!(target_os = "linux")
    );
    assert_eq!(strict_pair(&profile, gw, true), Ok(true));
    assert_eq!(strict_pair(&profile, gw, false), Err(Fault::KerberosPolicy));
    for lang in [Language::En, Language::Ru] {
        let (lane, _stop, _events) = fixture(lang);
        let choice = for_profile(&lane, &profile, None);
        assert_eq!(choice.is_ok(), cfg!(target_os = "linux"));
        if let Ok(provider) = choice {
            assert!(provider.needs_input());
        }
        let label = gateway_password_label(&lane, &gw, "edge.invalid", 8443);
        assert!(label.contains("entry@LAB.INVALID") && !label.contains("desk@"));
        assert!(
            label.contains("KDC")
                && label.contains("TLS")
                && label.contains("OUT")
                && label.contains("IN")
        );
        assert!(label.contains(lang.text("отдельно", "separately")));
    }
    profile.host = "127.0.0.1".into();
    assert_eq!(strict_pair(&profile, gw, true), Err(Fault::KerberosPolicy));
    profile.host = "node.invalid".into();
    profile.rdp_options.nla = Nla::default();
    assert_eq!(strict_pair(&profile, gw, true), Err(Fault::KerberosPolicy));
}

fn client(
    lane: Lane,
    mut store: FakeStore,
    backend: Arc<dyn Backend>,
    gateway: Option<Gateway>,
    direct: Arc<AtomicUsize>,
) -> JoinHandle<Result<()>> {
    tokio::spawn(async move {
        let mut profile = synthetic_target();
        profile.rdp_options.rd_gateway = gateway;
        let outcome = connect_target(&lane, &profile, &mut store, backend, |host, port| {
            assert_eq!((host.as_str(), port), ("node.invalid", 3389));
            direct.fetch_add(1, Ordering::SeqCst);
            std::future::ready(Err(std::io::ErrorKind::NotConnected.into()))
        })
        .await?;
        assert!(gateway.is_none() && outcome.is_none());
        Ok(())
    })
}

#[tokio::test]
async fn gateway_client_decline_or_route_edit_cannot_reach_either_transport() {
    let g = route("edge.invalid:8443", "ac");
    for (saved, selected) in [(Some(g), Some(g)), (None, Some(g)), (Some(g), None)] {
        let backend = FakeBackend::new(fixed_cert("cd"));
        let direct = Arc::new(AtomicUsize::new(0));
        let (lane, _halt, mut rx) = fixture(Language::En);
        let mut statuses = vec![];
        let task = client(
            lane.clone(),
            FakeStore::new(saved, None),
            backend.clone(),
            selected,
            direct.clone(),
        );
        if saved == selected {
            answer_trust(&lane, &await_prompt(&mut rx, &mut statuses).await, false);
        }
        let err = finish(task).await.unwrap_err();
        if saved == selected {
            assert_eq!(err.downcast_ref::<Fault>(), Some(&Fault::RouteDeclined));
            assert!(err.to_string().contains("route declined"));
        } else {
            assert_eq!(err.downcast_ref::<Fault>(), Some(&Fault::RouteChanged));
        }
        assert!(backend.0.lock().unwrap().stages.is_empty());
        assert_eq!(direct.load(Ordering::SeqCst), 0);
        no_more_prompts(&mut rx, &mut statuses);
    }
}

#[tokio::test]
async fn gateway_model_pinned_target_change_is_not_a_new_trust_prompt() {
    let g = route("edge.invalid:443", "ac");
    let old = fixed_cert("de").fingerprint;
    let store = FakeStore::new(Some(g), Some(&old));
    let backend = FakeBackend::new(fixed_cert("cd"));
    let (lane, _halt, mut rx) = fixture(Language::En);
    let mut statuses = vec![];
    let task = start_flow(
        lane.clone(),
        store.clone(),
        backend.clone(),
        g,
        "node.invalid",
        3389,
        Arc::default(),
    );
    answer_trust(&lane, &await_prompt(&mut rx, &mut statuses).await, true);
    answer_login(&lane, &await_prompt(&mut rx, &mut statuses).await, true);
    assert_eq!(
        finish(task).await.unwrap_err().downcast_ref::<Fault>(),
        Some(&Fault::CertificateChanged)
    );
    assert_eq!(store.pin(), Some(old));
    assert_eq!(store.remembered(), 0);
    assert_eq!(backend.link().close(), 1);
    no_more_prompts(&mut rx, &mut statuses);
}

#[tokio::test]
async fn gateway_client_checks_presented_name_and_pin_before_login() {
    for (name_matches, pin) in [(false, "ac"), (true, "00")] {
        let g = route("edge.invalid:8443", pin);
        let backend = FakeBackend::new(fixed_cert("cd"));
        backend.0.lock().unwrap().name_matches = name_matches;
        let (lane, _halt, mut rx) = fixture(Language::En);
        let direct = Arc::new(AtomicUsize::new(0));
        let task = client(
            lane.clone(),
            FakeStore::new(Some(g), None),
            backend.clone(),
            Some(g),
            direct.clone(),
        );
        let mut statuses = vec![];
        answer_trust(&lane, &await_prompt(&mut rx, &mut statuses).await, true);
        let err = finish(task).await.unwrap_err();
        assert_eq!(err.downcast_ref::<Fault>(), Some(&Fault::GatewayTrust));
        assert_eq!(
            backend.0.lock().unwrap().stages,
            ["verify edge.invalid:8443"]
        );
        assert_eq!(direct.load(Ordering::SeqCst), 0);
        no_more_prompts(&mut rx, &mut statuses);
    }
}

#[tokio::test]
async fn gateway_client_reaches_peer_or_stops_at_exact_stage() {
    for expected in [
        Fault::AuthRefused,
        Fault::LoginMode,
        Fault::RouteDenied,
        Fault::TransportUnavailable(TRANSPORT_API),
        Fault::Inspect(InspectFault::Channel("I/O")),
        Fault::Cancelled,
    ] {
        let mut g = route("edge.invalid:8443", "AC");
        g.set_required(expected == Fault::LoginMode);
        let backend = FakeBackend::new(fixed_cert("cd"));
        {
            let mut state = backend.0.lock().unwrap();
            state.auth = if expected == Fault::AuthRefused {
                Err(Fault::AuthRefused)
            } else {
                Ok(AuthGrant::ProviderDefault)
            };
            state.wait_read = expected == Fault::Cancelled;
            if matches!(
                expected,
                Fault::RouteDenied | Fault::TransportUnavailable(_)
            ) {
                state.open_fault = Some(expected);
            }
        }
        let store = FakeStore::new(Some(g), None);
        let counters = backend.link();
        let (lane, halt, mut rx) = fixture(Language::En);
        let direct = Arc::new(AtomicUsize::new(0));
        let task = client(
            lane.clone(),
            store.clone(),
            backend.clone(),
            Some(g),
            direct.clone(),
        );
        let mut statuses = vec![];
        let route_prompt = await_prompt(&mut rx, &mut statuses).await;
        assert!(backend.0.lock().unwrap().stages.is_empty());
        answer_trust(&lane, &route_prompt, true);
        let login = await_prompt(&mut rx, &mut statuses).await;
        assert!(
            matches!(&login, Event::GatewayLogin { host, port: 8443, .. } if host == "edge.invalid")
        );
        assert_eq!(
            backend.0.lock().unwrap().stages,
            ["verify edge.invalid:8443"]
        );
        answer_login(&lane, &login, true);
        if expected == Fault::Cancelled {
            until(|| counters.inspect() == 1).await;
            halt.send(true).unwrap();
        }
        let err = finish(task).await.unwrap_err();
        assert_eq!(err.downcast_ref::<Fault>(), Some(&expected));
        let mut stages = vec!["verify edge.invalid:8443", "auth node.invalid:3389"];
        if !matches!(expected, Fault::AuthRefused | Fault::LoginMode) {
            stages.push("open node.invalid:3389");
        }
        assert_eq!(backend.0.lock().unwrap().stages, stages);
        let reached = usize::from(matches!(expected, Fault::Inspect(_) | Fault::Cancelled));
        if reached == 1 {
            until(|| counters.drop_count() == 1).await;
        }
        assert_eq!(counters.requests.load(Ordering::SeqCst), reached);
        assert_eq!(counters.inspect(), reached);
        assert_eq!(counters.close(), reached);
        assert_eq!(
            counters.cancelled.load(Ordering::SeqCst),
            usize::from(expected == Fault::Cancelled)
        );
        assert_eq!(direct.load(Ordering::SeqCst), 0);
        assert_eq!(store.remembered(), 0);
        no_more_prompts(&mut rx, &mut statuses);
    }
}

#[test]
fn gateway_refresh_never_adopts_an_edited_route() {
    let mut original = synthetic_target();
    let g = route("edge.invalid:443", "ac");
    original.rdp_options.rd_gateway = Some(g);
    refresh_rdp_destination(vec![original.clone()], &mut original).unwrap();
    for edited in [None, Some(route("other.invalid:443", "ac"))] {
        let mut row = original.clone();
        row.rdp_options.rd_gateway = edited;
        let err = refresh_rdp_destination(vec![row], &mut original).unwrap_err();
        assert_eq!(err.downcast_ref::<Fault>(), Some(&Fault::RouteChanged));
        assert_eq!(original.rdp_options.rd_gateway, Some(g));
    }
    let mut row = original.clone();
    row.host = "other.invalid".into();
    assert!(refresh_rdp_destination(vec![row], &mut original).is_err());
}

#[tokio::test]
async fn gateway_manual_reconnect_reports_explicit_target_refusal() {
    // Same negative ConnectionConfirm as ptsr-rdp/tests/negotiation.rs, in memory only.
    const REFUSAL: &[u8] = &[3, 0, 0, 19, 14, 0xd0, 0, 0, 0, 0, 0, 3, 0, 8, 0, 5, 0, 0, 0];
    let g = route("edge.invalid:8443", "ac");
    let store = FakeStore::new(Some(g), None);
    let (lane, _halt, mut rx) = fixture(Language::En);
    let direct = Arc::new(AtomicUsize::new(0));
    let mut statuses = vec![];
    let mut previous = None;
    for response in [&[][..], REFUSAL] {
        let backend = FakeBackend::new(fixed_cert("cd"));
        backend.0.lock().unwrap().response = response;
        let task = client(
            lane.clone(),
            store.clone(),
            backend.clone(),
            Some(g),
            direct.clone(),
        );
        let consent = await_prompt(&mut rx, &mut statuses).await;
        assert!(backend.0.lock().unwrap().stages.is_empty());
        answer_trust(&lane, &consent, true);
        let login = await_prompt(&mut rx, &mut statuses).await;
        let Event::GatewayLogin { request, .. } = &login else {
            panic!("expected a fresh gateway sign-in");
        };
        assert_ne!(previous.replace(*request), Some(*request));
        assert_eq!(backend.auth_calls(), 0);
        answer_login(&lane, &login, true);
        let err = finish(task).await.unwrap_err();
        assert_eq!(
            backend.0.lock().unwrap().stages,
            [
                "verify edge.invalid:8443",
                "auth node.invalid:3389",
                "open node.invalid:3389"
            ]
        );
        assert_eq!(backend.link().requests.load(Ordering::SeqCst), 1);
        assert_eq!(backend.link().close(), 1);
        assert_eq!(direct.load(Ordering::SeqCst), 0);
        assert_eq!(store.remembered(), 0);
        no_more_prompts(&mut rx, &mut statuses);
        if response.is_empty() {
            assert_eq!(
                err.downcast_ref::<Fault>(),
                Some(&Fault::Inspect(InspectFault::Channel("I/O")))
            );
        } else {
            assert_eq!(
                err.downcast_ref::<Fault>(),
                Some(&Fault::Inspect(InspectFault::TargetRefused(5)))
            );
            let text = err.to_string();
            assert!(
                text.contains("Target refused RDP negotiation (code 5)"),
                "{text}"
            );
        }
    }
}

#[tokio::test]
async fn gateway_client_rejects_unsupported_target_mode_after_separate_sign_in() {
    let mut g = route("edge.invalid:8443", "ac");
    g.set_required(true);
    let backend = FakeBackend::new(fixed_cert("cd"));
    backend.0.lock().unwrap().response = &[3, 0, 0, 11, 6, 0xd0, 0, 0, 0, 0, 0];
    let (lane, _halt, mut rx) = fixture(Language::Ru);
    let direct = Arc::new(AtomicUsize::new(0));
    let task = client(
        lane.clone(),
        FakeStore::new(Some(g), None),
        backend.clone(),
        Some(g),
        direct.clone(),
    );
    let mut statuses = vec![];
    answer_trust(&lane, &await_prompt(&mut rx, &mut statuses).await, true);
    answer_login(&lane, &await_prompt(&mut rx, &mut statuses).await, true);
    let err = finish(task).await.unwrap_err();
    assert_eq!(
        err.downcast_ref::<Fault>(),
        Some(&Fault::Inspect(InspectFault::TargetMode))
    );
    assert!(
        err.to_string()
            .contains("Целевой узел не выбрал требуемый режим")
    );
    assert_eq!(backend.auth_calls(), 1);
    assert_eq!(backend.open_calls(), 1);
    assert_eq!(backend.link().requests.load(Ordering::SeqCst), 1);
    assert_eq!(backend.link().close(), 1);
    assert_eq!(direct.load(Ordering::SeqCst), 0);
    no_more_prompts(&mut rx, &mut statuses);
}

#[tokio::test]
async fn gateway_loss_then_manual_g2_rejects_late_answers_and_cancels() {
    let first = route("edge.invalid:443", "ac");
    let second = route("other.invalid:8443", "ac");
    let store = FakeStore::new(Some(first), None);
    let (lane, halt, mut rx) = fixture(Language::En);
    let direct = Arc::new(AtomicUsize::new(0));
    let mut statuses = vec![];
    let backend = FakeBackend::new(fixed_cert("cd"));
    let task = client(
        lane.clone(),
        store.clone(),
        backend.clone(),
        Some(first),
        direct.clone(),
    );
    let old_route = await_prompt(&mut rx, &mut statuses).await;
    answer_trust(&lane, &old_route, true);
    let old_login = await_prompt(&mut rx, &mut statuses).await;
    answer_login(&lane, &old_login, true);
    let lost = finish(task).await.unwrap_err();
    assert_eq!(
        lost.downcast_ref::<Fault>(),
        Some(&Fault::Inspect(InspectFault::Channel("I/O")))
    );
    assert_eq!(backend.link().close(), 1);
    let Event::GatewayTrust {
        request,
        fingerprint,
        ..
    } = old_route
    else {
        unreachable!()
    };
    store.change_route(Some(second));
    let next = FakeBackend::new(fixed_cert("cd"));
    let task = client(
        lane.clone(),
        store.clone(),
        next.clone(),
        Some(second),
        direct.clone(),
    );
    let new_route = await_prompt(&mut rx, &mut statuses).await;
    assert!(
        matches!(&new_route, Event::GatewayTrust { host, fingerprint: fp, .. } if host.contains("other.invalid:8443") && fp == &fingerprint)
    );
    assert!(
        answer(
            &lane.gate,
            Reply::GatewayTrust {
                request,
                fingerprint,
                accept: true
            }
        )
        .is_err()
    );
    answer_trust(&lane, &new_route, true);
    let new_login = await_prompt(&mut rx, &mut statuses).await;
    let Event::GatewayLogin { request, .. } = old_login else {
        unreachable!()
    };
    assert!(matches!(new_login, Event::GatewayLogin { request: id, .. } if id != request));
    assert!(
        answer(
            &lane.gate,
            Reply::GatewayLogin {
                request,
                accept: true
            }
        )
        .is_err()
    );
    halt.send(true).unwrap();
    assert_eq!(
        finish(task).await.unwrap_err().downcast_ref::<Fault>(),
        Some(&Fault::Cancelled)
    );
    assert_eq!(next.auth_calls(), 0);
    assert_eq!(next.open_calls(), 0);
    assert_eq!(direct.load(Ordering::SeqCst), 0);
    assert_eq!(store.remembered(), 0);
    no_more_prompts(&mut rx, &mut statuses);
}

#[tokio::test]
async fn gateway_cancel_during_target_recheck_prevents_commit() {
    let g = route("edge.invalid:443", "ac");
    let store = FakeStore::new(Some(g), None);
    let backend = FakeBackend::new(fixed_cert("cd"));
    let (lane, halt, mut rx) = fixture(Language::En);
    let activation = Arc::new(AtomicUsize::new(0));
    let task = start_flow(
        lane.clone(),
        store.clone(),
        backend.clone(),
        g,
        "node.invalid",
        3389,
        activation.clone(),
    );
    let mut statuses = vec![];
    answer_trust(&lane, &await_prompt(&mut rx, &mut statuses).await, true);
    answer_login(&lane, &await_prompt(&mut rx, &mut statuses).await, true);
    let target = await_prompt(&mut rx, &mut statuses).await;
    store.0.lock().unwrap().cancel_on_refresh = Some(halt);
    answer_trust(&lane, &target, true);
    let err = finish(task).await.unwrap_err();
    assert_eq!(err.downcast_ref::<Fault>(), Some(&Fault::Cancelled));
    assert_eq!(store.remembered(), 0);
    assert_eq!(activation.load(Ordering::SeqCst), 0);
    assert_eq!(backend.link().close(), 1);
    assert!(*backend.0.lock().unwrap().cancel.as_ref().unwrap().borrow());
    no_more_prompts(&mut rx, &mut statuses);
}

#[tokio::test]
async fn gateway_cancel_at_target_closes_open_channel_without_false_status() {
    let g = route("edge.invalid:443", "ac");
    let backend = FakeBackend::new(fixed_cert("cd"));
    let store = FakeStore::new(Some(g), None);
    let (lane, halt, mut rx) = fixture(Language::Ru);
    let task = start_flow(
        lane.clone(),
        store.clone(),
        backend.clone(),
        g,
        "node.invalid",
        3389,
        Arc::default(),
    );
    let mut statuses = vec![];
    answer_trust(&lane, &await_prompt(&mut rx, &mut statuses).await, true);
    answer_login(&lane, &await_prompt(&mut rx, &mut statuses).await, true);
    let event = await_prompt(&mut rx, &mut statuses).await;
    assert!(matches!(
        event,
        Event::GatewayTrust {
            name_mismatch: Some(false),
            ..
        }
    ));
    halt.send(true).unwrap();
    let error = finish(task).await.unwrap_err();
    assert_eq!(error.downcast_ref::<Fault>(), Some(&Fault::Cancelled));
    assert!(!error.to_string().contains("не открывалась"));
    assert_eq!(backend.link().close(), 1);
    assert_eq!(store.remembered(), 0);
}

#[tokio::test]
async fn direct_profile_keeps_direct_retry_and_never_needs_gateway_backend() {
    let (lane, _halt, _rx) = fixture(Language::En);
    let profile = synthetic_target();
    assert!(profile.rdp_options.rd_gateway.is_none());
    let backend = FakeBackend::refusing();
    let calls = Arc::new(AtomicUsize::new(0));
    finish(client(
        lane.clone(),
        FakeStore::new(None, None),
        backend.clone(),
        None,
        calls.clone(),
    ))
    .await
    .unwrap();
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    assert!(backend.0.lock().unwrap().stages.is_empty());
    let lost = |pane: &Lane| cut(pane, Failure::Transport);
    assert!(matches!(
        attempt_end(&lane, None, lost(&lane)),
        End::Lost(_)
    ));
    let route = route("gw.invalid:443", "be");
    let End::Stop(reason) = attempt_end(&lane, Some(route), lost(&lane)) else {
        panic!("routed loss must not retry");
    };
    assert!(reason.to_string().contains("Automatic retry is disabled"));
    // Localized policy check only, not evidence of a stream disconnect.
    let (ru, _halt_ru, _rx_ru) = fixture(Language::Ru);
    let end = attempt_end(&ru, Some(route), lost(&ru));
    assert!(matches!(end, End::Stop(reason) if reason.to_string().contains("вручную")));
    assert!(matches!(
        attempt_end(&lane, Some(route), End::Closed),
        End::Closed
    ));
}
