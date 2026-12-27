use super::package::ProviderFactory as _;
use super::*;
use ironrdp_connector::sspi::NetworkProtocol;
use ironrdp_connector::sspi::credssp::NStatusCode;
use ironrdp_connector::sspi::generator::NetworkRequest;
use ptsr_model::rdp::{Nla, Options};
use std::collections::VecDeque;
use std::io::{Read, Write};
use std::net::SocketAddr;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize};

const KRB_OID: &[u8] = b"\x2a\x86\x48\x86\xf7\x12\x01\x02\x02";
const SPNEGO_OID: &[u8] = b"\x2b\x06\x01\x05\x05\x02";
const SELECTION: &[u8] =
    b"\xa1\x14\x30\x12\xa0\x03\x0a\x01\x01\xa1\x0b\x06\x09\x2a\x86\x48\x86\xf7\x12\x01\x02\x02";

fn offer_token() -> Vec<u8> {
    offer_with_fields(&[])
}

fn offer_with_fields(fields: &[u8]) -> Vec<u8> {
    let mut list = vec![0x30, 0];
    list.extend_from_slice(&[6, KRB_OID.len() as u8]);
    list.extend_from_slice(KRB_OID);
    list[1] = (list.len() - 2) as u8;
    let mut init = vec![0xa0, list.len() as u8];
    init.extend_from_slice(&list);
    init.extend_from_slice(fields);
    let mut seq = vec![0x30, init.len() as u8];
    seq.extend_from_slice(&init);
    let mut mech = vec![0xa0, seq.len() as u8];
    mech.extend_from_slice(&seq);
    let mut body = vec![6, SPNEGO_OID.len() as u8];
    body.extend_from_slice(SPNEGO_OID);
    body.extend_from_slice(&mech);
    let mut gss = vec![0x60, body.len() as u8];
    gss.extend_from_slice(&body);
    gss
}

#[derive(Clone, Copy)]
struct Script {
    confirmed: package::Confirmed,
    kdc: bool,
}

type Reply = package::Confirmation;
type ConfirmHook = Box<dyn FnOnce(Reply) -> Result<Reply, Failure>>;

#[derive(Default)]
struct PreparationCounts {
    acquired: AtomicUsize,
    released: AtomicUsize,
    steps: AtomicUsize,
    cancel_in_step: Option<Arc<AtomicBool>>,
}

struct PreparedHandle(Arc<PreparationCounts>);

impl Drop for PreparedHandle {
    fn drop(&mut self) {
        self.0.released.fetch_add(1, Ordering::AcqRel);
    }
}

type PrepareHook = Box<dyn FnOnce() -> Result<PreparedHandle, Failure>>;

struct ScriptFactory {
    offer: Vec<u8>,
    on_prepare: std::cell::RefCell<Option<PrepareHook>>,
    on_confirm: std::cell::RefCell<Option<ConfirmHook>>,
    targets: std::cell::RefCell<Vec<(Nla, String)>>,
    scripts: std::sync::Mutex<VecDeque<Result<Script, Failure>>>,
    opened: std::sync::Arc<AtomicUsize>,
}

impl ScriptFactory {
    fn new(scripts: Vec<Result<Script, Failure>>) -> Self {
        Self {
            scripts: std::sync::Mutex::new(scripts.into()),
            offer: offer_token(),
            on_prepare: Default::default(),
            on_confirm: Default::default(),
            targets: Default::default(),
            opened: Arc::new(AtomicUsize::new(0)),
        }
    }
}

impl package::ProviderFactory for ScriptFactory {
    fn open(
        &self,
        attempt: package::Attempt,
        mode: Nla,
        host: &str,
        _user: &str,
        _secret: SecretText,
        _key: Vec<u8>,
    ) -> Result<Box<dyn package::Provider>, Failure> {
        self.opened.fetch_add(1, Ordering::AcqRel);
        self.targets.borrow_mut().push((mode, host.to_owned()));
        let next = self
            .scripts
            .lock()
            .unwrap()
            .pop_front()
            .unwrap_or(Err(Failure::Provider));
        match next {
            Ok(script) => Ok(Box::new(FakeProvider {
                offer: self.offer.clone(),
                attempt,
                on_prepare: self.on_prepare.take(),
                handle: None,
                on_confirm: self.on_confirm.take(),
                script,
                server_calls: 0,
            })),
            Err(error) => Err(error),
        }
    }
}

struct FakeProvider {
    offer: Vec<u8>,
    attempt: package::Attempt,
    on_prepare: Option<PrepareHook>,
    handle: Option<PreparedHandle>,
    on_confirm: Option<ConfirmHook>,
    script: Script,
    server_calls: usize,
}

impl package::Provider for FakeProvider {
    fn prepare(&mut self) -> Result<(), Failure> {
        assert!(self.handle.is_none());
        self.handle = self
            .on_prepare
            .take()
            .map(|acquire| acquire())
            .transpose()?;
        Ok(())
    }

    fn initial(
        &mut self,
        _exchange: &mut package::Exchange<'_>,
    ) -> Result<package::ProviderStep, Failure> {
        if let Some(handle) = &self.handle {
            handle.0.steps.fetch_add(1, Ordering::AcqRel);
            if let Some(cancel) = &handle.0.cancel_in_step {
                cancel.store(true, Ordering::Release);
                return Err(Failure::Provider);
            }
        }
        let request = TsRequest {
            version: 6,
            nego_tokens: Some(std::mem::take(&mut self.offer)),
            ..Default::default()
        };
        Ok(package::ProviderStep::Message {
            request,
            final_message: false,
        })
    }

    fn server(
        &mut self,
        _request: TsRequest,
        exchange: &mut package::Exchange<'_>,
    ) -> Result<package::ProviderStep, Failure> {
        self.server_calls += 1;
        if self.server_calls == 1 {
            if self.script.kdc {
                let request = NetworkRequest {
                    protocol: NetworkProtocol::Tcp,
                    url: "tcp://127.0.0.1:1088".parse().unwrap(),
                    data: vec![0, 0, 0, 2, 0x6a, 0],
                };
                let _ = exchange(request)?;
            }
            let request = TsRequest {
                version: 6,
                pub_key_auth: Some(vec![1]),
                client_nonce: Some([0; 32]),
                ..Default::default()
            };
            Ok(package::ProviderStep::Message {
                request,
                final_message: false,
            })
        } else {
            let request = TsRequest {
                version: 6,
                auth_info: Some(vec![1]),
                ..Default::default()
            };
            Ok(package::ProviderStep::Message {
                request,
                final_message: true,
            })
        }
    }

