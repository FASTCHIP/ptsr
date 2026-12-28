//! One MS-TSGU client per attempt. Authentication and channel creation are
//! one library future; only release the stream after checking the policy.
use super::*;
use ironrdp_mstsgu::{
    GwClient, GwConnectTarget, GwConsentCallback, GwErrorKind, GwPinPolicy, GwTunnelPolicy,
    GwVerifiedGateway,
};
use std::net::SocketAddr;
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::sync::watch;

// A single test future can supply its memory provider without replacing the
// session's gate calculation or affecting another attempt on the same thread.
#[cfg(test)]
tokio::task_local! {
    pub(super) static TEST_ADAPTER:
        Box<dyn Fn(Option<Arc<std::sync::atomic::AtomicBool>>) -> Arc<dyn Backend>>;
}

pub(in crate::rdp) fn for_attempt(
    gate: Option<Arc<std::sync::atomic::AtomicBool>>,
) -> Arc<dyn Backend> {
    #[cfg(test)]
    if let Ok(adapter) = TEST_ADAPTER.try_with(|factory| factory(gate.clone())) {
        return adapter;
    }
    scoped_adapter(Iron, gate)
}

#[cfg(test)]
pub(in crate::rdp) fn installed() -> Arc<dyn Backend> {
    adapter(Iron)
}

pub(super) struct Connected<S> {
    pub stream: S,
    pub address: SocketAddr,
    pub policy: GwTunnelPolicy,
    pub grant: AuthGrant,
}

pub(super) trait Provider: Send + 'static {
    type Verified: Send;
    type Stream: AsyncRead + AsyncWrite + Unpin + Send + 'static;

    const NEEDS_INPUT: bool = false;

    fn enforced_idle(_stream: &Self::Stream) -> Option<u32> {
        None
    }

    async fn verify(
        self,
        host: &str,
        port: u16,
        pin: &str,
    ) -> Result<(GatewayEvidence, Self::Verified), Fault>;

    async fn connect(
        verified: Self::Verified,
        route: &Gateway,
        input: Option<SecretText>,
        host: &str,
        port: u16,
        cancel: watch::Receiver<bool>,
        consent: &mut GwConsentCallback<'_>,
    ) -> Result<Connected<Self::Stream>, Fault>;
}

struct Iron;

impl Provider for Iron {
    type Verified = GwVerifiedGateway;
    type Stream = GwClient;
    const NEEDS_INPUT: bool = true;

    fn enforced_idle(stream: &Self::Stream) -> Option<u32> {
        stream.enforced_idle_minutes()
    }

    async fn verify(
        self,
        host: &str,
        port: u16,
        pin: &str,
    ) -> Result<(GatewayEvidence, Self::Verified), Fault> {
        let policy = GwPinPolicy::new(pin, peer::fingerprint).map_err(|e| classify(e.kind()))?;
        let verified = GwClient::prepare_pinned(&format!("{host}:{port}"), policy)
            .await
            .map_err(|e| classify(e.kind()))?;
        let evidence = GatewayEvidence {
            leaf_hex: verified.leaf_hex().to_owned(),
            name_matches: true, // strict validation is required to construct GwVerifiedGateway
        };
        Ok((evidence, verified))
    }

    async fn connect(
        verified: Self::Verified,
        route: &Gateway,
        input: Option<SecretText>,
        host: &str,
        port: u16,
        _cancel: watch::Receiver<bool>,
        consent: &mut GwConsentCallback<'_>,
    ) -> Result<Connected<GwClient>, Fault> {
        let (gateway, gateway_port, _) = route.parts().ok_or(Fault::InvalidRoute)?;
        let input = input.ok_or(Fault::LoginDeclined)?;
        validate_gateway_input(&input)?;
        if route.system_http() || !route.requires_login() || route.identity().is_empty() {
            return Err(Fault::LoginMode);
        }
        let target = GwConnectTarget {
            gw_endpoint: format!("{gateway}:{gateway_port}"),
            gw_user: route.identity().to_owned(),
            gw_pass: input.expose().to_owned(),
            smart_card: None,
            server: host.to_owned(),
        };
        drop(input);
        let (client, local, proof) =
            GwClient::connect_pinned_with_consent(verified, target, "PTSR", port, consent)
                .await
                .map_err(|error| phase(error.kind(), &error.to_string()))?;
        let policy = client.tunnel_policy().clone();
        let grant = match proof {
            ironrdp_mstsgu::GwSignIn::Http | ironrdp_mstsgu::GwSignIn::Extended => {
                AuthGrant::Separate
            }
            ironrdp_mstsgu::GwSignIn::KerberosPair => return Err(Fault::LoginMode),
        };
        Ok(Connected {
            stream: client,
            address: local,
            policy,
            grant,
        })
    }
}

