//! The library owns CredSSP, including both directions of the TLS binding.
//! Never substitute a library KDC client for a missing system provider.

#[cfg(test)]
mod d9_package;
#[cfg(test)]
mod gss_tests;

use super::Failure;
use ironrdp_connector::sspi::credssp::{
    ClientMode, ClientState, CredSspClient, CredSspMode, TsRequest,
};
use ironrdp_connector::sspi::generator::{GeneratorState, NetworkRequest};
use ironrdp_connector::sspi::{
    AuthIdentity, Error as SspiError, ErrorKind, SecurityPackageType, Username,
};
use ptsr_model::SecretText;
use ptsr_model::rdp::Nla;
use std::sync::Arc;

#[cfg(windows)]
pub(super) const SYSTEM_KERBEROS: Option<ClientMode> = Some(ClientMode::SystemKerberos);
#[cfg(target_os = "linux")]
pub(super) const SYSTEM_KERBEROS: Option<ClientMode> = Some(ClientMode::SystemGss);
#[cfg(not(any(windows, target_os = "linux")))]
pub(super) const SYSTEM_KERBEROS: Option<ClientMode> = None;

pub(super) fn system_mode_available() -> bool {
    client_mode(Nla::SystemKerberosOnly, SYSTEM_KERBEROS).is_ok()
}

fn client_mode(mode: Nla, system: Option<ClientMode>) -> Result<ClientMode, Failure> {
    match mode {
        Nla::ConfirmNtlm => Err(Failure::Provider),
        Nla::Ntlm => Ok(ClientMode::Ntlm(Default::default())),
        // A loopback-only grant cannot authorize system realm discovery.
        Nla::KerberosOnly { .. } => Err(Failure::ProviderUnavailable),
        Nla::SystemKerberosOnly => match system {
            #[cfg(windows)]
            Some(ClientMode::SystemKerberos) => Ok(ClientMode::SystemKerberos),
            #[cfg(target_os = "linux")]
            Some(ClientMode::SystemGss) => Ok(ClientMode::SystemGss),
            _ => Err(Failure::ProviderUnavailable),
        },
    }
}

/// Result reported by the completed provider context, not by configuration.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Confirmed {
    Unknown,
    Ntlm,
    Kerberos,
}

impl From<Option<SecurityPackageType>> for Confirmed {
    fn from(value: Option<SecurityPackageType>) -> Self {
        match value {
            Some(SecurityPackageType::Ntlm) => Self::Ntlm,
            Some(SecurityPackageType::Kerberos) => Self::Kerberos,
            _ => Self::Unknown,
        }
    }
}

/// Local correlation only. A pending reply keeps its allocation alive even
/// after cancellation, so reconnecting to the same target cannot reuse it.
#[derive(Clone, Default)]
pub(super) struct Attempt(Arc<()>);

pub(super) struct Confirmation {
    origin: Attempt,
    package: Confirmed,
}

impl Attempt {
    fn provider_result(
        self,
        final_message: bool,
        read: impl FnOnce() -> Option<SecurityPackageType>,
    ) -> Result<Confirmation, Failure> {
        if !final_message {
            return Err(Failure::Unconfirmed);
        }
        Ok(self.completed(Confirmed::from(read())))
    }

    pub(super) fn completed(self, package: Confirmed) -> Confirmation {
        Confirmation {
            origin: self,
            package,
        }
    }

    pub(super) fn accept(self, reply: Confirmation) -> Result<Confirmed, Failure> {
        if !Arc::ptr_eq(&self.0, &reply.origin.0) {
            return Err(Failure::Unconfirmed);
        }
        Ok(reply.package)
    }
}

pub(super) type Exchange<'a> = dyn FnMut(NetworkRequest) -> Result<Vec<u8>, Failure> + 'a;

pub(super) enum ProviderStep {
    Message {
        request: TsRequest,
        final_message: bool,
    },
}

