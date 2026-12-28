//! One-shot native Windows login and independent per-session reader grants.
use super::*;
use ptsr_model::rdp::card::{Grant, SignIn, State};

#[cfg(all(windows, target_arch = "x86_64"))]
pub(super) mod ordinary;
#[cfg(all(windows, target_arch = "x86_64"))]
pub(super) mod win_session;

pub(super) fn requested(g: Option<&crate::LoginGrant>) -> Option<&Grant> {
    if let Some(crate::LoginGrant::Resources(plan)) = g {
        plan.card.as_ref()
    } else if let Some(crate::LoginGrant::WindowsCard(card)) = g {
        Some(card)
    } else {
        None
    }
}

/// Only the two supported routes can reach the boolean transport selector.
/// An unsupported intent must not become `None` or `Ok(false)` (profile).
fn restricted_admin(g: &Grant) -> Result<bool> {
    match g.sign_in() {
        SignIn::Profile => Ok(false),
        SignIn::RestrictedAdmin => Ok(true),
        SignIn::OrdinaryCertificate => {
            // The pinned from_windows_card produces CredentialLess only.
            // WithCredentials requires application-visible smart-card data.
            g.denied();
            bail!(
                "Обычный вход по сертификату недоступен в этом клиенте CredSSP. Повтора с паролем нет. / Standard certificate sign-in is unavailable in this CredSSP client. No password retry."
            )
        }
    }
}

/// Determine policy without reading a secret or touching the network.
pub(super) fn plan(g: Option<&Grant>, p: &ProfileMeta) -> Result<bool> {
    let Some(g) = g else {
        return Ok(false);
    };
    let restricted = restricted_admin(g)?;
    if !cfg!(windows)
        || g.state() != State::Requested
        || p.protocol != Protocol::Rdp
        || p.gateway.is_some()
    {
        bail!("Нет разрешения смарт-карты / Smart-card grant unavailable");
    }
    if restricted
        && (matches!(p.rdp_options.nla, Nla::KerberosOnly { .. })
            || !Nla::SystemKerberosOnly.valid_for(&p.host, &p.username))
    {
        bail!(
            "Для входа по карте нужны системный Kerberos, полное DNS-имя и пользователь@ДОМЕН / Smart card requires system Kerberos, FQDN and UPN"
        );
    }
    if restricted && !g.bind_login(p) {
        bail!("Назначение входа по карте изменилось / Card login destination changed");
    }
    Ok(restricted)
}

pub(super) enum Identity {
    Standard(SecretText),
    #[cfg(windows)]
    Windows(ptsr_rdp::session::CardLogin),
}

/// No API for reading a saved password or delegating one to a card attempt.
#[cfg(windows)]
pub(super) async fn select(
    lane: &Lane,
    socket: &StopSocket,
    profile: &ProfileMeta,
) -> Result<Identity> {
    alive(lane)?;
    if profile.rdp_options.nla != Nla::SystemKerberosOnly
        || !Nla::SystemKerberosOnly.valid_for(&profile.host, &profile.username)
    {
        return Err(failure(lane, Failure::Unconfirmed));
    }
    let deadline = tokio::time::Instant::now() + Duration::from_secs(90);
    let token = socket.cancellation().clone();
    let host = profile.host.clone();
    let upn = profile.username.clone();
    let (tx, rx) = tokio::sync::oneshot::channel();
    // The Windows prompt may outlive the tab. It holds no socket, store, UI
    // lock or permission; closing the receiver discards an eventual result.
    std::thread::Builder::new()
        .name("pt-card-ui".into())
        .spawn(move || {
            let result = ptsr_rdp::session::CardLogin::select(&host, &upn, &token);
            let _ = tx.send(result.ok());
        })
        .map_err(|_| failure(lane, Failure::ProviderUnavailable))?;
    receive_selection(lane, socket, deadline, rx)
        .await
        .map(Identity::Windows)
}