mod linux;
pub(super) use linux::system_http;

// Only allowlisted local stages and numeric status codes reach the UI. Never
// forward a provider's source chain (HTTP headers, credentials, peer text).
pub(super) fn phase(kind: &GwErrorKind, description: &str) -> Fault {
    let Fault::Channel(fallback) = classify(kind) else {
        return classify(kind);
    };
    // ironrdp-error 0.2.1: Display prefixes the static operation with [..].
    let ctx = description
        .strip_prefix('[')
        .and_then(|s| s.split_once(']'))
        .map(|(op, _)| op);
    let stage = match ctx.unwrap_or("") {
        "system gateway Kerberos" => "SSPIKRB",
        "OUTSTARTRESET" => "OUTSTARTRESET",
        "OUTAUTHRESET" => "OUTAUTHRESET",
        "INSTARTRESET" => "INSTARTRESET",
        "INAUTHRESET" => "INAUTHRESET",
        "HTTPCLOSE" => "HTTPCLOSE",
        "TLSRECORD" => "TLSRECORD",
        "HTTPPIPE" => "HTTPPIPE",
        "HTTPIO" => "HTTPIO",
        "INREADY" => "INREADY",
        "OUTREADY" => "OUTREADY",
        "INEOF" => "INEOF",
        "OUTEOF" => "OUTEOF",
        "INPARSE" => "INPARSE",
        "OUTPARSE" => "OUTPARSE",
        "INAUTH" => "INAUTH",
        "OUTAUTH" => "OUTAUTH",
        "INSTART" => "INSTART",
        "OUTSTART" => "OUTSTART",
        "Handshake" => "HELLO",
        "TunnelDecode" | "Tunnel" => "TUNNEL",
        "UnnegotiatedIdleTimeout" => "IDLECAPS",
        "TunnelAuth" => "AUTHORIZE",
        "ChannelCreate" | "ChannelResp" => "CHANNEL",
        "extended authentication" | "extended authentication response" => "EXTAUTH",
        "negotiate initialize security context" => "NEGOTIATE",
        "ntlm initialize security context" => "NTLM",
        "create negotiate package" | "acquire negotiate credentials" => "SSPI",
        "send rdg authentication request" => "HTTPAUTH",
        "read rdg out seed" => "OUTSEED",
        "rdg out data" | "http/1 out handshake" => "OUT",
        "send rdg in data request" | "rdg in data" | "http/1 in handshake" => "IN",
        "websocket send" | "websocket read" | "websocket upgrade connection lost" => "WEBSOCKET",
        "read_packet" | "Stream closed" | "PktHdr" | "decode packet header" => "FRAMING",
        "drain rdg authentication body" | "drain rdg in authentication body" => "HTTPBODY",
        _ => match kind {
            GwErrorKind::HttpStatus(_) => "HTTP",
            GwErrorKind::GatewayCode(_) => "CONTROL",
            _ => return Fault::Channel(fallback),
        },
    };
    let code = match kind {
        GwErrorKind::GatewayCode(n) => Some(*n),
        GwErrorKind::HttpStatus(n) => Some(u32::from(*n)),
        _ => None,
    };
    Fault::GatewayStep(stage, fallback, code)
}