    fn confirm(self: Box<Self>) -> Result<Reply, Failure> {
        let reply = self.attempt.completed(self.script.confirmed);
        match self.on_confirm {
            Some(callback) => callback(reply),
            None => Ok(reply),
        }
    }
}

struct FakeIo {
    server: VecDeque<Result<TsRequest, Failure>>,
    exchange: VecDeque<Result<Vec<u8>, Failure>>,
    sent: Vec<TsRequest>,
    kdc: Vec<(SocketAddr, Vec<u8>)>,
    activated: usize,
    mechanisms: Vec<crate::Protocol>,
    cancel_on_read: Option<Arc<AtomicBool>>,
}

impl FakeIo {
    fn success() -> Self {
        let selection = TsRequest {
            version: 6,
            nego_tokens: Some(SELECTION.to_vec()),
            ..Default::default()
        };
        let mut binding = TsRequest {
            version: 6,
            ..Default::default()
        };
        binding.pub_key_auth = Some(vec![1]);
        Self {
            server: [Ok(selection), Ok(binding)].into(),
            exchange: VecDeque::new(),
            sent: Vec::new(),
            kdc: Vec::new(),
            activated: 0,
            mechanisms: Vec::new(),
            cancel_on_read: None,
        }
    }
}

impl SessionIo for FakeIo {
    type Activated = ();

    fn read_request(
        &mut self,
        _deadline: Instant,
        _cancelled: &AtomicBool,
    ) -> Result<TsRequest, Failure> {
        if let Some(flag) = &self.cancel_on_read {
            flag.store(true, Ordering::Release);
        }
        self.server.pop_front().unwrap_or(Err(Failure::Timeout))
    }

    fn send_request(
        &mut self,
        request: &TsRequest,
        _deadline: Instant,
        _cancelled: &AtomicBool,
    ) -> Result<(), Failure> {
        self.sent.push(request.clone());
        Ok(())
    }

    fn exchange_kdc(
        &mut self,
        target: SocketAddr,
        request: &[u8],
        _deadline: Instant,
        _cancelled: &AtomicBool,
    ) -> Result<Vec<u8>, Failure> {
        self.kdc.push((target, request.to_vec()));
        self.exchange.pop_front().unwrap_or(Ok(vec![0, 0, 0, 1, 0]))
    }

    fn activate(&mut self, mechanism: crate::Protocol, _deadline: Instant) -> Result<(), Failure> {
        self.activated += 1;
        self.mechanisms.push(mechanism);
        Ok(())
    }
}

fn auth_request<'a>(mode: Nla, deadline: Instant, cancelled: &'a AtomicBool) -> AuthRequest<'a> {
    AuthRequest {
        mode,
        host: "desk.lab.invalid",
        username: "qa@LAB.INVALID",
        secret: SecretText::new("synthetic".into()),
        key: vec![1; 32],
        deadline,
        cancelled,
    }
}

#[test]
fn d7_credentialless_encoder_produces_only_empty_fields() {
    use ironrdp_connector::sspi::{
        AuthIdentityBuffers, CredentialsBuffers,
        credssp::{CredSspMode, write_ts_credentials},
    };
    // Synthetic identity marker, no password or key material. The positive
    // control must carry the marker; the one-shot encoding must not.
    let source = CredentialsBuffers::AuthIdentity(AuthIdentityBuffers {
        user: "AB".into(),
        ..Default::default()
    });
    let plain = write_ts_credentials(&source, CredSspMode::WithCredentials).unwrap();
    assert!(plain.windows(4).any(|p| p == [65, 0, 66, 0]));
    let card = write_ts_credentials(&source, CredSspMode::CredentialLess).unwrap();
    // Independent MS-CSSP TSPasswordCreds: zero-length domain, user and password.
    assert_eq!(
        card.as_slice(),
        &[
            0x30, 0x17, 0xa0, 3, 2, 1, 1, 0xa1, 0x10, 4, 0x0e, 0x30, 0x0c, 0xa0, 2, 4, 0, 0xa1, 2,
            4, 0, 0xa2, 2, 4, 0
        ]
    );
}

#[test]
fn d7_card_path_only_after_restricted_mode_and_strict_kerberos() {
    let deadline = Instant::now() + AUTH_TIMEOUT;
    for (flag, mode) in [
        (false, Nla::SystemKerberosOnly),
        (true, Nla::Ntlm),
        (true, Nla::ConfirmNtlm),
        (true, Nla::KerberosOnly { kdc_port: 1088 }),
    ] {
        let mut io = FakeIo::success();
        let result = authenticate_card(
            &mut io,
            flag,
            mode,
            deadline,
            &AtomicBool::new(false),
            |_| panic!("credential prompt before policy"),
        );
        assert_eq!(result, Err(Failure::Unconfirmed));
        assert!(io.sent.is_empty() && io.activated == 0);
    }
    let mut io = FakeIo::success();
    let cancelled = AtomicBool::new(true);
    let result = authenticate_card(
        &mut io,
        true,
        Nla::SystemKerberosOnly,
        deadline,
        &cancelled,
        |_| panic!("late prompt"),
    );
    assert_eq!(result, Err(Failure::Cancelled));
    assert!(io.sent.is_empty());
}
#[test]
fn d7_card_activation_needs_completed_matching_attempt_no_password_retry() {
    let mode = Nla::SystemKerberosOnly;
    for confirmed in [
        package::Confirmed::Kerberos,
        package::Confirmed::Ntlm,
        package::Confirmed::Unknown,
    ] {
        let mut io = FakeIo::success();
        let factory = ScriptFactory::new(vec![Ok(Script {
            confirmed,
            kdc: false,
        })]);
        let result = authenticate_card(
            &mut io,
            true,
            mode,
            Instant::now() + AUTH_TIMEOUT,
            &AtomicBool::new(false),
            |id| {
                factory.open(
                    id,
                    mode,
                    "desk.lab.invalid",
                    "test@lab.invalid",
                    SecretText::new(String::new()),
                    vec![1; 32],
                )
            },
        );
        assert_eq!(factory.opened.load(Ordering::Acquire), 1);
        assert!(io.kdc.is_empty());
        if confirmed == package::Confirmed::Kerberos {
            assert_eq!(result, Ok((crate::Protocol::Kerberos, ())));
            assert_eq!(io.activated, 1);
        } else {
            assert_eq!(result, Err(Failure::Unconfirmed));
            assert_eq!(io.activated, 0);
            assert!(io.sent.iter().all(|m| m.auth_info.is_none()));
        }
    }
}

