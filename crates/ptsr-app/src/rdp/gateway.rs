//! RD Gateway route consent, separate gateway sign-in step and target trust.
//!
//! GwClient combines authentication and tunnel setup. Never relax the
//! independent gateway pin or silently accept additional consent messages.

use super::*;
use ptsr_model::rdp::gateway::Gateway;

mod mstsgu;
mod progress;
mod tunnel;
pub(super) fn for_profile(
    lane: &Lane,
    profile: &ProfileMeta,
    gate: Option<Arc<std::sync::atomic::AtomicBool>>,
) -> Result<Arc<dyn Backend>> {
    if let Some(route) = profile.rdp_options.rd_gateway {
        let strict = strict_pair(profile, route, cfg!(target_os = "linux"))
            .map_err(|fault| fault.into_error(lane))?;
        if strict {
            if !ironrdp_mstsgu::GwClient::system_kerberos_available() {
                return Err(Fault::KerberosPolicy.into_error(lane));
            }
            return Ok(mstsgu::system_http(profile, route, lane.stop.clone(), gate));
        }
    }
    Ok(mstsgu::for_attempt(gate))
}

fn strict_pair(profile: &ProfileMeta, route: Gateway, linux: bool) -> Result<bool, Fault> {
    let system = profile.rdp_options.nla == Nla::SystemKerberosOnly;
    if !(route.system_http() || linux && system) {
        return Ok(false);
    }
    if !linux
        || !system
        || !route.system_http()
        || !route.is_complete()
        || !profile
            .rdp_options
            .nla
            .valid_for(&profile.host, &profile.username)
        || profile.port == 0
        || !ptsr_rdp::session::system_kerberos_available()
    {
        return Err(Fault::KerberosPolicy);
    }
    Ok(true)
}
#[cfg(test)]
pub(super) use mstsgu::installed;

fn next_request() -> u64 {
    use std::sync::atomic::{AtomicU64, Ordering};
    static NEXT: AtomicU64 = AtomicU64::new(1);
    NEXT.fetch_add(1, Ordering::Relaxed)
}

const AUTH_API: &str = "GwClient (SHA256 + consent)";
#[cfg(test)]
const TRANSPORT_API: &str = "test transport";

/// Opaque authorization marker. No credential or server text crosses this boundary.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum AuthGrant {
    Separate,
    #[allow(dead_code)]
    ProviderDefault,
}

/// Reported by the provider for its own validated session, never from the
/// configured pin. The same attempt owns verification, sign-in and open.
pub(super) struct GatewayEvidence {
    leaf_hex: String,
    name_matches: bool,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) struct TargetCertificate {
    pub fingerprint: String,
    pub name_mismatch: bool,
}

