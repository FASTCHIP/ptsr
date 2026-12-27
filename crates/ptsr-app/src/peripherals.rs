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

/// Only an explicit user command may start the host watcher. Ordinary queries
/// never enumerate USB; repeated starts keep the same device generations.
pub(super) fn set_usb_discovery(
    bus: &Bus,
    base: &PeripheralSetup,
    active: &mut Option<PeripheralSetup>,
    enabled: bool,
) -> Result<()> {
    #[cfg(any(windows, target_os = "linux"))]
    if enabled && active.is_none() {
        let backend = base
            .peripheral
            .as_ref()
            .filter(|b| {
                b.allows_usb_discovery()
                    && b.usb_catalog().is_none()
                    && !base.policy.blocked(Kind::Usb)
            })
            .ok_or_else(|| anyhow!("Поиск USB недоступен / USB discovery unavailable"))?;
        let usb = ptsr_rdp::session::urbdrc::UsbCatalog::watch(backend.clone(), base.policy)
            .map_err(|_| {
                anyhow!("Не удалось запустить поиск USB / Could not start USB discovery")
            })?;
        *active = Some(PeripheralSetup {
            peripheral: Some(usb),
            policy: base.policy,
        });
    } else if !enabled
        && let Some(watch) = active.take()
        && let Some(usb) = watch.peripheral.as_ref().and_then(|b| b.usb_catalog())
    {
        usb.stop_discovery();
    }
    #[cfg(not(any(windows, target_os = "linux")))]
    if enabled {
        bail!("Поиск USB недоступен / USB discovery unavailable");
    }
    publish_peripheral_offers(bus, active.as_ref().unwrap_or(base), Some(0))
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
    let reply = || {
        bus.send(Event::PeripheralOffers {
            request: request.unwrap_or(0),
            offers: peripheral_offers(setup),
        })
    };
    #[cfg(any(windows, target_os = "linux"))]
    if let Some(backend) = &setup.peripheral
        && let Some(usb) = backend.usb_catalog()
        && !setup.policy.blocked(Kind::Usb)
    {
        let provider = Arc::downgrade(backend);
        let policy = setup.policy;
        let events = bus.0.clone();
        usb.subscribe(move || {
            let Some(provider) = provider.upgrade() else {
                return true;
            };
            let event = Event::PeripheralOffers {
                request: 0,
                offers: negotiate(Some(provider.as_ref()), &policy),
            };
            !matches!(
                events.try_send(event),
                Err(std::sync::mpsc::TrySendError::Full(_))
            )
        });
        return usb.publish(reply);
    }
    reply()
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

/// Explicit lab entry point only; never called by the normal desktop launch.
#[cfg(any(windows, target_os = "linux"))]
pub fn start_with_lab_usb(
    profile_dir: &Path,
    backend: Arc<dyn PeripheralBackend>,
    policy: PeripheralPolicy,
) -> Result<(CommandSender, Receiver<Event>, Backend)> {
    let usb = ptsr_rdp::session::urbdrc::UsbCatalog::watch(backend, policy)
        .map_err(|reason| anyhow!(reason))?;
    start_with_peripheral_backend_policy(profile_dir, usb, policy)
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
    fn allows_usb_discovery(&self) -> bool {
        cfg!(any(windows, target_os = "linux"))
    }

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
