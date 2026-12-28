//! Ordinary sign-in must not be encoded by the legacy bool transport selector.
//! No socket, credential source or profile store is passed to the OS thread.
use super::*;
use ptsr_rdp::session::ordinary::{self, Blocker};
use tokio::{sync::oneshot, time::Instant};

#[cfg(test)]
mod tests;

fn refusal(lane: &Lane, reason: Blocker) -> anyhow::Error {
    let (ru, en) = match reason {
        Blocker::PackageUnavailable => (
            "Системный пакет CredSSP (TSSSP) недоступен.",
            "The Windows CredSSP package (TSSSP) is unavailable.",
        ),
        Blocker::CardChanged => (
            "Выбранная карта извлечена, заменена или недоступна.",
            "The selected card was removed, replaced or is unavailable.",
        ),
        Blocker::CertificateUnavailable => (
            "Windows не подтвердила доступность сертификата для этой карты и пользователя.",
            "Windows could not confirm a certificate for this card and user.",
        ),
        Blocker::Cancelled => (
            "Проверка сертификата отменена.",
            "Certificate check cancelled.",
        ),
        Blocker::DelegationUnavailable => (
            "Сертификат выбран локально. Безопасное делегирование через CredSSP недоступно.",
            "Certificate selected locally. Secure delegation via CredSSP is unavailable.",
        ),
    };
    anyhow!(
        "{} {}",
        lane.text(ru, en),
        lane.text(
            "Вход не выполнялся. Повтора с паролем нет.",
            "No sign-in was attempted. No password retry."
        )
    )
}

/// The return type intentionally cannot authorize an NLA attempt. Even a
/// locally selected certificate is not a delegation contract with Windows.
pub(in crate::rdp) async fn check(
    lane: &Lane,
    store: &SharedStore,
    login: &Login,
    grant: &mut Grant,
) -> anyhow::Error {
    let result = run(lane, store, login, grant).await;
    if matches!(result, Ok(Blocker::CardChanged)) {
        grant.removed();
    } else {
        grant.denied();
    }
    match result {
        Ok(reason) => refusal(lane, reason),
        Err(error) => error,
    }
}

fn expired(lane: &Lane) -> anyhow::Error {
    anyhow!(lane.text(
        "Истекло время проверки сертификата. Вход не выполнялся.",
        "Certificate check timed out. No sign-in was attempted."
    ))
}

fn validate(lane: &Lane, store: &SharedStore, login: &Login, grant: &Grant) -> Result<()> {
    if *lane.stop.borrow() || lane.stop.has_changed().is_err() || !grant.bind_login(&login.profile)
    {
        return Err(refusal(lane, Blocker::Cancelled));
    }
    // Metadata and the prior pin only. This is not a TLS trust decision.
    drop(prompt_guard(
        lane,
        store,
        &login.profile,
        login.pin.as_deref(),
    )?);
    Ok(())
}

async fn run(
    lane: &Lane,
    store: &SharedStore,
    login: &Login,
    grant: &mut Grant,
) -> Result<Blocker> {
    let Some(request) = grant.take_check(&login.profile) else {
        bail!(lane.text(
            "Нет разового разрешения для обычного входа CredSSP. Повтора с паролем нет.",
            "No one-shot consent for standard CredSSP sign-in. No password retry."
        ));
    };
    let valid = || validate(lane, store, login, grant);
    let deadline = Instant::from_std(request.deadline());
    valid()?;
    let notice = lane.state(
        Stage::Authenticating,
        lane.text(
            "Локальная проверка смарт-карты. Подключение не открывается.",
            "Checking the smart card locally. No connection is opened.",
        ),
    );
    tokio::time::timeout_at(deadline, lane.publish(notice))
        .await
        .map_err(|_| expired(lane))??;
    valid()?;
    if Instant::now() >= deadline {
        return Err(expired(lane));
    }
    let stop = lane.stop.clone();
    let (tx, rx) = oneshot::channel();
    std::thread::Builder::new()
        .name("pt-card-check".into())
        .spawn(move || {
            // A system picker may outlive this pane. It never keeps the grant or
            // returns a handle; only a closed set of refusal codes crosses threads.
            let reason = ordinary::check(request, || {
                tx.is_closed()
                    || *stop.borrow()
                    || stop.has_changed().is_err()
                    || Instant::now() >= deadline
            });
            let _ = tx.send(reason);
        })
        .map_err(|_| refusal(lane, Blocker::PackageUnavailable))?;
    receive(lane, deadline, rx, valid).await
}

async fn receive(
    lane: &Lane,
    deadline: Instant,
    mut rx: oneshot::Receiver<Blocker>,
    valid: impl Fn() -> Result<()>,
) -> Result<Blocker> {
    let mut stop = lane.stop.clone();
    loop {
        tokio::select! {
            biased;
            _ = cancelled(&mut stop) => return Ok(Blocker::Cancelled),
            _ = tokio::time::sleep_until(deadline) => return Err(expired(lane)),
            reply = &mut rx => {
                valid()?;
                if Instant::now() >= deadline {
                    return Err(expired(lane));
                }
                return Ok(reply.unwrap_or(Blocker::Cancelled));
            }
            // Revoke while Windows still owns its dialog, not just at completion.
            _ = tokio::time::sleep(Duration::from_millis(250)) => valid()?,
        }
    }
}