/// Opaque provider boundary used by the standard CredSSP flow. Production
/// implementation below; tests provide a scripted implementation that never
/// opens a socket or claims an unearned mechanism.
pub(super) trait Provider {
    /// Acquire any system handle without starting negotiation.
    fn prepare(&mut self) -> Result<(), Failure> {
        Ok(())
    }
    fn initial(&mut self, exchange: &mut Exchange<'_>) -> Result<ProviderStep, Failure>;
    fn server(
        &mut self,
        request: TsRequest,
        exchange: &mut Exchange<'_>,
    ) -> Result<ProviderStep, Failure>;
    /// Consume the context once. Return the original completion, never relabel
    /// a delayed result with the attempt of the caller receiving it.
    fn confirm(self: Box<Self>) -> Result<Confirmation, Failure>;
}

pub(super) trait ProviderFactory {
    fn open(
        &self,
        attempt: Attempt,
        mode: Nla,
        host: &str,
        user: &str,
        secret: SecretText,
        key: Vec<u8>,
    ) -> Result<Box<dyn Provider>, Failure>;
}

/// Production factory. Mode and target validation happen before any context,
/// credential handle or socket is created.
pub(super) struct SspiFactory;

impl ProviderFactory for SspiFactory {
    fn open(
        &self,
        attempt: Attempt,
        mode: Nla,
        host: &str,
        user: &str,
        secret: SecretText,
        key: Vec<u8>,
    ) -> Result<Box<dyn Provider>, Failure> {
        if host.is_empty()
            || host.len() > 253
            || host.chars().any(|c| c.is_control() || c.is_whitespace())
            || user.is_empty()
            || user.len() > 256
            || user.chars().any(char::is_control)
            || secret.expose().len() > 64 * 1024
            || !mode.valid_for(host, user)
        {
            return Err(Failure::Provider);
        }
        let selected = client_mode(mode, SYSTEM_KERBEROS)?;
        #[cfg(target_os = "linux")]
        if matches!(selected, ClientMode::SystemGss) {
            return gss_provider(
                attempt,
                host,
                user,
                secret,
                key,
                ironrdp_connector::sspi::credssp::system_gss::acquire,
            );
        }
        let identity = AuthIdentity {
            username: Username::new(user, None).map_err(|_| Failure::Provider)?,
            password: secret.expose().to_owned().into(),
        };
        let client = CredSspClient::new(
            key,
            identity.into(),
            CredSspMode::WithCredentials,
            selected,
            format!("TERMSRV/{host}"),
        )
        .map_err(creation_failure)?;
        Ok(Box::new(SspiProvider {
            #[cfg(any(target_os = "linux", test))]
            gss: None,
            #[cfg(windows)]
            card_user: None,
            attempt,
            client,
            final_message: false,
        }))
    }
}

#[cfg(any(target_os = "linux", test))]
fn gss_provider(
    attempt: Attempt,
    host: &str,
    user: &str,
    secret: SecretText,
    key: Vec<u8>,
    acquire: ironrdp_connector::sspi::credssp::system_gss::Acquire,
) -> Result<Box<dyn Provider>, Failure> {
    if !Nla::SystemKerberosOnly.valid_for(host, user)
        || user.len() > 256
        || key.is_empty()
        || secret.expose().is_empty()
        || secret.expose().contains('\0')
        || secret.expose().len() > 1024
    {
        return Err(Failure::Provider);
    }
    let identity = AuthIdentity {
        username: Username::new(user, None).map_err(|_| Failure::Provider)?,
        password: secret.expose().to_owned().into(),
    };
    let client = CredSspClient::new(
        key,
        identity.into(),
        CredSspMode::WithCredentials,
        ClientMode::SystemGss,
        format!("TERMSRV/{host}"),
    )
    .map_err(creation_failure)?;
    Ok(Box::new(SspiProvider {
        attempt,
        client,
        final_message: false,
        gss: Some(acquire),
        #[cfg(windows)]
        card_user: None,
    }))
}

#[cfg(windows)]
pub(super) fn card_provider(
    attempt: Attempt,
    host: &str,
    user: &str,
    key: Vec<u8>,
    card: super::CardLogin,
) -> Result<Box<dyn Provider>, Failure> {
    let client =
        CredSspClient::from_windows_card(key, host, user, card).map_err(creation_failure)?;
    Ok(Box::new(SspiProvider {
        attempt,
        client,
        final_message: false,
        #[cfg(test)]
        gss: None,
        card_user: Some(user.to_owned()),
    }))
}

struct SspiProvider {
    #[cfg(any(target_os = "linux", test))]
    gss: Option<ironrdp_connector::sspi::credssp::system_gss::Acquire>,
    #[cfg(windows)]
    card_user: Option<String>,
    attempt: Attempt,
    client: CredSspClient,
    final_message: bool,
}

impl Provider for SspiProvider {
    #[cfg(any(windows, target_os = "linux", test))]
    fn prepare(&mut self) -> Result<(), Failure> {
        #[cfg(any(target_os = "linux", test))]
        if let Some(acquire) = self.gss {
            return self
                .client
                .prepare_gssapi(self.attempt.0.clone(), acquire)
                .map_err(sspi_failure);
        }
        #[cfg(windows)]
        if self.card_user.is_some() {
            return Ok(());
        }
        #[cfg(windows)]
        {
            self.client.prepare_system_provider().map_err(sspi_failure)
        }
        #[cfg(not(windows))]
        {
            Ok(())
        }
    }

