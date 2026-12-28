//! A frozen route. The target NLA identity/password never enters this factory.
use super::*;

pub(in crate::rdp::gateway) fn system_http(
    profile: &ProfileMeta,
    route: Gateway,
    stop: watch::Receiver<bool>,
    gate: Option<Arc<std::sync::atomic::AtomicBool>>,
) -> Arc<dyn Backend> {
    scoped_adapter(
        SystemHttp {
            route,
            host: profile.host.clone(),
            port: profile.port,
            stop,
        },
        gate,
    )
}

struct SystemHttp {
    route: Gateway,
    host: String,
    port: u16,
    stop: watch::Receiver<bool>,
}

fn stopped(stop: &watch::Receiver<bool>) -> bool {
    stop.has_changed().is_err() || *stop.borrow()
}

impl Provider for SystemHttp {
    type Verified = (Self, GwVerifiedGateway);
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
        if stopped(&self.stop) {
            return Err(Fault::Cancelled);
        }
        if !self.route.system_http()
            || !self.route.is_complete()
            || self.route.parts() != Some((host, port, pin))
        {
            return Err(Fault::RouteChanged);
        }
        let (evidence, verified) = Iron.verify(host, port, pin).await?;
        if stopped(&self.stop) {
            return Err(Fault::Cancelled);
        }
        Ok((evidence, (self, verified)))
    }

    async fn connect(
        (bound, verified): Self::Verified,
        route: &Gateway,
        input: Option<SecretText>,
        host: &str,
        port: u16,
        cancel: watch::Receiver<bool>,
        consent: &mut GwConsentCallback<'_>,
    ) -> Result<Connected<GwClient>, Fault> {
        if bound.route != *route || bound.host != host || bound.port != port || !route.system_http()
        {
            return Err(Fault::RouteChanged);
        }
        let input = input.ok_or(Fault::LoginDeclined)?;
        validate_gateway_input(&input)?;
        if input.expose().contains('\0') {
            return Err(Fault::LoginMode);
        }
        let (gateway, gateway_port, _) = route.parts().ok_or(Fault::InvalidRoute)?;
        let target = GwConnectTarget {
            gw_endpoint: format!("{gateway}:{gateway_port}"),
            gw_user: route.identity().to_owned(),
            gw_pass: String::new(),
            smart_card: None,
            server: host.to_owned(),
        };
        let deadline = Instant::now() + Duration::from_secs(20);
        let pane = bound.stop.clone();
        let channel = cancel.clone();
        let live = move || !stopped(&pane) && !stopped(&channel) && Instant::now() < deadline;
        let result = GwClient::connect_pinned_kerberos(
            verified,
            target,
            port,
            input.expose(),
            live,
            consent,
        )
        .await;
        drop(input);
        if stopped(&bound.stop) || stopped(&cancel) {
            return Err(Fault::Cancelled);
        }
        if Instant::now() >= deadline {
            return Err(Fault::Timeout);
        }
        let (stream, address, proof) = result.map_err(|error| match error.kind() {
            GwErrorKind::SignInUnconfirmed => Fault::KerberosUnconfirmed,
            kind => phase(kind, &error.to_string()),
        })?;
        if !matches!(proof, ironrdp_mstsgu::GwSignIn::KerberosPair)
            || stream.session_authentication() != ironrdp_mstsgu::GwSessionAuthentication::Http
        {
            return Err(Fault::KerberosUnconfirmed);
        }
        Ok(Connected {
            policy: stream.tunnel_policy().clone(),
            stream,
            address,
            grant: AuthGrant::Separate,
        })
    }
}