pub(super) fn classify(error: &GwErrorKind) -> Fault {
    match error {
        GwErrorKind::InvalidGwTarget => Fault::InvalidRoute,
        GwErrorKind::GatewayIdentity => Fault::GatewayTrust,
        GwErrorKind::SignInUnconfirmed => Fault::LoginMode,
        GwErrorKind::InvalidCertificateValidation => Fault::ClientValidationConfig,
        GwErrorKind::UnsupportedFeature => Fault::UnsupportedFeature,
        GwErrorKind::HttpStatus(401) => Fault::AuthRefused,
        GwErrorKind::HttpStatus(403) => Fault::RouteDenied,
        GwErrorKind::UnsupportedExtendedAuthentication(_) => Fault::UnsupportedAuth,
        GwErrorKind::ConsentDeclined => Fault::ConsentRequired,
        GwErrorKind::GatewayCode(_) => Fault::Channel("MS-TSGU control"),
        // Stable labels only: native errors may contain arbitrary peer text.
        GwErrorKind::HttpStatus(_) => Fault::Channel("HTTP"),
        GwErrorKind::PacketEof => Fault::Channel("MS-TSGU EOF"),
        GwErrorKind::Encode => Fault::Channel("MS-TSGU encode"),
        GwErrorKind::Decode => Fault::Channel("MS-TSGU decode"),
        GwErrorKind::Connect => Fault::Channel("MS-TSGU transport"),
        GwErrorKind::Custom => Fault::Channel("MS-TSGU provider"),
        _ => Fault::Channel("MS-TSGU"),
    }
}

enum Attempt<P: Provider> {
    Fresh(P),
    Verified {
        provider: P::Verified,
        endpoint: String,
        pin: String,
        cancel: watch::Receiver<bool>,
    },
    Authorized {
        route: Box<Gateway>,
        host: String,
        port: u16,
        grant: AuthGrant,
        cancel: watch::Receiver<bool>,
        channel: peer::Channel,
    },
    Spent,
}

struct Adapter<P: Provider>(
    Mutex<Attempt<P>>,
    Option<Arc<std::sync::atomic::AtomicBool>>,
);

#[cfg(test)]
pub(super) fn adapter<P: Provider>(provider: P) -> Arc<dyn Backend> {
    scoped_adapter(provider, None)
}

pub(super) fn scoped_adapter<P: Provider>(
    provider: P,
    gate: Option<Arc<std::sync::atomic::AtomicBool>>,
) -> Arc<dyn Backend> {
    Arc::new(Adapter(Mutex::new(Attempt::Fresh(provider)), gate))
}

impl<P: Provider> Adapter<P> {
    fn take(&self) -> Result<Attempt<P>, Fault> {
        let mut state = self.0.lock().map_err(|_| Fault::Worker)?;
        Ok(std::mem::replace(&mut *state, Attempt::Spent))
    }
}

// MS-TSGU 2.2.5.3.7 and 2.2.10.17. Treat individual disable bits at
// least as strictly as DISABLE_ALL. A positive timeout needs a matching
// live timer. Never infer a grant from a zero mask. Restrictive replies
// require an attempt that can keep *all* redirected resources disabled.
pub(super) fn enforce_policy(
    policy: &GwTunnelPolicy,
    display_only: Option<&std::sync::atomic::AtomicBool>,
    armed_minutes: Option<u32>,
) -> Result<(), Fault> {
    const ENABLE_ALL: u32 = 0x8000_0000;
    const DISABLE_ALL: u32 = 0x4000_0000;
    const DISABLE_INDIVIDUAL: u32 = 0x01 | 0x02 | 0x04 | 0x08 | 0x10;
    if policy.soh_response.is_some()
        || policy.idle_timeout_minutes.filter(|n| *n != 0) != armed_minutes
    {
        return Err(Fault::PolicyUnsupported);
    }
    match policy.redirection_flags {
        // Local per-attempt consent still applies; this grants nothing.
        None | Some(ENABLE_ALL) => Ok(()),
        Some(mask) if mask & !(DISABLE_ALL | DISABLE_INDIVIDUAL) == 0 => {
            let gate = display_only.ok_or(Fault::PolicyUnsupported)?;
            gate.store(true, std::sync::atomic::Ordering::Release);
            Ok(())
        }
        _ => Err(Fault::PolicyUnsupported),
    }
}

impl<P: Provider> Backend for Adapter<P> {
    fn needs_input(&self) -> bool {
        P::NEEDS_INPUT
    }