#[test]
fn d7_restricted_card_refusal_and_stale_confirmation_never_send_auth_info() {
    let opens = std::cell::Cell::new(0);
    let run = |io: &mut FakeIo, stop: &AtomicBool, hook: Option<ConfirmHook>| {
        authenticate_card(
            io,
            true,
            Nla::SystemKerberosOnly,
            Instant::now() + AUTH_TIMEOUT,
            stop,
            |attempt| {
                opens.set(opens.get() + 1);
                Ok(Box::new(FakeProvider {
                    offer: offer_token(),
                    attempt,
                    on_prepare: None,
                    handle: None,
                    on_confirm: hook,
                    script: Script {
                        confirmed: package::Confirmed::Kerberos,
                        kdc: false,
                    },
                    server_calls: 0,
                }))
            },
        )
    };
    let mut refused = FakeIo::success();
    refused.server = [Ok(TsRequest {
        version: 6,
        error_code: Some(NStatusCode::LOGON_FAILURE),
        ..Default::default()
    })]
    .into();
    assert_eq!(
        run(&mut refused, &AtomicBool::default(), None),
        Err(Failure::ServerRefused)
    );

    let mut closed = FakeIo::success();
    let stop = Arc::new(AtomicBool::default());
    let cancel = stop.clone();
    let (tx, rx) = std::sync::mpsc::channel();
    let late: ConfirmHook = Box::new(move |reply| {
        cancel.store(true, Ordering::Release);
        tx.send(reply).unwrap();
        Err(Failure::Cancelled)
    });
    assert_eq!(run(&mut closed, &stop, Some(late)), Err(Failure::Cancelled));

    let mut retry = FakeIo::success();
    let stale: ConfirmHook = Box::new(move |_| Ok(rx.try_recv().unwrap()));
    assert_eq!(
        run(&mut retry, &AtomicBool::default(), Some(stale)),
        Err(Failure::Unconfirmed)
    );
    for io in [refused, closed, retry] {
        assert!(io.sent.iter().all(|message| message.auth_info.is_none()));
        assert!(io.kdc.is_empty() && io.activated == 0);
    }
    assert_eq!(opens.get(), 3);

    let mut fresh = FakeIo::success();
    assert_eq!(
        run(&mut fresh, &AtomicBool::default(), None),
        Ok((crate::Protocol::Kerberos, ()))
    );
    assert_eq!(opens.get(), 4);
    assert_eq!(fresh.activated, 1);
}

#[test]
fn d9_late_confirmation_must_not_send_final() {
    let factory = ScriptFactory::new(vec![Ok(Script {
        confirmed: package::Confirmed::Kerberos,
        kdc: true,
    })]);
    let cancel = Arc::new(AtomicBool::default());
    let flag = cancel.clone();
    factory.on_confirm.replace(Some(Box::new(move |reply| {
        flag.store(true, Ordering::Release);
        Ok(reply)
    })));
    let mut io = FakeIo::success();
    let mode = Nla::KerberosOnly { kdc_port: 1088 };
    let result = authenticate(
        &mut io,
        &factory,
        auth_request(mode, Instant::now() + AUTH_TIMEOUT, &cancel),
    );
    assert_eq!(
        *factory.targets.borrow(),
        [(mode, "desk.lab.invalid".into())]
    );
    assert_eq!(result, Err(Failure::Cancelled));
    assert_eq!(io.activated, 0);
    assert_eq!(io.sent.len(), 2);
}

#[test]
fn d9_reconnect_rejects_previous_provider_reply_for_same_target() {
    reconnect_with(Nla::KerberosOnly { kdc_port: 1088 });
}

#[test]
fn d9_strict_reconnect_rejects_stale_confirmation() {
    reconnect_with(Nla::SystemKerberosOnly);
}

fn reconnect_with(mode: Nla) {
    let script = |confirmed| {
        Ok(Script {
            confirmed,
            kdc: false,
        })
    };
    let factory = ScriptFactory::new(vec![
        script(package::Confirmed::Kerberos),
        script(package::Confirmed::Unknown),
        script(package::Confirmed::Kerberos),
    ]);
    let cancelled = Arc::new(AtomicBool::default());
    let flag = cancelled.clone();
    let (tx, rx) = std::sync::mpsc::channel();
    factory.on_confirm.replace(Some(Box::new(move |reply| {
        flag.store(true, Ordering::Release);
        tx.send(reply).unwrap();
        Err(Failure::Cancelled)
    })));
    let run = |io: &mut FakeIo, stop: &AtomicBool| {
        authenticate(
            io,
            &factory,
            auth_request(mode, Instant::now() + AUTH_TIMEOUT, stop),
        )
    };
    let mut first = FakeIo::success();
    assert_eq!(run(&mut first, &cancelled), Err(Failure::Cancelled));
    assert_eq!(first.sent.len(), 2);
    assert_eq!(first.activated, 0);

    factory
        .on_confirm
        .replace(Some(Box::new(move |_| Ok(rx.try_recv().unwrap()))));
    let mut stale = FakeIo::success();
    assert_eq!(
        run(&mut stale, &AtomicBool::default()),
        Err(Failure::Unconfirmed)
    );
    assert_eq!(stale.sent.len(), 2);
    assert!(stale.sent.iter().all(|m| m.auth_info.is_none()));
    assert_eq!(stale.activated, 0);
    assert_eq!(factory.opened.load(Ordering::Acquire), 2);

    let mut fresh = FakeIo::success();
    assert_eq!(
        run(&mut fresh, &AtomicBool::default()),
        Ok((crate::Protocol::Kerberos, ()))
    );
    assert_eq!(fresh.mechanisms, [crate::Protocol::Kerberos]);
    assert_eq!(
        *factory.targets.borrow(),
        vec![(mode, "desk.lab.invalid".into()); 3]
    );
}