#[allow(dead_code)] // Constructed by the synthetic provider/transport boundary in tests.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum InspectFault {
    Channel(&'static str),
    TargetRefused(u32),
    TargetMode,
    Target(&'static str),
    Certificate(peer::CertIssue),
}

#[allow(dead_code)] // Provider/transport outcomes exercised by the boundary tests.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum Fault {
    Cancelled,
    RouteDeclined,
    LoginDeclined,
    AuthUnavailable(&'static str),
    TransportUnavailable(&'static str),
    AuthRefused,
    LoginMode,
    KerberosPolicy,
    KerberosUnconfirmed,
    ClientValidationConfig,
    UnsupportedFeature,
    GatewayTrust,
    RouteDenied,
    PolicyUnsupported,
    ConsentRequired,
    UnsupportedAuth,
    Channel(&'static str),
    GatewayStep(&'static str, &'static str, Option<u32>),
    Inspect(InspectFault),
    TargetDenied,
    RouteChanged,
    TrustChanged,
    CertificateChanged,
    Timeout,
    InvalidRoute,
    Worker,
}

impl Fault {
    pub(super) fn into_error(self, lane: &Lane) -> anyhow::Error {
        let message = progress::fault(lane, self);
        anyhow::Error::new(self).context(message)
    }
}

impl std::fmt::Display for Fault {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Cancelled => "RD Gateway cancelled",
            Self::RouteDeclined => "RD Gateway route declined",
            Self::LoginDeclined => "RD Gateway sign-in declined",
            Self::AuthUnavailable(_) => "RD Gateway requires a separate username",
            Self::TransportUnavailable(_) => "RD Gateway transport API unavailable",
            Self::AuthRefused => "RD Gateway authorization refused",
            Self::LoginMode => "RD Gateway separate sign-in required",
            Self::KerberosPolicy => "RD Gateway Kerberos policy required",
            Self::KerberosUnconfirmed => "RD Gateway Kerberos not confirmed",
            Self::ClientValidationConfig => "Invalid RD Gateway client validation configuration",
            Self::UnsupportedFeature => "Unsupported RD Gateway library feature",
            Self::GatewayTrust => "RD Gateway identity rejected",
            Self::RouteDenied => "RD Gateway rejected the request (HTTP 403)",
            Self::PolicyUnsupported => "Unsupported RD Gateway tunnel policy",
            Self::ConsentRequired => "Additional RD Gateway consent required",
            Self::UnsupportedAuth => "Unsupported RD Gateway authentication method",
            Self::Channel(_) | Self::GatewayStep(..) => "RD Gateway channel interrupted",
            Self::Inspect(InspectFault::Channel(_)) => {
                "RD Gateway channel interrupted during target check"
            }
            Self::Inspect(InspectFault::TargetRefused(_)) => "RDP target refused negotiation",
            Self::Inspect(InspectFault::TargetMode) => {
                "RDP target did not select the required mode"
            }
            Self::Inspect(InspectFault::Target(_)) => "RD Gateway target check failed",
            Self::Inspect(InspectFault::Certificate(_)) => "RDP target certificate rejected",
            Self::TargetDenied => "RD Gateway target certificate declined",
            Self::RouteChanged => "RD Gateway route changed",
            Self::TrustChanged => "RDP trust changed",
            Self::CertificateChanged => "RDP certificate changed",
            Self::Timeout => "RD Gateway timeout",
            Self::InvalidRoute => "invalid RD Gateway route",
            Self::Worker => "RD Gateway worker interrupted",
        })
    }
}

impl std::error::Error for Fault {}

/// A single attempt. A combined provider may hold an authorized tunnel
/// privately until `open` releases it after the route has been rechecked.
pub(super) trait Backend: Send + Sync {
    fn needs_input(&self) -> bool {
        false
    }

    /// One backend per attempt. Retain the cancellation receiver through
    /// authorization, open and all channel I/O. True or disconnect means stop.
    fn verify(
        &self,
        host: &str,
        port: u16,
        pin: &str,
        cancel: tokio::sync::watch::Receiver<bool>,
    ) -> Result<GatewayEvidence, Fault>;

    fn authorize(
        &self,
        route: Gateway,
        target_host: &str,
        target_port: u16,
        input: Option<SecretText>,
    ) -> Result<AuthGrant, Fault>;

    fn open(
        &self,
        route: Gateway,
        grant: AuthGrant,
        target_host: &str,
        target_port: u16,
    ) -> Result<peer::Channel, Fault>;
}

fn stopped(lane: &Lane) -> bool {
    lane.stop.has_changed().is_err() || *lane.stop.borrow()
}

fn active(lane: &Lane) -> Result<()> {
    if stopped(lane) {
        Err(Fault::Cancelled.into_error(lane))
    } else {
        Ok(())
    }
}

async fn blocking<T: Send + 'static>(
    lane: &Lane,
    work: impl FnOnce() -> Result<T, Fault> + Send + 'static,
) -> Result<T> {
    active(lane)?;
    let mut stop = lane.stop.clone();
    let queued = stop.clone();
    let mut job = task::spawn_blocking(move || {
        // The pane can close while the worker is waiting for a thread.
        if queued.has_changed().is_err() || *queued.borrow() {
            return Err(Fault::Cancelled);
        }
        work()
    });
    let result = tokio::select! {
        biased;
        _ = cancelled(&mut stop) => {
            // StopSocket signals the provider on unwind; late results own
            // their channels and close them even if the receiver is gone.
            job.abort();
            return Err(Fault::Cancelled.into_error(lane));
        }
        result = timeout(Duration::from_secs(20), &mut job) => result,
    };
    match result {
        Ok(Ok(value)) => value.map_err(|fault| fault.into_error(lane)),
        Ok(Err(_join)) => Err(Fault::Worker.into_error(lane)),
        Err(_) => {
            job.abort();
            Err(Fault::Timeout.into_error(lane))
        }
    }
}

