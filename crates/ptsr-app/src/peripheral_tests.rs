use super::*;
use ptsr_model::Language;
use ptsr_model::rdp::peripheral::{
    Availability, Catalog, Descriptor, Kind, KindSet, Offers, PeripheralPolicy, Permit, Refusal,
    State, Support,
};
use ptsr_rdp::session::peripheral::Link;

struct FakeReader;
impl ReaderSource for FakeReader {
    fn name(&mut self) -> &str {
        "PTSR Reader"
    }
}

struct FakeBackend {
    catalog: Mutex<Catalog>,
    availability: Availability,
    calls: Mutex<Vec<u32>>,
    failure: Option<Refusal>,
}

impl FakeBackend {
    fn new(devices: Vec<Descriptor>) -> Self {
        Self {
            catalog: Mutex::new(Catalog::new(KindSet::all(), devices)),
            availability: Availability::new(
                Support::NoTransport,
                Support::Available,
                Support::NoTransport,
            ),
            calls: Mutex::default(),
            failure: None,
        }
    }
}

impl PeripheralBackend for FakeBackend {
    fn supports_scard(&self) -> bool {
        true
    }
    fn support(&self, kind: Kind) -> Support {
        self.availability.support(kind)
    }
    fn catalog(&self) -> Catalog {
        self.catalog.lock().unwrap().clone()
    }
    fn open(&self, descriptor: &Descriptor, permit: &Permit) -> Result<Link, Refusal> {
        self.calls.lock().unwrap().push(descriptor.id());
        if let Some(reason) = self.failure {
            return Err(reason);
        }
        if permit.descriptor() != descriptor || descriptor.kind() != Kind::SmartCard {
            return Err(Refusal::Mismatch);
        }
        Ok(Link::SmartCard(Box::new(FakeReader)))
    }
}

fn card(id: u32) -> Descriptor {
    Descriptor::smart_card(id, "Shared reader", "PTSR Reader").unwrap()
}

fn usb() -> Descriptor {
    Descriptor::usb(1, "USB TEST-01", 0x1d6b, 0x0104, 0x09).unwrap()
}

fn setup(backend: Arc<FakeBackend>) -> PeripheralSetup {
    PeripheralSetup {
        peripheral: Some(backend),
        policy: PeripheralPolicy::allow_all(),
    }
}

#[test]
fn d6_refused_peripheral_consumes_the_pane_once() {
    let backend = Arc::new(FakeBackend::new(vec![card(1)]));
    let setup = setup(backend.clone());
    for restoring in [false, true] {
        let mut ids = OpeningIds::new(restoring);
        let (tx, rx) = mpsc::sync_channel(4);
        let bus = Bus(tx);
        let (control, permit) = card(2).allow_once();
        let result = ids.admit_peripheral(1, &setup, card(2), permit, &bus, || Ok(Language::En));
        assert!(result.unwrap().is_none());
        assert_eq!(
            control.snapshot(),
            (State::Denied, Some(Refusal::Unavailable))
        );
        assert!(matches!(rx.try_recv(), Ok(Event::State {
            pane: 1, stage: Stage::Failed, message,
        }) if message.contains("no longer offered")));
        let (retry, permit) = card(1).allow_once();
        let result = ids.admit_peripheral(1, &setup, card(1), permit, &bus, || Ok(Language::En));
        assert!(
            result
                .err()
                .is_some_and(|e| e.to_string().contains("Duplicate tab ID"))
        );
        assert_eq!(retry.state(), State::Closed);
        assert!(matches!(rx.try_recv(), Err(mpsc::TryRecvError::Empty)));
        assert!(backend.calls.lock().unwrap().is_empty());
    }
}

#[test]
fn peripheral_grants_never_combine_with_drive_or_text() {
    let descriptor = Descriptor::token(1, "Token", "Synthetic").unwrap();
    let (control, permit) = descriptor.allow_once();
    let grant = LoginGrant::Peripheral {
        backend: Arc::new(FakeBackend::new(Vec::new())),
        descriptor,
        permit,
    };
    assert!(denies_extras(false, Some(&grant)));
    assert!(denies_extras(true, None));
    assert!(!denies_extras(false, None));
    drop(grant);
    assert_eq!(control.state(), State::Closed);
    let (job, _jobs) = mpsc::sync_channel(1);
    let (stage, _updates) = ptsr_model::rdp::print_stages();
    let printer = LoginGrant::Printer(Box::new(PrintOnce {
        job,
        attempted: false,
        stage,
    }));
    assert!(!denies_extras(false, Some(&printer)));
}

