//! One-shot native Windows login and independent per-session reader grants.
use super::*;
use ptsr_model::rdp::card::{Grant, State};

pub(super) fn requested(g: Option<&crate::LoginGrant>) -> Option<&Grant> {
    if let Some(crate::LoginGrant::Resources(plan)) = g {
        plan.card.as_ref()
    } else if let Some(crate::LoginGrant::WindowsCard(card)) = g {
        Some(card)
    } else {
        None
    }
}

/// Determine policy without reading a secret or touching the network.
pub(super) fn plan(g: Option<&Grant>, p: &ProfileMeta) -> Result<bool> {
    let Some(g) = g else {
        return Ok(false);
    };
    if !cfg!(windows)
        || g.state() != State::Requested
        || p.protocol != Protocol::Rdp
        || p.gateway.is_some()
    {
        bail!("Нет разрешения смарт-карты / Smart-card grant unavailable");
    }
    if g.card_login()
        && (matches!(p.rdp_options.nla, Nla::KerberosOnly { .. })
            || !Nla::SystemKerberosOnly.valid_for(&p.host, &p.username))
    {
        bail!(
            "Для входа по карте нужны системный Kerberos, полное DNS-имя и пользователь@ДОМЕН / Smart card requires system Kerberos, FQDN and UPN"
        );
    }
    Ok(g.card_login())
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
    let mut stop = lane.stop.clone();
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
    tokio::select! {biased;
        _=cancelled(&mut stop)=>{socket.interrupt();bail!("Closed")},
        result=timeout(Duration::from_secs(90),rx)=>match result {
            Ok(Ok(Some(card)))=>{alive(lane)?;Ok(Identity::Windows(card))},
            Err(_)=>{socket.interrupt();Err(failure(lane,Failure::Timeout))},
            _=>{socket.interrupt();bail!(lane.text("Вход отменён или Windows не подтвердила сертификат. Повтора с паролем нет.","Cancelled or Windows did not confirm a certificate. No password retry."))}
        }
    }
}

pub(super) fn bind(grant: Grant, _socket: &StopSocket) -> Result<Option<ptsr_rdp::session::Rdpdr>> {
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