#[test]
fn d9_confirmation_error_stops_before_final_without_retry() {
    let mode = Nla::KerberosOnly { kdc_port: 1088 };
    for failure in [
        Failure::Provider,
        Failure::ProviderUnavailable,
        Failure::Unconfirmed,
        Failure::Timeout,
        Failure::Cancelled,
    ] {
        let factory = ScriptFactory::new(vec![Ok(Script {
            confirmed: package::Confirmed::Kerberos,
            kdc: false,
        })]);
        factory
            .on_confirm
            .replace(Some(Box::new(move |_| Err(failure))));
        let mut io = FakeIo::success();
        let stop = AtomicBool::default();
        let result = authenticate(
            &mut io,
            &factory,
            auth_request(mode, Instant::now() + AUTH_TIMEOUT, &stop),
        );
        assert_eq!(result, Err(failure));
        assert_eq!(
            *factory.targets.borrow(),
            [(mode, "desk.lab.invalid".into())]
        );
        assert_eq!(io.sent.len(), 2);
        assert!(io.sent.iter().all(|m| m.auth_info.is_none()));
        assert!(io.kdc.is_empty());
        assert_eq!(io.activated, 0);
    }
}

#[test]
fn d9_strict_first_offer_checks_mech_token_before_send() {
    for (token, allowed) in [(b"neutral!", true), (b"NTLMSSP\0", false)] {
        let mut factory = ScriptFactory::new(vec![Ok(Script {
            confirmed: package::Confirmed::Kerberos,
            kdc: false,
        })]);
        let mut fields = vec![0xa2, 10, 4, 8];
        fields.extend_from_slice(token);
        factory.offer = offer_with_fields(&fields);
        let mut io = FakeIo::success();
        let stop = AtomicBool::default();
        let request = auth_request(
            Nla::SystemKerberosOnly,
            Instant::now() + AUTH_TIMEOUT,
            &stop,
        );
        let result = authenticate(&mut io, &factory, request);
        assert_eq!(factory.opened.load(Ordering::Acquire), 1);
        assert!(io.kdc.is_empty());
        if allowed {
            assert_eq!(result, Ok((crate::Protocol::Kerberos, ())));
            assert_eq!(io.sent.len(), 3);
            assert_eq!(io.sent[0].nego_tokens.as_ref(), Some(&factory.offer));
            assert_eq!(io.mechanisms, [crate::Protocol::Kerberos]);
        } else {
            assert_eq!((io.sent.len(), io.activated), (0, 0));
            assert_eq!(result, Err(Failure::Unconfirmed));
            assert_eq!(io.server.len(), 2);
        }
    }
}

#[test]
fn d9_strict_rejects_unknown_or_ntlm_without_retry() {
    use package::Confirmed::{Ntlm, Unknown};
    for confirmed in [Unknown, Ntlm] {
        let factory = ScriptFactory::new(vec![Ok(Script {
            confirmed,
            kdc: false,
        })]);
        let stop = AtomicBool::default();
        let mode = Nla::SystemKerberosOnly;
        let mut io = FakeIo::success();
        let request = auth_request(mode, Instant::now() + AUTH_TIMEOUT, &stop);
        assert_eq!(
            authenticate(&mut io, &factory, request),
            Err(Failure::Unconfirmed)
        );
        assert_eq!(
            *factory.targets.borrow(),
            [(mode, "desk.lab.invalid".into())]
        );
        assert_eq!(factory.opened.load(Ordering::Acquire), 1);
        assert!(io.kdc.is_empty());
        assert_eq!(io.sent.len(), 2);
        assert!(io.sent.iter().all(|m| m.auth_info.is_none()));
        assert_eq!(io.activated, 0);
    }
}

#[test]
fn d9_strict_accepts_only_completed_kerberos() {
    let mode = Nla::SystemKerberosOnly;
    let stop = AtomicBool::default();
    for complete in [false, true] {
        let factory = ScriptFactory::new(vec![Ok(Script {
            confirmed: package::Confirmed::Kerberos,
            kdc: false,
        })]);
        let mut io = FakeIo::success();
        if !complete {
            io.server.pop_back();
        }
        let request = auth_request(mode, Instant::now() + AUTH_TIMEOUT, &stop);
        let result = authenticate(&mut io, &factory, request);
        assert_eq!(factory.opened.load(Ordering::Acquire), 1);
        assert!(io.kdc.is_empty());
        if complete {
            assert_eq!(result, Ok((crate::Protocol::Kerberos, ())));
            assert_eq!(io.sent.len(), 3);
            assert_eq!(io.mechanisms, [crate::Protocol::Kerberos]);
        } else {
            assert_eq!(result, Err(Failure::Timeout));
            assert_eq!(io.sent.len(), 2);
            assert_eq!(io.activated, 0);
        }
    }
}

#[test]
fn d9_strict_prepare_cancel_releases_before_first_step() {
    prepared_attempt(Some(Failure::Cancelled));
}

#[test]
fn d9_strict_prepare_timeout_releases_before_first_step() {
    prepared_attempt(Some(Failure::Timeout));
}

#[test]
fn d9_strict_prepare_live_handle_reaches_activation_once() {
    prepared_attempt(None);
}

fn prepared_attempt(stop: Option<Failure>) {
    let factory = ScriptFactory::new(vec![Ok(Script {
        confirmed: package::Confirmed::Kerberos,
        kdc: false,
    })]);
    let mut io = FakeIo::success();
    let counts = Arc::new(PreparationCounts::default());
    let acquired = counts.clone();
    let cancel = Arc::new(AtomicBool::default());
    let flag = cancel.clone();
    let deadline = Instant::now()
        + if stop == Some(Failure::Timeout) {
            std::time::Duration::from_millis(150)
        } else {
            AUTH_TIMEOUT
        };
    factory.on_prepare.replace(Some(Box::new(move || {
        acquired.acquired.fetch_add(1, Ordering::AcqRel);
        let handle = PreparedHandle(acquired);
        match stop {
            Some(Failure::Cancelled) => flag.store(true, Ordering::Release),
            Some(Failure::Timeout) => {
                std::thread::sleep(deadline.saturating_duration_since(Instant::now()))
            }
            None => (),
            _ => panic!("unexpected stop"),
        }
        Ok(handle)
    })));
    let request = auth_request(Nla::SystemKerberosOnly, deadline, &cancel);
    let result = authenticate(&mut io, &factory, request);
    assert_eq!(factory.opened.load(Ordering::Acquire), 1);
    assert_eq!(counts.acquired.load(Ordering::Acquire), 1);
    assert_eq!(counts.released.load(Ordering::Acquire), 1);
    assert!(io.kdc.is_empty());
    if let Some(error) = stop {
        assert_eq!(result, Err(error));
        assert!(io.sent.is_empty());
        assert_eq!(io.activated, 0);
        assert_eq!(counts.steps.load(Ordering::Acquire), 0);
    } else {
        assert_eq!(result, Ok((crate::Protocol::Kerberos, ())));
        assert_eq!(counts.steps.load(Ordering::Acquire), 1);
        assert_eq!(io.sent.len(), 3);
        assert_eq!(io.mechanisms, [crate::Protocol::Kerberos]);
    }
}