fn catalog_reply(event: Event, expected: u64) -> Offers {
    let Event::PeripheralOffers { request, offers } = event else {
        panic!("expected a direct catalog response");
    };
    assert_eq!(request, expected);
    offers
}

fn assert_no_backend(offers: Offers) {
    assert!(offers.is_empty());
    for kind in Kind::ALL {
        assert_eq!(offers.support(kind), Support::NoBackend);
    }
}

#[test]
fn d6_startup_without_provider_preserves_next_reply() {
    let setup = PeripheralSetup::default();
    let startup = || {
        let (tx, rx) = mpsc::sync_channel(8);
        let bus = Bus(tx);
        bus.send(Event::Keys(None)).unwrap();
        publish_peripheral_offers(&bus, &setup, None).unwrap();
        assert!(matches!(rx.try_recv(), Ok(Event::Keys(None))));
        (bus, rx)
    };
    let (bus, rx) = startup();
    bus.send(Event::LayoutSaved(true)).unwrap();
    assert!(matches!(rx.try_recv(), Ok(Event::LayoutSaved(true))));
    let (bus, rx) = startup();
    bus.send(Event::Notice("test".into())).unwrap();
    bus.send(Event::LayoutSaved(false)).unwrap();
    assert!(matches!(rx.try_recv(), Ok(Event::Notice(_))));
    assert!(matches!(rx.try_recv(), Ok(Event::LayoutSaved(false))));
    let (bus, rx) = startup();
    for request in [31, 0] {
        publish_peripheral_offers(&bus, &setup, Some(request)).unwrap();
        assert_no_backend(catalog_reply(rx.try_recv().unwrap(), request));
    }
    assert!(matches!(rx.try_recv(), Err(mpsc::TryRecvError::Empty)));
}

#[test]
fn d6_startup_with_provider_publishes_then_refreshes_without_opening() {
    let backend = Arc::new(FakeBackend {
        availability: Availability::all(Support::Available),
        ..FakeBackend::new(vec![usb(), card(2)])
    });
    let setup = setup(backend.clone());
    let (tx, rx) = mpsc::sync_channel(8);
    let bus = Bus(tx);
    bus.send(Event::Keys(None)).unwrap();
    publish_peripheral_offers(&bus, &setup, None).unwrap();
    assert!(matches!(rx.try_recv(), Ok(Event::Keys(None))));
    let offers = catalog_reply(rx.try_recv().unwrap(), 0);
    assert_eq!(offers.catalog().devices(), &[card(2)]);
    assert_eq!(offers.support(Kind::Usb), Support::NoTransport);
    assert_eq!(offers.support(Kind::Token), Support::NoTransport);
    *backend.catalog.lock().unwrap() = Catalog::new(KindSet::all(), vec![card(3)]);
    publish_peripheral_offers(&bus, &setup, Some(32)).unwrap();
    let updated = catalog_reply(rx.try_recv().unwrap(), 32);
    assert_eq!(updated.catalog().devices(), &[card(3)]);
    assert!(backend.calls.lock().unwrap().is_empty());
    assert!(matches!(rx.try_recv(), Err(mpsc::TryRecvError::Empty)));
}

fn next(rx: &Receiver<Event>) -> Event {
    rx.recv_timeout(Duration::from_secs(5)).expect("event")
}

fn startup(rx: &Receiver<Event>) {
    assert!(matches!(next(rx), Event::Snapshot(_)));
    assert!(matches!(next(rx), Event::Layout(_)));
    assert!(matches!(next(rx), Event::Forwards(_)));
    assert!(matches!(next(rx), Event::Keys(_)));
}

#[test]
fn controller_without_backend_explains_no_backend_for_all_kinds() {
    let home = tempfile::tempdir().unwrap();
    let (tx, rx, backend) = start(home.path()).unwrap();
    startup(&rx);
    tx.send(Command::QueryPeripheralOffers { request: 31 })
        .unwrap();
    assert_no_backend(catalog_reply(next(&rx), 31));
    drop(tx);
    backend.join().unwrap();
}

#[test]
fn controller_negotiates_transport_and_policy_per_kind() {
    let backend = Arc::new(FakeBackend {
        availability: Availability::new(
            Support::Available,
            Support::PolicyBlocked,
            Support::NoTransport,
        ),
        ..FakeBackend::new(vec![usb(), card(2)])
    });
    let home = tempfile::tempdir().unwrap();
    let mut policy = PeripheralPolicy::allow_all();
    policy.block(Kind::Usb);
    let (tx, rx, join) =
        start_with_peripheral_backend_policy(home.path(), backend, policy).unwrap();
    startup(&rx);
    let offers = catalog_reply(next(&rx), 0);
    assert_eq!(offers.support(Kind::Usb), Support::PolicyBlocked);
    assert_eq!(offers.support(Kind::SmartCard), Support::PolicyBlocked);
    assert_eq!(offers.support(Kind::Token), Support::NoTransport);
    assert!(offers.catalog().is_empty());
    drop(tx);
    join.join().unwrap();
}