    fn verify(
        &self,
        host: &str,
        port: u16,
        pin: &str,
        mut cancel: watch::Receiver<bool>,
    ) -> Result<GatewayEvidence, Fault> {
        let Attempt::Fresh(provider) = self.take()? else {
            return Err(Fault::Worker);
        };
        let (evidence, provider) = tokio::runtime::Handle::current().block_on(async {
            tokio::select! {
                biased;
                _ = cancelled(&mut cancel) => Err(Fault::Cancelled),
                result = provider.verify(host, port, pin) => result,
            }
        })?;
        // Verification can finish in the same poll that cancels the attempt.
        if cancel.has_changed().is_err() || *cancel.borrow() {
            return Err(Fault::Cancelled);
        }
        if !evidence.name_matches || !pin.eq_ignore_ascii_case(&evidence.leaf_hex) {
            return Err(Fault::GatewayTrust);
        }
        *self.0.lock().map_err(|_| Fault::Worker)? = Attempt::Verified {
            provider,
            endpoint: format!("{host}:{port}"),
            pin: evidence.leaf_hex.clone(),
            cancel,
        };
        Ok(evidence)
    }

    fn authorize(
        &self,
        route: Gateway,
        host: &str,
        port: u16,
        input: Option<SecretText>,
    ) -> Result<AuthGrant, Fault> {
        let Attempt::Verified {
            provider,
            endpoint,
            pin,
            mut cancel,
        } = self.take()?
        else {
            return Err(Fault::Worker);
        };
        let (gateway, gateway_port, expected) = route.parts().ok_or(Fault::InvalidRoute)?;
        if endpoint != format!("{gateway}:{gateway_port}") || !pin.eq_ignore_ascii_case(expected) {
            return Err(Fault::GatewayTrust);
        }
        if host.is_empty() || port == 0 {
            return Err(Fault::InvalidRoute);
        }
        // A route decision isn't acceptance of an unseen server banner.
        let mut requested = false;
        let mut decline = |_: &str| {
            requested = true;
            false
        };
        let provider_stop = cancel.clone();
        let Connected {
            stream,
            address,
            policy,
            grant,
        } = tokio::runtime::Handle::current().block_on(async {
            tokio::select! {
                biased;
                _ = cancelled(&mut cancel) => Err(Fault::Cancelled),
                result = P::connect(provider, &route, input, host, port, provider_stop, &mut decline) => result,
            }
        })?;
        if requested {
            return Err(Fault::ConsentRequired);
        }
        if route.requires_login() && grant != AuthGrant::Separate {
            return Err(Fault::LoginMode);
        }
        let armed = P::enforced_idle(&stream);
        if let Err(fault) = enforce_policy(&policy, self.1.as_deref(), armed) {
            if self.1.is_none() {
                return Err(fault);
            }
            let (reason, value) = if policy.soh_response.is_some() {
                ("POLICYSOH", None)
            } else if policy.idle_timeout_minutes.filter(|n| *n != 0) != armed {
                ("POLICYIDLE", policy.idle_timeout_minutes)
            } else {
                ("POLICYFLAGS", policy.redirection_flags)
            };
            return Err(Fault::GatewayStep(reason, "policy", value));
        }
        if cancel.has_changed().is_err() || *cancel.borrow() {
            return Err(Fault::Cancelled);
        }
        *self.0.lock().map_err(|_| Fault::Worker)? = Attempt::Authorized {
            route: Box::new(route),
            host: host.to_owned(),
            port,
            grant,
            cancel: cancel.clone(),
            channel: tunnel::channel(stream, address, cancel),
        };
        Ok(grant)
    }

    fn open(
        &self,
        route: Gateway,
        grant: AuthGrant,
        host: &str,
        port: u16,
    ) -> Result<peer::Channel, Fault> {
        let Attempt::Authorized {
            route: approved,
            host: target,
            port: resource,
            grant: issued,
            cancel,
            channel,
        } = self.take()?
        else {
            return Err(Fault::Worker);
        };
        if cancel.has_changed().is_err() || *cancel.borrow() {
            return Err(Fault::Cancelled);
        }
        if grant != issued {
            return Err(Fault::LoginMode);
        }
        if *approved != route || target != host || resource != port {
            return Err(Fault::RouteChanged);
        }
        Ok(channel)
    }
}