#[test]
fn d9_strict_prepare_failure_or_cancelled_initial_never_retries() {
    for (fail_acquire, cancel, expected) in [
        (true, false, Failure::ProviderUnavailable),
        (true, true, Failure::Cancelled),
        (false, true, Failure::Cancelled),
    ] {
        let factory = ScriptFactory::new(vec![Ok(Script {
            confirmed: package::Confirmed::Kerberos,
            kdc: false,
        })]);
        let mut io = FakeIo::success();
        let stop = Arc::new(AtomicBool::default());
        let flag = stop.clone();
        let counts = Arc::new(PreparationCounts {
            cancel_in_step: (!fail_acquire).then(|| stop.clone()),
            ..Default::default()
        });
        let probe = counts.clone();
        factory.on_prepare.replace(Some(Box::new(move || {
            probe.acquired.fetch_add(1, Ordering::AcqRel);
            if fail_acquire {
                flag.store(cancel, Ordering::Release);
                return Err(Failure::ProviderUnavailable);
            }
            Ok(PreparedHandle(probe))
        })));
        let request = auth_request(
            Nla::SystemKerberosOnly,
            Instant::now() + AUTH_TIMEOUT,
            &stop,
        );
        assert_eq!(authenticate(&mut io, &factory, request), Err(expected));
        assert_eq!(factory.opened.load(Ordering::Acquire), 1);
        assert_eq!(counts.acquired.load(Ordering::Acquire), 1);
        assert_eq!(
            counts.steps.load(Ordering::Acquire),
            usize::from(!fail_acquire)
        );
        assert_eq!(
            counts.released.load(Ordering::Acquire),
            usize::from(!fail_acquire)
        );
        assert!(io.sent.is_empty() && io.kdc.is_empty());
        assert_eq!(io.activated, 0);
    }
}

#[test]
fn d9_strict_failed_open_has_no_second_attempt() {
    for error in [
        Failure::ProviderUnavailable,
        Failure::Provider,
        Failure::Cancelled,
    ] {
        let factory = ScriptFactory::new(vec![Err(error)]);
        let mut io = FakeIo::success();
        let stop = AtomicBool::default();
        let request = auth_request(
            Nla::SystemKerberosOnly,
            Instant::now() + AUTH_TIMEOUT,
            &stop,
        );
        assert_eq!(authenticate(&mut io, &factory, request), Err(error));
        assert_eq!(factory.opened.load(Ordering::Acquire), 1);
        assert!(io.sent.is_empty() && io.kdc.is_empty());
        assert_eq!(io.activated, 0);
    }
}

#[test]
fn d9_strict_context_without_local_exchange_checks_target_and_final_result() {
    let strict = Nla::KerberosOnly { kdc_port: 1088 };
    let cancel = AtomicBool::default();
    for confirmed in [
        package::Confirmed::Unknown,
        package::Confirmed::Ntlm,
        package::Confirmed::Kerberos,
    ] {
        let factory = ScriptFactory::new(vec![Ok(Script {
            confirmed,
            kdc: false,
        })]);
        let mut io = FakeIo::success();
        let mut auth = auth_request(strict, Instant::now() + AUTH_TIMEOUT, &cancel);
        auth.host = "second.lab.invalid";
        let result = authenticate(&mut io, &factory, auth);
        assert_eq!(
            *factory.targets.borrow(),
            [(strict, "second.lab.invalid".into())]
        );
        assert!(io.kdc.is_empty());
        if confirmed == package::Confirmed::Kerberos {
            assert_eq!(result, Ok((crate::Protocol::Kerberos, ())));
            assert_eq!(io.mechanisms, [crate::Protocol::Kerberos]);
            assert_eq!(io.sent.len(), 3);
        } else {
            assert_eq!(result, Err(Failure::Unconfirmed));
            assert_eq!(io.activated, 0);
            assert!(io.sent.iter().all(|message| message.auth_info.is_none()));
        }
    }
}

#[test]
fn d9_no_factory_without_explicit_grant_or_valid_target() {
    let factory = ScriptFactory::new(vec![]);
    let cancel = AtomicBool::default();
    for (mode, host) in [
        (Nla::ConfirmNtlm, "desk.lab.invalid"),
        (Nla::KerberosOnly { kdc_port: 1088 }, "not-fqdn"),
    ] {
        let mut io = FakeIo::success();
        let mut auth = auth_request(mode, Instant::now() + AUTH_TIMEOUT, &cancel);
        auth.host = host;
        assert_eq!(
            authenticate(&mut io, &factory, auth),
            Err(Failure::Provider)
        );
        assert!(io.sent.is_empty());
        assert_eq!(io.activated, 0);
    }
    assert_eq!(factory.opened.load(Ordering::Acquire), 0);
}

#[test]
fn same_hybrid_provider_outcomes_activate_only_confirmed_kerberos() {
    for (confirmed, expected, activations) in [
        (package::Confirmed::Unknown, Err(Failure::Unconfirmed), 0),
        (package::Confirmed::Ntlm, Err(Failure::Unconfirmed), 0),
        (
            package::Confirmed::Kerberos,
            Ok(crate::Protocol::Kerberos),
            1,
        ),
    ] {
        let factory = ScriptFactory::new(vec![Ok(Script {
            confirmed,
            kdc: true,
        })]);
        let mut io = FakeIo::success();
        let cancelled = AtomicBool::default();
        let result = authenticate(
            &mut io,
            &factory,
            auth_request(
                Nla::KerberosOnly { kdc_port: 1088 },
                Instant::now() + Duration::from_secs(3),
                &cancelled,
            ),
        );
        assert_eq!(io.activated, activations, "{confirmed:?}");
        assert_eq!(factory.opened.load(Ordering::Acquire), 1);
        assert_eq!(result.map(|(p, ())| p), expected);
        if activations == 1 {
            assert_eq!(io.mechanisms, [crate::Protocol::Kerberos]);
        }
    }
}

