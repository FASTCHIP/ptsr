//! SSH listener lifecycle; forwarding is scoped to the owning session.
use super::{Arc, Event, Lane, Result, Session, socks_lane};

/// Binds the tunnel listener on loopback only: the requested port when the user
/// saved one, otherwise any free port.
pub(super) async fn local_tunnel_listener(
    preferred: Option<u16>,
) -> std::io::Result<tokio::net::TcpListener> {
    tokio::net::TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, preferred.unwrap_or(0))).await
}

pub(super) async fn tunnel_command(
    lane: &Lane,
    session: &Arc<Session>,
    tunnel: &mut tokio::task::JoinSet<()>,
    port: Option<u16>,
    local: Option<u16>,
) -> Result<()> {
    let Some(port) = port else {
        tunnel.shutdown().await;
        return lane
            .publish(Event::TunnelStatus {
                pane: lane.id,
                ports: None,
            })
            .await;
    };
    if port == 0 || !tunnel.is_empty() {
        return lane
            .publish(Event::Transfer {
                pane: lane.id,
                message: lane.text(
                    "Проверьте порт и остановите предыдущий туннель",
                    "Check port and stop the existing tunnel first",
                ),
            })
            .await;
    }
    if local == Some(0) {
        return lane
            .publish(Event::Transfer {
                pane: lane.id,
                message: lane.text("Проверьте локальный порт", "Check the local port"),
            })
            .await;
    }
    // A requested loopback port is honoured or refused; silently moving to a
    // different port would make the saved rule point somewhere else.
    let Ok(sock) = local_tunnel_listener(local).await else {
        let message = match local {
            Some(local) => format!(
                "{}{local}{}",
                lane.text("Локальный порт занят: ", "Local port is already in use: "),
                lane.text(
                    ". Закройте программу, которая его слушает, или сохраните другое правило.",
                    ". Close the program listening there or save another rule."
                )
            ),
            None => lane
                .text(
                    "Не удалось открыть локальный порт",
                    "Could not open local port",
                )
                .to_string(),
        };
        return lane
            .publish(Event::Transfer {
                pane: lane.id,
                message,
            })
            .await;
    };
    let local = sock.local_addr()?.port();
    let session = session.clone();
    let owner = lane.clone();
    tunnel.spawn(async move {
        while let Ok((mut client, origin)) = sock.accept().await {
            if !origin.ip().is_loopback() {
                continue;
            }
            match session.loopback_stream(port, origin.port()).await {
                Ok(mut remote) => {
                    let _ = tokio::io::copy_bidirectional(&mut client, &mut remote).await;
                }
                Err(_) => {
                    let _ = owner
                        .publish(Event::Transfer {
                            pane: owner.id,
                            message: owner.text(
                                "Туннель: сервер отклонил канал",
                                "Tunnel: server refused channel",
                            ),
                        })
                        .await;
                }
            }
        }
    });
    lane.publish(Event::TunnelStatus {
        pane: lane.id,
        ports: Some((local, port)),
    })
    .await
}
pub(super) async fn socks_command(
    lane: &Lane,
    session: &Arc<Session>,
    socks: &mut Option<socks_lane::Running>,
    enable: bool,
) -> Result<()> {
    if enable {
        if socks.is_some() {
            return lane
                .publish(Event::Transfer {
                    pane: lane.id,
                    message: lane.text(
                        "SOCKS5-прокси уже запущен",
                        "The SOCKS5 proxy is already running",
                    ),
                })
                .await;
        }
        return match socks_lane::Running::start(session).await {
            Ok(running) => {
                let port = running.port();
                *socks = Some(running);
                lane.publish(Event::SocksStatus {
                    pane: lane.id,
                    port: Some(port),
                })
                .await
            }
            Err(_) => {
                lane.publish(Event::Transfer {
                    pane: lane.id,
                    message: lane.text(
                        "Не удалось открыть локальный порт SOCKS5",
                        "Could not open the local SOCKS5 port",
                    ),
                })
                .await
            }
        };
    }
    if let Some(running) = socks.take() {
        running.stop().await;
    }
    lane.publish(Event::SocksStatus {
        pane: lane.id,
        port: None,
    })
    .await
}
