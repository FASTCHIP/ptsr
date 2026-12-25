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
        consent: &mut GwConsentCallback<'_>,
    ) -> Result<Connected<Self::Stream>, Fault>;
}

struct Iron;

impl Provider for Iron {
    type Verified = GwVerifiedGateway;
    type Stream = GwClient;
    const NEEDS_INPUT: bool = true;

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
        consent: &mut GwConsentCallback<'_>,
    ) -> Result<Connected<GwClient>, Fault> {
        let (gateway, gateway_port, _) = route.parts().ok_or(Fault::InvalidRoute)?;
        let input = input.ok_or(Fault::LoginDeclined)?;
        validate_gateway_input(&input)?;
        if !route.requires_login() || route.identity().is_empty() {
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
                .map_err(|error| classify(error.kind()))?;
        let policy = client.tunnel_policy().clone();
        let grant = match proof {
            ironrdp_mstsgu::GwSignIn::Http | ironrdp_mstsgu::GwSignIn::Extended => {
                AuthGrant::Separate
            }
        };
        Ok(Connected {
            stream: client,
            address: local,
            policy,
            grant,
        })
    }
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

struct Adapter<P: Provider>(Mutex<Attempt<P>>);

pub(super) fn adapter<P: Provider>(provider: P) -> Arc<dyn Backend> {
    Arc::new(Adapter(Mutex::new(Attempt::Fresh(provider))))
}

impl<P: Provider> Adapter<P> {
    fn take(&self) -> Result<Attempt<P>, Fault> {
        let mut state = self.0.lock().map_err(|_| Fault::Worker)?;
        Ok(std::mem::replace(&mut *state, Attempt::Spent))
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
        let Connected {
            stream,
            address,
            policy,
            grant,
        } = tokio::runtime::Handle::current().block_on(async {
            tokio::select! {
                biased;
                _ = cancelled(&mut cancel) => Err(Fault::Cancelled),
                result = P::connect(provider, &route, input, host, port, &mut decline) => result,
            }
        })?;
        if requested {
            return Err(Fault::ConsentRequired);
        }
        if route.requires_login() && grant != AuthGrant::Separate {
            return Err(Fault::LoginMode);
        }
        // GwClient reports, but does not enforce, these restrictions. Even a
        // present zero value must not be interpreted as permission by default.
        if policy != GwTunnelPolicy::default() {
            return Err(Fault::PolicyUnsupported);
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