#[cfg(any(windows, test))]
async fn receive_selection<T>(
    lane: &Lane,
    socket: &StopSocket,
    deadline: tokio::time::Instant,
    rx: tokio::sync::oneshot::Receiver<Option<T>>,
) -> Result<T> {
    let mut stop = lane.stop.clone();
    let result = tokio::select! {
        biased;
        _ = cancelled(&mut stop) => Err(anyhow!("Closed")),
        reply = tokio::time::timeout_at(deadline, rx) => {
            // timeout_at can yield a queued answer even after the timer has
            // expired. Recheck the attempt before moving the opaque handle.
            if *stop.borrow() || socket.cancellation().load(std::sync::atomic::Ordering::Acquire) {
                Err(anyhow!("Closed"))
            } else if reply.is_err() || tokio::time::Instant::now() >= deadline {
                Err(failure(lane, Failure::Timeout))
            } else if let Ok(Ok(Some(card))) = reply {
                Ok(card)
            } else {
                Err(anyhow!(lane.text(
                    "Вход отменён или Windows не подтвердила сертификат. Повтора с паролем нет.",
                    "Cancelled or Windows did not confirm a certificate. No password retry."
                )))
            }
        }
    };
    if result.is_err() {
        socket.interrupt();
    }
    result
}

pub(super) fn bind(grant: Grant, _socket: &StopSocket) -> Result<Option<ptsr_rdp::session::Rdpdr>> {
    restricted_admin(&grant)?;
    if !grant.live() {
        bail!("Разрешение отозвано / Grant revoked");
    }
    if grant.slot().is_none() {
        return Ok(None);
    }
    #[cfg(windows)]
    {
        ptsr_rdp::session::Rdpdr::windows_card(grant, _socket.cancellation().clone())
            .map(Some)
            .map_err(|_| anyhow!("Выбранная карта больше недоступна / Selected card unavailable"))
    }
    #[cfg(not(windows))]
    {
        bail!("Нужна Windows / Windows required")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    pub(super) fn destination() -> ProfileMeta {
        ProfileMeta {
            id: "d7".into(),
            protocol: Protocol::Rdp,
            name: "Certificate test".into(),
            host: "desk.fixture.invalid".into(),
            port: 3389,
            username: "test@fixture.invalid".into(),
            has_password: true, // Metadata only. The fixture contains no credential.
            rdp_options: ptsr_model::rdp::Options {
                nla: Nla::SystemKerberosOnly,
                ..Default::default()
            },
            folder: String::new(),
            tags: vec![],
            icon: None,
            gateway: None,
            resolution: Default::default(),
        }
    }

    pub(super) fn pane() -> (
        Lane,
        tokio::sync::watch::Sender<bool>,
        std::sync::mpsc::Receiver<Event>,
    ) {
        let (halt, stop) = tokio::sync::watch::channel(false);
        let (tx, events) = std::sync::mpsc::sync_channel(8);
        let lane = Lane {
            id: 1,
            lang: ptsr_model::Language::En,
            bus: crate::routing::Bus(tx),
            stop,
            gate: Default::default(),
            connected_at: Default::default(),
            ready: Default::default(),
        };
        (lane, halt, events)
    }

    #[tokio::test(start_paused = true)]
    async fn d7_ordinary_certificate_never_reaches_transport_password_or_reader() {
        let dir = tempfile::tempdir().unwrap();
        let store = Arc::new(Mutex::new(Store::open(dir.path()).unwrap()));
        let (lane, _halt, events) = pane();
        for mode in [Nla::SystemKerberosOnly, Nla::ConfirmNtlm, Nla::Ntlm] {
            let (control, grant) = Grant::ordinary_certificate();
            assert!(!control.redirect() && grant.slot().is_none() && !grant.announce());
            // This existing probe stops either legacy route before any socket,
            // trust prompt, credential lookup, SSPI call or desktop activation.
            let (probe, mut admissions) = mpsc::unbounded_channel();
            let mut login = Login {
                pin: None,
                profile: destination(),
                disk: None,
                stops: Arc::new(Stops {
                    probe: Some(probe),
                    ..Default::default()
                }),
            };
            login.profile.rdp_options.nla = mode;
            let session = LiveSession {
                store: store.clone(),
                pcm: Arc::new(|_, _| panic!("unexpected resource")),
                grant: Some(crate::LoginGrant::WindowsCard(grant)),
            };
            assert!(!session.retry_allowed());
            let result = timeout(
                Duration::from_secs(1),
                session_loop(&lane, &mut login, mpsc::channel(1).1, session),
            )
            .await;
            assert!(admissions.try_recv().is_err(), "legacy login admitted");
            assert!(result.unwrap().unwrap_err().to_string().contains("CredSSP"));
            assert!(control.state() == State::Denied && !control.exchanged());
            assert!(events.try_recv().is_err());
        }
    }

    #[tokio::test(start_paused = true)]
    async fn d7_cancel_refusal_and_late_selection_cannot_reach_another_attempt() {
        use tokio::{sync::oneshot, time::Instant};

        // Only the completion channel and an in-memory interruption signal.
        // No OS window, card, credential or transport is created here.
        for reason in ["closed", "refused", "timeout", "expired", "interrupted"] {
            let (lane, halt, events) = pane();
            let (signal, interrupted) = tokio::sync::watch::channel(false);
            let socket = StopSocket::Gateway(signal, Arc::default());
            let deadline = Instant::now() + Duration::from_secs(1);
            let (tx, rx) = oneshot::channel();
            let mut late = None;
            match reason {
                "timeout" => late = Some(tx),
                "refused" => tx.send(None).unwrap(),
                _ => {
                    tx.send(Some(1)).unwrap();
                    match reason {
                        "closed" => halt.send(true).unwrap(),
                        "expired" => tokio::time::advance(Duration::from_secs(1)).await,
                        "interrupted" => socket.interrupt(),
                        _ => unreachable!(),
                    }
                }
            }
            let result = receive_selection(&lane, &socket, deadline, rx).await;
            assert!(result.is_err() && *interrupted.borrow(), "{reason}");
            assert!(events.try_recv().is_err());

            let (next, _halt, events) = pane();
            let next_socket =
                StopSocket::Gateway(tokio::sync::watch::channel(false).0, Arc::default());
            let (tx, rx) = oneshot::channel();
            if let Some(old) = late {
                assert!(old.send(Some(1)).is_err());
            }
            tx.send(Some(2)).unwrap();
            let deadline = Instant::now() + Duration::from_secs(1);
            let fresh = receive_selection(&next, &next_socket, deadline, rx).await;
            assert_eq!(fresh.unwrap(), 2);
            assert!(events.try_recv().is_err());
        }
    }

    #[cfg(windows)]
    #[test]
    fn d7_card_admission_cannot_follow_changed_target_after_prompt() {
        let original = destination();
        for change in 0..6 {
            let mut other = original.clone();
            match change {
                0 => other.host = "other.fixture.invalid".into(),
                1 => other.port += 1,
                2 => other.username = "other@fixture.invalid".into(),
                3 => other.id = "other".into(),
                4 => other.rdp_options.strict_name = !original.rdp_options.strict_name,
                _ => other.rdp_options.nla = Nla::ConfirmNtlm,
            }
            let (control, grant) = Grant::once(true, None).unwrap();
            assert!(plan(Some(&grant), &original).unwrap());
            assert!(plan(Some(&grant), &original).unwrap());
            assert!(
                plan(Some(&grant), &other).is_err(),
                "changed field {change}"
            );
            assert!(control.state() == State::Denied);
            assert!(plan(Some(&grant), &original).is_err());
            let (_fresh, next) = Grant::once(true, None).unwrap();
            assert!(plan(Some(&next), &other).unwrap());
        }
    }

    #[test]
    fn d7_one_attempt_is_not_a_saved_credential_or_a_retry() {
        use ptsr_model::rdp::card::Slot;
        assert!(Grant::once(false, None).is_none());
        let (ctl, only) = Grant::once(true, None).unwrap();
        assert!(!ctl.redirect() && only.slot().is_none() && only.card_login());
        assert!(!only.announce());
        drop(ctl);
        assert!(!only.live());
        let (ctl, share) = Grant::once(false, Slot::new("Synthetic A", 3)).unwrap();
        assert!(ctl.redirect() && !share.card_login());
        assert!(share.announce());
        share.confirm(true);
        assert_eq!(ctl.state() as u8, State::Accepted as u8);
        ctl.stop();
        share.confirm(true);
        assert!(!share.live());
    }
}
