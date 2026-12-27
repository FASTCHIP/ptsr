//! A direct attempt preflights its adapter before dialing. A gateway attempt
//! owns only the selection until the same channel has passed policy and trust.
use super::*;
use crate::{LoginGrant, PeripheralBackend};
use ptsr_model::rdp::peripheral::{Descriptor, Permit};
use ptsr_rdp::session::peripheral::DesktopBinding;
use std::sync::atomic::Ordering;

pub(super) enum Peripheral {
    Direct(DesktopBinding),
    Pending {
        backend: Arc<dyn PeripheralBackend>,
        descriptor: Descriptor,
        permit: Permit,
    },
}

struct RoutedTarget {
    store: SharedStore,
    profile: ProfileMeta,
    pin: String,
    interrupt: Interrupt,
}

impl Peripheral {
    pub(super) async fn admit(
        lane: &Lane,
        profile: &ProfileMeta,
        grant: &mut Option<LoginGrant>,
    ) -> Result<Option<Self>> {
        let Some(LoginGrant::Peripheral {
            backend,
            descriptor,
            permit,
        }) = grant.take_if(|g| matches!(g, LoginGrant::Peripheral { .. }))
        else {
            return Ok(None);
        };
        if profile.rdp_options.rd_gateway.is_some() {
            DesktopBinding::check(backend.as_ref(), &descriptor, &permit)
                .map_err(|reason| peripheral_error(lane, reason))?;
            return Ok(Some(Self::Pending {
                backend,
                descriptor,
                permit,
            }));
        }
        let binding = open(lane, backend, descriptor, permit, None).await?;
        Ok(Some(Self::Direct(binding)))
    }

    /// Only called after all target prompts and the display-only check. Neither
    /// a failed attempt nor a second attempt can reuse the consumed permit.
    pub(super) async fn activate(
        self,
        attempt: &NlaAttempt<'_>,
        socket: &StopSocket,
        store: &SharedStore,
        login: &mut Login,
        fp: &str,
    ) -> Result<DesktopBinding> {
        let lane = attempt.lane;
        match (self, socket) {
            (Self::Direct(binding), StopSocket::Direct(..)) => Ok(binding),
            (
                Self::Pending {
                    backend,
                    descriptor,
                    permit,
                },
                StopSocket::Gateway(_, interrupt),
            ) => {
                trusted(lane, &*guard(store)?, login, fp)?;
                let target = RoutedTarget {
                    store: store.clone(),
                    profile: login.profile.clone(),
                    pin: fp.to_owned(),
                    interrupt: interrupt.clone(),
                };
                let binding = open(lane, backend, descriptor, permit, Some(target)).await?;
                // A blocking claim may outlive consent. Discard its result on
                // cancellation, profile replacement or changed target trust.
                trusted(lane, &*guard(store)?, login, fp)?;
                if interrupt.load(Ordering::Acquire) || lane.stop.has_changed().is_err() {
                    bail!("Closed");
                }
                alive(lane)?;
                Ok(binding)
            }
            _ => Err(gateway::Fault::RouteChanged.into_error(lane)),
        }
    }
}

async fn open(
    lane: &Lane,
    backend: Arc<dyn PeripheralBackend>,
    descriptor: Descriptor,
    permit: Permit,
    target: Option<RoutedTarget>,
) -> Result<DesktopBinding> {
    alive(lane)?;
    let worker = lane.clone();
    let binding = task::spawn_blocking(move || {
        // The worker may have waited in the pool. Recheck the saved route
        // and pin here, without holding the store lock across an adapter call.
        let interrupt = if let Some(t) = target {
            drop(prompt_guard(&worker, &t.store, &t.profile, Some(&t.pin))?);
            Some(t.interrupt)
        } else {
            None
        };
        prepare_peripheral(&worker, backend, &descriptor, permit, interrupt.as_deref())
    })
    .await??;
    alive(lane)?;
    Ok(binding)
}

pub(super) fn prepare_peripheral(
    lane: &Lane,
    backend: Arc<dyn PeripheralBackend>,
    descriptor: &Descriptor,
    permit: Permit,
    interrupt: Option<&std::sync::atomic::AtomicBool>,
) -> Result<DesktopBinding> {
    DesktopBinding::prepare_unless(backend, descriptor, permit, || {
        lane.stop.has_changed().is_err()
            || *lane.stop.borrow()
            || interrupt.is_some_and(|flag| flag.load(Ordering::Acquire))
    })
    .map_err(|reason| peripheral_error(lane, reason))
}
