//! Peripheral negotiation is independent of the host's audio adapter.
use super::*;
use ptsr_model::rdp::peripheral::{
    Catalog, Descriptor, Kind, KindSet, Offers, PeripheralPolicy, Permit, Refusal, Support,
};
use ptsr_rdp::session::peripheral::{Link, negotiate};

#[derive(Default)]
pub(super) struct PeripheralSetup {
    pub(super) peripheral: Option<Arc<dyn PeripheralBackend>>,
    pub(super) policy: PeripheralPolicy,
}

pub(super) fn peripheral_offers(setup: &PeripheralSetup) -> Offers {
    negotiate(setup.peripheral.as_deref(), &setup.policy)
}

pub(super) fn publish_peripheral_offers(
    bus: &Bus,
    setup: &PeripheralSetup,
    request: Option<u64>,
) -> Result<()> {
    // Keys remains the last startup event without a provider. Explicit queries
    // always get a correlated reply, even for request zero.
    if request.is_none() && setup.peripheral.is_none() {
        return Ok(());
    }
    bus.send(Event::PeripheralOffers {
        request: request.unwrap_or(0),
        offers: peripheral_offers(setup),
    })
}

pub(super) fn denies_extras(restricted: bool, grant: Option<&LoginGrant>) -> bool {
    restricted
        || matches!(
            grant,
            Some(LoginGrant::Peripheral { .. } | LoginGrant::WindowsCard(_))
        )
}

impl OpeningIds {
    pub(super) fn claim_once(&mut self, pane: PaneId) -> Result<()> {
        if !self.claim(pane) {
            bail!("Повторный идентификатор вкладки / Duplicate tab ID");
        }
        Ok(())
    }

    pub(super) fn admit_peripheral(
        &mut self,
        pane: PaneId,
        setup: &PeripheralSetup,
        descriptor: Descriptor,
        permit: Permit,
        bus: &Bus,
        language: impl FnOnce() -> Result<ptsr_model::Language>,
    ) -> Result<Option<LoginGrant>> {
        // A Failed event ends the addressed pane. Claim before checking the
        // catalog so a stale duplicate cannot terminate another attempt.
        self.claim_once(pane)?;
        let offers = peripheral_offers(setup);
        if let Some(backend) = &setup.peripheral
            && offers.offers(&descriptor)
        {
            return Ok(Some(LoginGrant::Peripheral {
                backend: backend.clone(),
                descriptor,
                permit,
            }));
        }
        let refusal = offers.support(descriptor.kind()).missing_refusal();
        permit.deny_with(refusal);
        let lang = language()?;
        let message = match refusal {
            Refusal::Policy => lang.text(
                "Политика запрещает этот тип периферии.",
                "Policy forbids this peripheral kind.",
            ),
            Refusal::Unsupported => lang.text(
                "Для этого типа нет штатного адаптера или RDP-транспорта.",
                "No standard adapter or RDP transport exists for this kind.",
            ),
            _ => lang.text(
                "Устройство больше не предлагается адаптером.",
                "The device is no longer offered by the adapter.",
            ),
        };
        bus.send(Event::State {
            pane,
            stage: Stage::Failed,
            message: message.into(),
        })?;
        Ok(None)
    }
}

pub fn start_with_peripheral_backend(
    profile_dir: &Path,
    backend: Arc<dyn PeripheralBackend>,
) -> Result<(CommandSender, Receiver<Event>, Backend)> {
    start_with_peripheral_backend_policy(profile_dir, backend, PeripheralPolicy::allow_all())
}

pub fn start_with_peripheral_backend_policy(
    profile_dir: &Path,
    backend: Arc<dyn PeripheralBackend>,
    policy: PeripheralPolicy,
) -> Result<(CommandSender, Receiver<Event>, Backend)> {
    start_with_adapters(
        profile_dir,
        RdpSetup {
            playback: Arc::new(|_, _| None),
            grant: None,
            audio: None,
        },
        PeripheralSetup {
            peripheral: Some(backend),
            policy,
        },
    )
}

/// The preview has no card or card operations. Only the name is exposed.
struct LocalPreviewPeripheral;
struct LocalPreviewReader;

impl ReaderSource for LocalPreviewReader {
    fn name(&mut self) -> &str {
        "PTSR Reader"
    }
}

impl PeripheralBackend for LocalPreviewPeripheral {
    fn supports_scard(&self) -> bool {
        true
    }

    fn support(&self, kind: Kind) -> Support {
        match kind {
            Kind::SmartCard => Support::Available,
            Kind::Usb | Kind::Token => Support::NoTransport,
        }
    }

    fn catalog(&self) -> Catalog {
        Catalog::new(
            KindSet::from_kinds([Kind::SmartCard]),
            vec![
                Descriptor::smart_card(
                    1,
                    "PTSR virtual reader (synthetic, no card)",
                    "PTSR Reader",
                )
                .expect("fixed synthetic descriptor"),
            ],
        )
    }

    fn open(&self, descriptor: &Descriptor, permit: &Permit) -> Result<Link, Refusal> {
        if !self.catalog().contains(descriptor) {
            return Err(Refusal::Unavailable);
        }
        if permit.descriptor() != descriptor {
            return Err(Refusal::Mismatch);
        }
        Ok(Link::SmartCard(Box::new(LocalPreviewReader)))
    }
}

pub fn start_desktop_local(
    profile_dir: &Path,
) -> Result<(CommandSender, Receiver<Event>, Backend)> {
    start_desktop_with_peripherals(profile_dir, None)
}

pub(super) fn start_desktop_with_peripherals(
    profile_dir: &Path,
    adapter: Option<AudioStart>,
) -> Result<(CommandSender, Receiver<Event>, Backend)> {
    let (rdp, peripherals) = desktop_adapters(adapter);
    start_with_adapters(profile_dir, rdp, peripherals)
}

pub(super) fn desktop_adapters(adapter: Option<AudioStart>) -> (RdpSetup, PeripheralSetup) {
    (
        RdpSetup {
            playback: Arc::new(|_, _| None),
            grant: None,
            audio: adapter,
        },
        PeripheralSetup {
            peripheral: Some(Arc::new(LocalPreviewPeripheral)),
            policy: PeripheralPolicy::allow_all(),
        },
    )
}