#[test]
fn explicit_ntlm_needs_provider_confirmation_and_never_uses_kerberos_label() {
    for (confirmed, expected, activations) in [
        (package::Confirmed::Ntlm, Ok(crate::Protocol::Ntlm), 1),
        (package::Confirmed::Kerberos, Err(Failure::Unconfirmed), 0),
        (package::Confirmed::Unknown, Err(Failure::Unconfirmed), 0),
    ] {
        let factory = ScriptFactory::new(vec![Ok(Script {
            confirmed,
            kdc: false,
        })]);
        let mut io = FakeIo::success();
        let cancelled = AtomicBool::default();
        let result = authenticate(
            &mut io,
            &factory,
            auth_request(
                Nla::Ntlm,
                Instant::now() + Duration::from_secs(3),
                &cancelled,
            ),
        );
        assert_eq!(io.activated, activations);
        assert_eq!(result.map(|(p, ())| p), expected);
    }
}

struct IncompleteProvider {
    attempt: package::Attempt,
    binding: bool,
    auth_info: bool,
    stage: usize,
}

impl package::Provider for IncompleteProvider {
    fn initial(
        &mut self,
        _exchange: &mut package::Exchange<'_>,
    ) -> Result<package::ProviderStep, Failure> {
        let request = TsRequest {
            nego_tokens: Some(offer_token()),
            ..Default::default()
        };
        Ok(package::ProviderStep::Message {
            request,
            final_message: false,
        })
    }

    fn server(
        &mut self,
        _request: TsRequest,
        exchange: &mut package::Exchange<'_>,
    ) -> Result<package::ProviderStep, Failure> {
        self.stage += 1;
        if self.stage == 1 {
            let request = NetworkRequest {
                protocol: NetworkProtocol::Tcp,
                url: "tcp://127.0.0.1:1088".parse().unwrap(),
                data: vec![0, 0, 0, 2, 0x6a, 0],
            };
            let _ = exchange(request)?;
            let mut request = TsRequest::default();
            if self.binding {
                request.pub_key_auth = Some(vec![1]);
            }
            Ok(package::ProviderStep::Message {
                request,
                final_message: false,
            })
        } else {
            let mut request = TsRequest::default();
            if self.auth_info {
                request.auth_info = Some(vec![1]);
            }
            Ok(package::ProviderStep::Message {
                request,
                final_message: true,
            })
        }
    }

    fn confirm(self: Box<Self>) -> Result<Reply, Failure> {
        Ok(self.attempt.completed(package::Confirmed::Kerberos))
    }
}

struct IncompleteFactory {
    binding: bool,
    auth_info: bool,
}

impl package::ProviderFactory for IncompleteFactory {
    fn open(
        &self,
        attempt: package::Attempt,
        _mode: Nla,
        _host: &str,
        _user: &str,
        _secret: SecretText,
        _key: Vec<u8>,
    ) -> Result<Box<dyn package::Provider>, Failure> {
        Ok(Box::new(IncompleteProvider {
            attempt,
            binding: self.binding,
            auth_info: self.auth_info,
            stage: 0,
        }))
    }
}

#[test]
fn no_activation_without_provider_confirmation_or_for_incomplete_final() {
    for (binding, auth_info) in [(false, true), (true, false), (false, false)] {
        let factory = IncompleteFactory { binding, auth_info };
        let mut io = FakeIo::success();
        let cancelled = AtomicBool::default();
        let result = authenticate(
            &mut io,
            &factory,
            auth_request(
                Nla::KerberosOnly { kdc_port: 1088 },
                Instant::now() + Duration::from_secs(3),
                &cancelled,
            ),
        );
        assert_eq!(result.map(|(p, ())| p), Err(Failure::Unconfirmed));
        assert_eq!(io.activated, 0);
    }
}

#[test]
fn server_refusal_timeout_cancel_unavailable_and_provider_errors_are_distinct() {
    // Server explicit error code.
    let factory = ScriptFactory::new(vec![Ok(Script {
        confirmed: package::Confirmed::Kerberos,
        kdc: false,
    })]);
    let mut io = FakeIo::success();
    io.server = [Ok(TsRequest {
        version: 6,
        error_code: Some(NStatusCode::WRONG_PASSWORD),
        ..Default::default()
    })]
    .into();
    let cancelled = AtomicBool::default();
    let result = authenticate(
        &mut io,
        &factory,
        auth_request(
            Nla::KerberosOnly { kdc_port: 1088 },
            Instant::now() + Duration::from_secs(3),
            &cancelled,
        ),
    );
    assert_eq!(result.map(|(p, ())| p), Err(Failure::ServerRefused));
    assert_eq!(io.activated, 0);

    // Transport timeout.
    let factory = ScriptFactory::new(vec![Ok(Script {
        confirmed: package::Confirmed::Kerberos,
        kdc: false,
    })]);
    let mut io = FakeIo::success();
    io.server = [Err(Failure::Timeout)].into();
    let result = authenticate(
        &mut io,
        &factory,
        auth_request(
            Nla::KerberosOnly { kdc_port: 1088 },
            Instant::now() + Duration::from_secs(3),
            &cancelled,
        ),
    );
    assert_eq!(result.map(|(p, ())| p), Err(Failure::Timeout));
    assert_eq!(io.activated, 0);

    // Cancellation while waiting for the server.
    let factory = ScriptFactory::new(vec![Ok(Script {
        confirmed: package::Confirmed::Kerberos,
        kdc: false,
    })]);
    let mut io = FakeIo::success();
    let cancel = Arc::new(AtomicBool::default());
    io.cancel_on_read = Some(cancel.clone());
    let result = authenticate(
        &mut io,
        &factory,
        auth_request(
            Nla::KerberosOnly { kdc_port: 1088 },
            Instant::now() + Duration::from_secs(3),
            &cancel,
        ),
    );
    assert_eq!(result.map(|(p, ())| p), Err(Failure::Cancelled));
    assert_eq!(io.activated, 0);

    // Cancellation before the factory is called.
    let factory = ScriptFactory::new(vec![Ok(Script {
        confirmed: package::Confirmed::Kerberos,
        kdc: true,
    })]);
    let mut io = FakeIo::success();
    let cancel = AtomicBool::new(true);
    let result = authenticate(
        &mut io,
        &factory,
        auth_request(
            Nla::KerberosOnly { kdc_port: 1088 },
            Instant::now() + Duration::from_secs(3),
            &cancel,
        ),
    );
    assert_eq!(result.map(|(p, ())| p), Err(Failure::Cancelled));
    assert_eq!(factory.opened.load(Ordering::Acquire), 0);
    assert!(io.sent.is_empty());
    assert_eq!(io.activated, 0);

    // KDC/provider unavailable through the exchange boundary.
    for failure in [
        Failure::ProviderUnavailable,
        Failure::Timeout,
        Failure::Cancelled,
    ] {
        let factory = ScriptFactory::new(vec![Ok(Script {
            confirmed: package::Confirmed::Kerberos,
            kdc: true,
        })]);
        let mut io = FakeIo::success();
        io.exchange = [Err(failure)].into();
        let cancelled = AtomicBool::default();
        let result = authenticate(
            &mut io,
            &factory,
            auth_request(
                Nla::KerberosOnly { kdc_port: 1088 },
                Instant::now() + Duration::from_secs(3),
                &cancelled,
            ),
        );
        assert_eq!(result.map(|(p, ())| p), Err(failure));
        assert_eq!(io.activated, 0);
        assert_eq!(io.kdc.len(), 1);
        assert_eq!(io.kdc[0].0, SocketAddr::from(([127, 0, 0, 1], 1088)));
    }

    // Provider creation error (separate from SSPI refusal).
    let factory = ScriptFactory::new(vec![Err(Failure::Provider)]);
    let mut io = FakeIo::success();
    let result = authenticate(
        &mut io,
        &factory,
        auth_request(
            Nla::Ntlm,
            Instant::now() + Duration::from_secs(3),
            &cancelled,
        ),
    );
    assert_eq!(result.map(|(p, ())| p), Err(Failure::Provider));
    assert_eq!(io.activated, 0);
    assert!(io.sent.is_empty());
    assert!(io.kdc.is_empty());

    // SSPI refusal.
    let factory = ScriptFactory::new(vec![Ok(Script {
        confirmed: package::Confirmed::Ntlm,
        kdc: false,
    })]);
    let mut io = FakeIo::success();
    io.server = [Err(Failure::Credssp)].into();
    let result = authenticate(
        &mut io,
        &factory,
        auth_request(
            Nla::Ntlm,
            Instant::now() + Duration::from_secs(3),
            &cancelled,
        ),
    );
    assert_eq!(result.map(|(p, ())| p), Err(Failure::Credssp));
    assert_eq!(io.activated, 0);
}