#[test]
fn controller_query_reports_replacement_while_running() {
    let home = tempfile::tempdir().unwrap();
    let old = card(1);
    let new = Descriptor::smart_card(1, "Shared reader", "Other Reader").unwrap();
    let backend = Arc::new(FakeBackend::new(vec![old.clone()]));
    let (tx, rx, join) = start_with_peripheral_backend(home.path(), backend.clone()).unwrap();
    startup(&rx);
    assert!(catalog_reply(next(&rx), 0).offers(&old));
    *backend.catalog.lock().unwrap() = Catalog::new(KindSet::all(), vec![new.clone()]);
    tx.send(Command::QueryPeripheralOffers { request: 7 })
        .unwrap();
    let second = catalog_reply(next(&rx), 7);
    assert!(!second.offers(&old));
    assert!(second.offers(&new));
    assert!(backend.calls.lock().unwrap().is_empty());
    drop(tx);
    join.join().unwrap();
}

// Existing controller fixtures stop at the empty username check, before transport.
fn saved_empty_username_profile(dir: &Path) -> ProfileMeta {
    let mut store = Store::open(dir).unwrap();
    let draft = ptsr_model::ProfileDraft {
        icon: None,
        resolution: Default::default(),
        rdp_options: Default::default(),
        gateway: None,
        tags: Vec::new(),
        id: None,
        name: "Remote".into(),
        folder: "Sessions".into(),
        protocol: Protocol::Rdp,
        host: "127.0.0.1".into(),
        port: 3389,
        username: String::new(),
    };
    store
        .save_profile(draft, ptsr_model::PasswordChange::Clear)
        .unwrap()
}

fn refused(
    tx: &CommandSender,
    rx: &Receiver<Event>,
    pane: PaneId,
    target: &ProfileMeta,
    descriptor: Descriptor,
) -> (ptsr_model::rdp::peripheral::Control, String) {
    let (control, permit) = descriptor.allow_once();
    tx.send(Command::ConnectPeripheralOnce {
        pane,
        target: target.clone(),
        cols: 80,
        rows: 24,
        descriptor,
        permit,
    })
    .unwrap();
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    while std::time::Instant::now() < deadline {
        if let Event::State {
            pane: id,
            stage,
            message,
        } = next(rx)
        {
            assert_eq!(id, pane);
            assert_ne!(stage, Stage::Connected);
            if stage == Stage::Failed {
                return (control, message);
            }
        }
    }
    panic!("missing refusal");
}

fn assert_missing_username(control: ptsr_model::rdp::peripheral::Control, message: String) {
    assert!(message.contains("пользовател") || message.contains("username"));
    assert_eq!(control.state(), State::Closed);
}

#[test]
fn controller_route_calls_adapter_once_before_any_socket_and_publishes_failure() {
    let home = tempfile::tempdir().unwrap();
    let profile = saved_empty_username_profile(home.path());
    let backend = Arc::new(FakeBackend::new(vec![card(2)]));
    let (tx, rx, join) = start_with_peripheral_backend(home.path(), backend.clone()).unwrap();
    startup(&rx);
    assert!(catalog_reply(next(&rx), 0).offers(&card(2)));
    let (control, message) = refused(&tx, &rx, 1, &profile, card(2));
    assert_missing_username(control, message);
    assert_eq!(*backend.calls.lock().unwrap(), [2]);
    drop(tx);
    join.join().unwrap();
}

#[test]
fn controller_rejects_unoffered_kind_and_adapter_refusal_without_socket() {
    let home = tempfile::tempdir().unwrap();
    let profile = saved_empty_username_profile(home.path());
    let backend = Arc::new(FakeBackend {
        failure: Some(Refusal::Denied),
        ..FakeBackend::new(vec![card(2), usb()])
    });
    let (tx, rx, join) = start_with_peripheral_backend(home.path(), backend.clone()).unwrap();
    startup(&rx);
    let offers = catalog_reply(next(&rx), 0);
    assert!(offers.offers(&card(2)));
    assert!(!offers.offers(&usb()));
    let (control, message) = refused(&tx, &rx, 2, &profile, usb());
    assert!(message.contains("транспорт") || message.contains("transport"));
    assert_eq!(
        control.snapshot(),
        (State::Denied, Some(Refusal::Unsupported))
    );
    assert!(backend.calls.lock().unwrap().is_empty());
    let (control, message) = refused(&tx, &rx, 3, &profile, card(2));
    assert!(message.contains("отклонил") || message.contains("denied"));
    assert_eq!(control.snapshot(), (State::Denied, Some(Refusal::Denied)));
    assert_eq!(*backend.calls.lock().unwrap(), [2]);
    drop(tx);
    join.join().unwrap();
}

