//! One tab owns the STA's lifetime, not its HWND or any Windows credentials.
use super::*;
use ptsr_model::rdp::card::WindowsSession;
use ptsr_rdp::session::ordinary::{WindowsFailure, windows_session};
use tokio::sync::mpsc as signal;

enum Notice {
    LoggedIn,
    Ended(std::result::Result<(), WindowsFailure>),
}

/// The stock control enforces Windows trust, not the profile's pinned key.
/// Never discard a pin, a strict package policy or an indirect route.
fn guard_destination(lane: &Lane, store: &SharedStore, login: &Login, grant: &Grant) -> Result<()> {
    alive(lane)?;
    if login.pin.is_some()
        || !ptsr_model::rdp::card::windows_target(&login.profile)
        || !grant.bind_login(&login.profile)
    {
        bail!(lane.text("Для окна Windows нужен прямой профиль без закреплённого сертификата и без заданного пакета NLA.","The Windows control needs a direct profile without a pinned server certificate or a forced NLA package."));
    }
    drop(prompt_guard(lane, store, &login.profile, None)?);
    Ok(())
}

pub(in crate::rdp) async fn run(
    lane: &Lane,
    store: &SharedStore,
    login: &Login,
    g: &mut Grant,
) -> Result<End> {
    run_with(lane, store, login, g, |permit, tx, stop| {
        std::thread::Builder::new()
            .name("pt-rdp-win-card".into())
            .spawn(move || {
                let stopped = || tx.is_closed() || *stop.borrow() || stop.has_changed().is_err();
                let outcome = windows_session(permit, stopped, || {
                    let _ = tx.send(Notice::LoggedIn);
                });
                let _ = tx.send(Notice::Ended(outcome));
            })?;
        Ok(())
    })
    .await
}

async fn run_with(
    lane: &Lane,
    store: &SharedStore,
    login: &Login,
    g: &mut Grant,
    launch: impl FnOnce(
        WindowsSession,
        signal::UnboundedSender<Notice>,
        tokio::sync::watch::Receiver<bool>,
    ) -> Result<()>,
) -> Result<End> {
    guard_destination(lane, store, login, g)?;
    let ticket = g.take_windows(&login.profile).ok_or_else(|| {
        anyhow!(lane.text(
            "Требуется новое согласие на вход Windows и доступ ко всем картам.",
            "Fresh Windows login and all-card permission required."
        ))
    })?;
    let mut stop = lane.stop.clone();
    lane.publish(lane.state(
        Stage::Authenticating,
        lane.text(
            "Выберите смарт-карту в окне Windows. Вкладка управляет подключением.",
            "Choose a smart card in Windows. This tab controls the connection.",
        ),
    ))
    .await?;
    guard_destination(lane, store, login, g)?;
    if !ticket.ready() {
        return Ok(End::Closed);
    }
    // Dropping rx also cancels a late or still-active OS worker. The only
    // producer can send at most one login notification and one final result.
    let (tx, mut rx) = signal::unbounded_channel();
    launch(ticket, tx, stop.clone())?;
    let mut logged = false;
    loop {
        tokio::select! {biased;
            _=cancelled(&mut stop)=>return Ok(End::Closed),
            event=rx.recv()=>{
                if !g.live(){return Ok(End::Closed);}
                guard_destination(lane,store,login,g)?;
                match event {
                    Some(Notice::LoggedIn)if !logged=>{
                        logged=true;
                        lane.publish(lane.state(Stage::Connected,lane.text("Вход Windows выполнен. Рабочий стол — в отдельном окне PTSR.","Windows logon completed. The desktop is in the PTSR window."))).await?;
                    }
                    Some(Notice::Ended(Ok(()))) if logged=>return Ok(End::Closed),
                    Some(Notice::Ended(Err(WindowsFailure::Cancelled)))=>return Ok(End::Closed),
                    Some(Notice::Ended(Err(WindowsFailure::Policy|WindowsFailure::Setup)))=>bail!(lane.text("Не удалось включить защищённый режим Windows RDP. Нужен компонент Windows 11 24H2 или новее. Другой вход не запускался.","Could not apply Windows RDP security settings. Requires the Windows 11 24H2 control or later. No fallback.")),
                    _=>bail!(lane.text("Системный сеанс RDP прерван или вход не подтверждён. Без повтора.","Windows RDP stopped or logon was not confirmed. No retry.")),
                }
            }
            _=tokio::time::sleep(Duration::from_millis(150))=>{
                if !g.live(){return Ok(End::Closed);}
                guard_destination(lane,store,login,g)?;
            }
        }
    }
}

#[cfg(test)]
mod tests;