#[test]
fn downgrade_and_missing_selection_stop_before_kdc_or_activation() {
    for selection in [
        b"NTLMSSP\0".to_vec(),
        b"\xa1\x02\x30\0".to_vec(),
        b"\xa1\x15\x30\x13\xa0\x03\x0a\x01\x01\xa1\x0c\x06\x0a\x2b\x06\x01\x04\x01\x82\x37\x02\x02\x0a".to_vec(),
    ] {
        let factory = ScriptFactory::new(vec![Ok(Script {
            confirmed: package::Confirmed::Kerberos,
            kdc: true,
        })]);
        let mut io = FakeIo::success();
        io.server = [Ok(TsRequest {
            version: 6,
            nego_tokens: Some(selection),
            ..Default::default()
        })]
        .into();
        let cancelled = AtomicBool::default();
        let result = authenticate(
            &mut io,
            &factory,
            auth_request(
                Nla::KerberosOnly { kdc_port: 1088 },
                Instant::now() + Duration::from_secs(3),
                &cancelled,
            ),
        );
        assert_eq!(result.map(|(p, ())| p), Err(Failure::Unconfirmed));
        assert!(io.kdc.is_empty());
        assert_eq!(io.activated, 0);
    }
}

#[test]
fn failed_attempt_does_not_cache_outcome_and_new_attempt_can_succeed() {
    let factory = ScriptFactory::new(vec![
        Err(Failure::ProviderUnavailable),
        Ok(Script {
            confirmed: package::Confirmed::Kerberos,
            kdc: true,
        }),
    ]);
    let cancelled = AtomicBool::default();
    let mut first = FakeIo::success();
    let result = authenticate(
        &mut first,
        &factory,
        auth_request(
            Nla::KerberosOnly { kdc_port: 1088 },
            Instant::now() + Duration::from_secs(3),
            &cancelled,
        ),
    );
    assert_eq!(result.map(|(p, ())| p), Err(Failure::ProviderUnavailable));
    assert_eq!(first.activated, 0);

    let mut second = FakeIo::success();
    let result = authenticate(
        &mut second,
        &factory,
        auth_request(
            Nla::KerberosOnly { kdc_port: 1088 },
            Instant::now() + Duration::from_secs(3),
            &cancelled,
        ),
    );
    assert_eq!(result.map(|(p, ())| p), Ok(crate::Protocol::Kerberos));
    assert_eq!(second.activated, 1);
    assert_eq!(factory.opened.load(Ordering::Acquire), 2);
}

#[test]
fn production_provider_refuses_default_and_invalid_targets_before_transport() {
    let factory = package::SspiFactory;
    for (mode, host, user) in [
        (Options::default().nla, "desk.lab.invalid", "qa@LAB.INVALID"),
        (Nla::Ntlm, "", "qa"),
        (Nla::Ntlm, "desk.lab.invalid", ""),
        (
            Nla::KerberosOnly { kdc_port: 1088 },
            "127.0.0.1",
            "qa@LAB.INVALID",
        ),
        (
            Nla::KerberosOnly { kdc_port: 1088 },
            "desk.lab.invalid",
            "qa",
        ),
        (
            Nla::KerberosOnly { kdc_port: 0 },
            "desk.lab.invalid",
            "qa@LAB.INVALID",
        ),
    ] {
        let mut io = FakeIo::success();
        let cancelled = AtomicBool::default();
        let result = authenticate(
            &mut io,
            &factory,
            AuthRequest {
                mode,
                host,
                username: user,
                secret: SecretText::new("synthetic".into()),
                key: vec![1; 32],
                deadline: Instant::now() + Duration::from_secs(3),
                cancelled: &cancelled,
            },
        );
        assert_eq!(result.map(|(p, ())| p), Err(Failure::Provider), "{mode:?}");
        assert!(io.sent.is_empty());
        assert_eq!(io.activated, 0);
    }
}

#[test]
fn d9_production_missing_system_provider_never_uses_local_kdc_or_ntlm() {
    let mut io = FakeIo::success();
    let cancelled = AtomicBool::default();
    let result = authenticate(
        &mut io,
        &package::SspiFactory,
        auth_request(
            Nla::KerberosOnly { kdc_port: 1088 },
            Instant::now() + AUTH_TIMEOUT,
            &cancelled,
        ),
    );
    assert_eq!(result, Err(Failure::ProviderUnavailable));
    assert!(io.sent.is_empty() && io.kdc.is_empty());
    assert_eq!(io.activated, 0);
}