    fn initial(&mut self, exchange: &mut Exchange<'_>) -> Result<ProviderStep, Failure> {
        self.server(TsRequest::default(), exchange)
    }

    fn server(
        &mut self,
        request: TsRequest,
        _exchange: &mut Exchange<'_>,
    ) -> Result<ProviderStep, Failure> {
        if self.final_message {
            return Err(Failure::Credssp);
        }
        let mut generator = self.client.process(request);
        let GeneratorState::Completed(result) = generator.start() else {
            return Err(Failure::Unconfirmed);
        };
        let request = match result.map_err(sspi_failure)? {
            ClientState::ReplyNeeded(message) => message,
            ClientState::FinalMessage(message) => {
                self.final_message = true;
                message
            }
        };
        Ok(ProviderStep::Message {
            request,
            final_message: self.final_message,
        })
    }

    fn confirm(self: Box<Self>) -> Result<Confirmation, Failure> {
        #[cfg(any(target_os = "linux", test))]
        if self.gss.is_some() {
            self.client
                .confirm_gssapi(&self.attempt.0)
                .map_err(|_| Failure::Unconfirmed)?;
        }
        #[cfg(windows)]
        if self
            .card_user
            .as_ref()
            .is_some_and(|u| !self.client.card_principal_matches(u))
        {
            return Err(Failure::Unconfirmed);
        }
        // The project accessor reads this exact context, not a second sequence.
        self.attempt.provider_result(self.final_message, || {
            self.client.completed_client_package()
        })
    }
}

fn creation_failure(error: SspiError) -> Failure {
    match error.error_type {
        ErrorKind::NoAuthenticatingAuthority
        | ErrorKind::TargetUnknown
        | ErrorKind::NoTgtReply
        | ErrorKind::MustBeKdc
        | ErrorKind::KdcInvalidRequest => Failure::ProviderUnavailable,
        _ => Failure::Provider,
    }
}

fn sspi_failure(error: SspiError) -> Failure {
    match error.error_type {
        ErrorKind::NoAuthenticatingAuthority
        | ErrorKind::NoTgtReply
        | ErrorKind::MustBeKdc
        | ErrorKind::KdcInvalidRequest
        | ErrorKind::CrossRealmDelegationFailure => Failure::ProviderUnavailable,
        ErrorKind::DowngradeDetected | ErrorKind::PolicyNtlmOnly | ErrorKind::SecurityQosFailed => {
            Failure::Unconfirmed
        }
        ErrorKind::LogonDenied
        | ErrorKind::UnknownCredentials
        | ErrorKind::NoCredentials
        | ErrorKind::InvalidToken
        | ErrorKind::MessageAltered
        | ErrorKind::MutualAuthFailed
        | ErrorKind::OutOfSequence
        | ErrorKind::TimeSkew => Failure::Credssp,
        _ => Failure::Credssp,
    }
}