fn check_state(
    lane: &Lane,
    current: (Option<Gateway>, Option<String>),
    expected_route: Gateway,
    expected_pin: Option<&str>,
) -> Result<()> {
    // Refresh may have waited on the store. Recheck before using its result.
    active(lane)?;
    if current.0 != Some(expected_route) {
        return Err(Fault::RouteChanged.into_error(lane));
    }
    if current.1.as_deref() != expected_pin {
        return Err(Fault::TrustChanged.into_error(lane));
    }
    Ok(())
}

fn validate_gateway_input(input: &SecretText) -> Result<(), Fault> {
    if input.expose().is_empty() || input.expose().len() > 64 * 1024 {
        return Err(Fault::LoginMode);
    }
    Ok(())
}

/// Return the inspected, still-owned channel, never a request to redial H.
pub(super) async fn establish<T: Send + 'static>(
    lane: &Lane,
    route: Gateway,
    target_host: &str,
    target_port: u16,
    store: &mut impl TargetStore,
    backend: Arc<dyn Backend>,
    inspect: impl FnOnce(peer::Channel, Option<String>) -> Result<(T, TargetCertificate), InspectFault>
    + Send
    + 'static,
) -> Result<(StopSocket, T, String)> {
    active(lane)?;
    let (host, port, pin) = route
        .parts()
        .ok_or_else(|| Fault::InvalidRoute.into_error(lane))?;
    let gateway_host = host.to_owned();
    let gateway_port = port;
    let gateway_pin = pin.to_owned();
    let current = store.current()?;
    let prior = current.1.clone();
    check_state(lane, current, route, prior.as_deref())?;

    let fingerprint = format!("RD Gateway SHA256:{gateway_pin}");
    let request = next_request();
    let answer = lane
        .ask(
            Expected::GatewayTrust(request, fingerprint.clone()),
            Event::GatewayTrust {
                request,
                pane: lane.id,
                host: format!("RD Gateway {gateway_host}:{gateway_port} → {target_host}"),
                port: target_port,
                fingerprint,
                name_mismatch: None,
            },
        )
        .await
        .map_err(|error| progress::interrupted(lane, "G", error))?;
    if !matches!(answer, Reply::GatewayTrust { accept: true, .. }) {
        return Err(Fault::RouteDeclined.into_error(lane));
    }
    active(lane)?;
    check_state(lane, store.current()?, route, prior.as_deref())?;

    if backend.needs_input() && (!route.requires_login() || route.identity().is_empty()) {
        return Err(Fault::AuthUnavailable(AUTH_API).into_error(lane));
    }
    progress::status(
        lane,
        "RD Gateway: проверка подлинности шлюза…",
        "RD Gateway: checking gateway identity…",
    )?;
    let (signal, cancel) = tokio::sync::watch::channel(false);
    let stop = StopSocket::Gateway(signal, Arc::default());
    let verifier = backend.clone();
    let endpoint = gateway_host.clone();
    let expected = gateway_pin.clone();
    let evidence = blocking(lane, move || {
        verifier.verify(&endpoint, gateway_port, &expected, cancel)
    })
    .await?;
    if !evidence.name_matches || !gateway_pin.eq_ignore_ascii_case(&evidence.leaf_hex) {
        return Err(Fault::GatewayTrust.into_error(lane));
    }
    active(lane)?;
    check_state(lane, store.current()?, route, prior.as_deref())?;
    progress::status(
        lane,
        "RD Gateway: требуется отдельное подтверждение входа на шлюз…",
        "RD Gateway: separate gateway sign-in confirmation required…",
    )?;
    let request = next_request();
    let answer = lane
        .ask(
            Expected::GatewayLogin(request),
            Event::GatewayLogin {
                request,
                pane: lane.id,
                host: gateway_host.clone(),
                port: gateway_port,
            },
        )
        .await
        .map_err(|error| progress::interrupted(lane, "LOGIN", error))?;
    if !matches!(answer, Reply::GatewayLogin { accept: true, .. }) {
        return Err(Fault::LoginDeclined.into_error(lane));
    }
    active(lane)?;
    check_state(lane, store.current()?, route, prior.as_deref())?;
    let input = if backend.needs_input() {
        let request = next_request();
        let answer = lane
            .ask(
                Expected::GatewayPassword(request),
                Event::GatewayPassword {
                    pane: lane.id,
                    request,
                    label: gateway_password_label(lane, &route, &gateway_host, gateway_port),
                },
            )
            .await
            .map_err(|error| progress::interrupted(lane, "LOGIN", error))?;
        let Reply::GatewayPassword(_, input) = answer else {
            return Err(Fault::LoginDeclined.into_error(lane));
        };
        active(lane)?;
        check_state(lane, store.current()?, route, prior.as_deref())?;
        validate_gateway_input(&input).map_err(|fault| fault.into_error(lane))?;
        Some(input)
    } else {
        None
    };

    progress::status(
        lane,
        "RD Gateway: отдельный вход на шлюз выполняется…",
        "RD Gateway: separate gateway sign-in in progress…",
    )?;
    let target_host_owned = target_host.to_owned();
    let authorizer = Arc::clone(&backend);
    let grant = blocking(lane, move || {
        authorizer.authorize(route, &target_host_owned, target_port, input)
    })
    .await?;
    if route.requires_login() && grant != AuthGrant::Separate {
        return Err(Fault::LoginMode.into_error(lane));
    }
    active(lane)?;
    check_state(lane, store.current()?, route, prior.as_deref())?;

    progress::status(
        lane,
        "RD Gateway: вход подтверждён. Открытие канала…",
        "RD Gateway: sign-in confirmed. Opening channel…",
    )?;
    let target_host_owned = target_host.to_owned();
    let link = blocking(lane, move || {
        backend.open(route, grant, &target_host_owned, target_port)
    })
    .await?;
    active(lane)?;
    check_state(lane, store.current()?, route, prior.as_deref())?;

    progress::status(
        lane,
        "RD Gateway: канал открыт. Проверка TLS цели…",
        "RD Gateway: channel open. Checking target TLS…",
    )?;
    let known = prior.clone();
    let (candidate, certificate) =
        blocking(lane, move || inspect(link, known).map_err(Fault::Inspect)).await?;
    active(lane)?;
    check_state(lane, store.current()?, route, prior.as_deref())?;

    if let Some(previous) = prior.as_deref() {
        if previous != certificate.fingerprint {
            return Err(Fault::CertificateChanged.into_error(lane));
        }
    } else {
        let request = next_request();
        let answer = lane
            .ask(
                Expected::GatewayTrust(request, certificate.fingerprint.clone()),
                Event::GatewayTrust {
                    request,
                    pane: lane.id,
                    host: target_host.to_owned(),
                    port: target_port,
                    fingerprint: certificate.fingerprint.clone(),
                    name_mismatch: Some(certificate.name_mismatch),
                },
            )
            .await
            .map_err(|error| progress::interrupted(lane, "H", error))?;
        if !matches!(answer, Reply::GatewayTrust { accept: true, .. }) {
            return Err(Fault::TargetDenied.into_error(lane));
        }
        active(lane)?;
        let current = store.current()?;
        check_state(lane, current, route, prior.as_deref())?;
        store.remember(lane, &certificate.fingerprint)?;
    }
    let current = store.current()?;
    check_state(lane, current, route, Some(certificate.fingerprint.as_str()))?;
    progress::status(
        lane,
        "RD Gateway: оба доверия подтверждены. Активация сеанса…",
        "RD Gateway: both trusts approved. Activating session…",
    )?;
    active(lane)?;
    Ok((stop, candidate, certificate.fingerprint))
}

fn gateway_password_label(lane: &Lane, route: &Gateway, host: &str, port: u16) -> String {
    let mut label = format!("RD Gateway {host}:{port} — {}", route.identity());
    if route.system_http() {
        label.push_str(lane.lang.text(
            "\nТолько для этого входа на шлюз: системный KDC, Kerberos (HTTP OUT и IN) с привязкой к TLS. Без NTLM. Пароль цели вводится отдельно.",
            "\nFor this gateway login only: system KDC, Kerberos (HTTP OUT and IN) bound to TLS. No NTLM. The target password is entered separately.",
        ));
    }
    label
}

/// Even after a live session, route consent covers one attempt only.
pub(super) fn attempt_end(lane: &Lane, route: Option<Gateway>, end: End) -> End {
    match (route, end) {
        (Some(_), End::Lost(reason)) => End::Stop(anyhow!(
            "{reason} {}",
            lane.text(
                "RD Gateway: повторите подключение вручную. Автоповтор отключён.",
                "RD Gateway: reconnect manually. Automatic retry is disabled."
            )
        )),
        (_, end) => end,
    }
}

#[cfg(test)]
mod tests;