#[test]
fn scripted_kerberos_sends_only_kerberos_offer_and_uses_approved_kdc_port() {
    let factory = ScriptFactory::new(vec![Ok(Script {
        confirmed: package::Confirmed::Kerberos,
        kdc: true,
    })]);
    let mut io = FakeIo::success();
    io.exchange = [Err(Failure::ProviderUnavailable)].into();
    let cancelled = AtomicBool::default();
    let result = authenticate(
        &mut io,
        &factory,
        auth_request(
            Nla::KerberosOnly { kdc_port: 1088 },
            Instant::now() + Duration::from_secs(3),
            &cancelled,
        ),
    );
    assert_eq!(result.map(|(p, ())| p), Err(Failure::ProviderUnavailable));
    assert_eq!(io.activated, 0);
    assert_eq!(io.kdc.len(), 1);
    assert_eq!(io.kdc[0].0, SocketAddr::from(([127, 0, 0, 1], 1088)));
    let first = &io.sent[0];
    let token = first.nego_tokens.as_deref().unwrap();
    assert!(spnego::offer(token));
    assert!(!token.windows(8).any(|w| w == b"NTLMSSP\0"));
    assert_eq!(io.sent.len(), 1, "no NTLM retry after provider failure");
}

#[test]
fn production_ntlm_sends_type_one_and_never_spnego() {
    let factory = package::SspiFactory;
    let mut io = FakeIo::success();
    io.server = [Err(Failure::Timeout)].into();
    let cancelled = AtomicBool::default();
    let result = authenticate(
        &mut io,
        &factory,
        auth_request(
            Nla::Ntlm,
            Instant::now() + Duration::from_secs(3),
            &cancelled,
        ),
    );
    assert_eq!(result.map(|(p, ())| p), Err(Failure::Timeout));
    assert_eq!(io.activated, 0);
    let token = io.sent[0].nego_tokens.as_deref().unwrap();
    assert!(token.starts_with(b"NTLMSSP\0"));
    assert!(!spnego::offer(token));
}

#[test]
fn production_provider_confirm_requires_final_state() {
    let factory = package::SspiFactory;
    for mode in [Nla::Ntlm, Nla::KerberosOnly { kdc_port: 1088 }] {
        let opened = factory.open(
            package::Attempt::default(),
            mode,
            "desk.lab.invalid",
            "qa@LAB.INVALID",
            SecretText::new("synthetic".into()),
            vec![1; 32],
        );
        if matches!(mode, Nla::KerberosOnly { .. }) {
            assert!(matches!(opened, Err(Failure::ProviderUnavailable)));
            continue;
        }
        let provider = opened.unwrap();
        assert!(matches!(provider.confirm(), Err(Failure::Unconfirmed)));
    }
}

#[test]
fn kdc_target_validation_refuses_unselected_or_wrong_endpoint_without_socket() {
    let mut evidence = Evidence::default();
    let request = NetworkRequest {
        protocol: NetworkProtocol::Tcp,
        url: "tcp://127.0.0.1:1088".parse().unwrap(),
        data: vec![0, 0, 0, 2, 0x6a, 0],
    };
    let mode = Nla::KerberosOnly { kdc_port: 1088 };
    assert_eq!(
        evidence.kdc_target(mode, &request),
        Err(Failure::Unconfirmed)
    );
    evidence.peer(mode, Some(SELECTION)).unwrap();
    assert_eq!(
        evidence.kdc_target(mode, &request),
        Ok(SocketAddr::from(([127, 0, 0, 1], 1088)))
    );
    let mut bad_protocol = request.clone();
    bad_protocol.protocol = NetworkProtocol::Udp;
    let mut bad_url = request.clone();
    bad_url.url = "tcp://127.0.0.1:1089".parse().unwrap();
    let mut bad_short = request.clone();
    bad_short.data = vec![0, 0, 0, 0];
    let mut bad_cmd = request.clone();
    bad_cmd.data = vec![0, 0, 0, 2, 0x0a, 0];
    let mut bad_len = request;
    bad_len.data = vec![0, 0, 0, 3, 0x6a, 0];
    for bad in [bad_protocol, bad_url, bad_short, bad_cmd, bad_len] {
        assert_eq!(evidence.kdc_target(mode, &bad), Err(Failure::Unconfirmed));
    }
}

struct MemoryRecord<'a> {
    input: &'a [u8],
    output: Vec<u8>,
    cancel_at_end: Option<&'a AtomicBool>,
}

impl Write for MemoryRecord<'_> {
    fn write(&mut self, data: &[u8]) -> std::io::Result<usize> {
        self.output.write(&data[..data.len().min(2)])
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl Read for MemoryRecord<'_> {
    fn read(&mut self, data: &mut [u8]) -> std::io::Result<usize> {
        if self.input.is_empty()
            && let Some(flag) = self.cancel_at_end
        {
            flag.store(true, Ordering::Release);
            return Err(std::io::ErrorKind::WouldBlock.into());
        }
        let n = data.len().min(1);
        self.input.read(&mut data[..n])
    }
}

fn record(input: &[u8], cancel: bool) -> std::io::Result<Vec<u8>> {
    let cancelled = AtomicBool::default();
    let request = [0, 0, 0, 2, 0x6a, 0];
    let mut stream = MemoryRecord {
        input,
        output: Vec::new(),
        cancel_at_end: cancel.then_some(&cancelled),
    };
    let result = kdc::transfer(
        &mut stream,
        &request,
        Instant::now() + AUTH_TIMEOUT,
        &cancelled,
    );
    assert_eq!(stream.output, request);
    result
}

#[test]
fn kdc_framing_keeps_prefix_and_rejects_bad_lengths_and_eof() {
    let result = record(&[0, 0, 0, 3, 7, 8, 9, 0, 0, 0, 1, 10], false);
    assert_eq!(result.unwrap(), [0, 0, 0, 3, 7, 8, 9]);
    for bytes in [&[][..], &[0, 0, 0], &[0, 0, 0, 2, 1]] {
        let err = record(bytes, false).unwrap_err();
        assert_eq!(err.kind(), std::io::ErrorKind::UnexpectedEof);
    }
    for size in [0_u32, 1_048_577, 0x80000001, u32::MAX] {
        let err = record(&size.to_be_bytes(), false).unwrap_err();
        assert_eq!(err.kind(), std::io::ErrorKind::InvalidData);
    }
}

#[test]
fn kdc_cancellation_closes_stalled_record() {
    for bytes in [&[0][..], &[0, 0, 0, 2, 1]] {
        let err = record(bytes, true).unwrap_err();
        assert_eq!(err.kind(), std::io::ErrorKind::Interrupted);
    }
}