#[test]
fn controller_policy_block_refuses_before_adapter() {
    let home = tempfile::tempdir().unwrap();
    let profile = saved_empty_username_profile(home.path());
    let backend = Arc::new(FakeBackend::new(vec![card(2)]));
    let mut policy = PeripheralPolicy::allow_all();
    policy.block(Kind::SmartCard);
    let (tx, rx, join) =
        start_with_peripheral_backend_policy(home.path(), backend.clone(), policy).unwrap();
    startup(&rx);
    let offers = catalog_reply(next(&rx), 0);
    assert_eq!(offers.support(Kind::SmartCard), Support::PolicyBlocked);
    assert!(!offers.offers(&card(2)));
    let (control, message) = refused(&tx, &rx, 4, &profile, card(2));
    assert!(message.contains("Политика") || message.contains("Policy"));
    assert_eq!(control.refusal(), Some(Refusal::Policy));
    assert!(backend.calls.lock().unwrap().is_empty());
    drop(tx);
    join.join().unwrap();
}

#[test]
fn controller_same_labels_count_each_adapter_open_and_share_no_state() {
    let home = tempfile::tempdir().unwrap();
    let profile = saved_empty_username_profile(home.path());
    assert_eq!(card(1).name(), card(2).name());
    assert_eq!(card(1).reader_name(), card(2).reader_name());
    let backend = Arc::new(FakeBackend::new(vec![card(1), card(2)]));
    let (tx, rx, join) = start_with_peripheral_backend(home.path(), backend.clone()).unwrap();
    startup(&rx);
    let offers = catalog_reply(next(&rx), 0);
    assert!(offers.offers(&card(1)) && offers.offers(&card(2)));
    let (first, _) = refused(&tx, &rx, 1, &profile, card(1));
    let (second, _) = refused(&tx, &rx, 2, &profile, card(2));
    assert_eq!(*backend.calls.lock().unwrap(), [1, 2]);
    assert_eq!(first.state(), State::Closed);
    assert_eq!(second.state(), State::Closed);
    drop(tx);
    join.join().unwrap();
}

#[test]
#[cfg(any(windows, target_os = "linux"))]
fn d6_usb_opt_in_is_desktop_only_and_respects_policy() {
    let (_, mut setup) = peripherals::desktop_adapters(None);
    let offers = peripherals::peripheral_offers(&setup);
    assert_eq!(offers.usb_discovery(), Some(false));
    assert_eq!(offers.support(Kind::Usb), Support::NoTransport);
    setup.policy.block(Kind::Usb);
    assert_eq!(peripherals::peripheral_offers(&setup).usb_discovery(), None);
    let (tx, _) = std::sync::mpsc::sync_channel(2);
    let mut watch = None;
    assert!(peripherals::set_usb_discovery(&Bus(tx), &setup, &mut watch, true).is_err());
    assert!(watch.is_none());
    let backend = Arc::new(FakeBackend::new(vec![]));
    assert_eq!(
        peripherals::peripheral_offers(&self::setup(backend)).usb_discovery(),
        None
    );
}

#[test]
fn desktop_launch_registers_one_synthetic_reader_and_never_offers_usb_or_token() {
    let home = tempfile::tempdir().unwrap();
    let profile = saved_empty_username_profile(home.path());
    let (tx, rx, join) = start_desktop_local(home.path()).unwrap();
    startup(&rx);
    let offers = catalog_reply(next(&rx), 0);
    assert_eq!(offers.support(Kind::SmartCard), Support::Available);
    assert_eq!(offers.support(Kind::Usb), Support::NoTransport);
    assert_eq!(offers.support(Kind::Token), Support::NoTransport);
    let devices = offers.catalog().devices();
    assert_eq!(devices.len(), 1);
    let reader = devices[0].clone();
    assert_eq!(reader.kind(), Kind::SmartCard);
    assert!(reader.name().contains("synthetic"));
    assert_eq!(reader.reader_name(), Some("PTSR Reader"));
    let (control, message) = refused(&tx, &rx, 1, &profile, reader);
    assert_missing_username(control, message);
    drop(tx);
    join.join().unwrap();
}
