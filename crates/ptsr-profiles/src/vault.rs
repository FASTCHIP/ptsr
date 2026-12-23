#[cfg(target_os = "linux")]
pub(crate) mod linux;
use serde::{Deserialize, Serialize};
#[cfg(any(windows, target_os = "linux"))]
use zeroize::Zeroizing;

use crate::{Error, Result};

const MAX_PASSWORD: usize = 65_536;
const MAX_ATTESTATION: usize = 4096;
#[cfg(any(windows, target_os = "linux"))]
const ATTESTATION_MARKER: &[u8] = b"ptsr:verified-credential:v2";

#[cfg(all(test, windows))]
thread_local! {
    static PASSWORD_OPENS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

fn valid_password(value: &str) -> bool {
    !value.is_empty() && value.len() <= MAX_PASSWORD && !value.contains('\0')
}

/// Private, versioned ciphertext. Never implement Debug for this type.
#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Credential {
    version: u8,
    #[cfg_attr(target_os = "linux", serde(rename = "secret_service"))]
    #[cfg_attr(not(target_os = "linux"), serde(rename = "dpapi"))]
    blob: Vec<u8>,
    attestation: Vec<u8>,
}

impl Credential {
    pub(crate) fn seal(value: &str, binding: &[u8]) -> Result<Self> {
        if !valid_password(value) {
            return Err(Error::InvalidInput("password"));
        }
        #[cfg(target_os = "linux")]
        {
            // The marker must never be sealed with a replacement key. Both reads
            // below independently check that the service still opens this record.
            let writer = linux::writer(linux::Purpose::Credential)?;
            let blob =
                linux::seal_with(&writer, binding, Zeroizing::new(value.as_bytes().to_vec()))?;
            let mut envelope = Self {
                version: 3,
                blob,
                attestation: Vec::new(),
            };
            if !envelope.use_for(binding, |opened| opened == value)? {
                return Err(Error::VaultUnavailable);
            }
            envelope.attestation = linux::seal_with(
                &writer,
                &envelope.attestation_entropy(binding),
                Zeroizing::new(ATTESTATION_MARKER.to_vec()),
            )?;
            envelope.verify(binding)?;
            Ok(envelope)
        }
        #[cfg(windows)]
        {
            let dpapi = windows_dpapi::encrypt_data(
                value.as_bytes(),
                windows_dpapi::Scope::User,
                Some(binding),
            )
            .map_err(|_| Error::VaultUnavailable)?;
            let mut envelope = Self {
                version: 2,
                blob: dpapi,
                attestation: Vec::new(),
            };
            // Attest only blobs that were actually unlockable when created.
            if !envelope.use_for(binding, |opened| opened == value)? {
                return Err(Error::VaultUnavailable);
            }
            envelope.attestation = windows_dpapi::encrypt_data(
                ATTESTATION_MARKER,
                windows_dpapi::Scope::User,
                Some(&envelope.attestation_entropy(binding)),
            )
            .map_err(|_| Error::VaultUnavailable)?;
            envelope.verify(binding)?;
            Ok(envelope)
        }
        #[cfg(not(any(windows, target_os = "linux")))]
        {
            let _ = binding;
            Err(Error::VaultUnavailable)
        }
    }

    fn validate_blob(&self) -> Result<()> {
        let expected = if cfg!(target_os = "linux") { 3 } else { 2 };
        if self.version != expected || self.blob.is_empty() || self.blob.len() > MAX_PASSWORD + 4096
        {
            return Err(Error::InvalidStore);
        }
        Ok(())
    }

    #[cfg(any(windows, target_os = "linux"))]
    fn attestation_entropy(&self, binding: &[u8]) -> Vec<u8> {
        // Authenticated context binds the fixed marker to these exact bytes.
        // This distinct entropy domain cannot collide with the password's JSON tuple.
        #[cfg(windows)]
        let mut entropy = b"ptsr.credential.attestation.v2\0".to_vec();
        #[cfg(target_os = "linux")]
        let mut entropy = b"ptsr.credential.attestation.v3\0".to_vec();
        entropy.extend_from_slice(&(binding.len() as u64).to_le_bytes());
        entropy.extend_from_slice(binding);
        entropy.extend_from_slice(&self.blob);
        entropy
    }

    /// Validate the ciphertext and destination without opening the password.
    pub(crate) fn verify(&self, binding: &[u8]) -> Result<()> {
        self.validate_blob()?;
        if self.attestation.is_empty() || self.attestation.len() > MAX_ATTESTATION {
            return Err(Error::InvalidStore);
        }
        #[cfg(any(windows, target_os = "linux"))]
        {
            #[cfg(target_os = "linux")]
            let marker = linux::open(
                linux::Purpose::Credential,
                &self.attestation_entropy(binding),
                &self.attestation,
            )?;
            #[cfg(windows)]
            let marker = Zeroizing::new(
                windows_dpapi::decrypt_data(
                    &self.attestation,
                    windows_dpapi::Scope::User,
                    Some(&self.attestation_entropy(binding)),
                )
                .map_err(|_| Error::CredentialLocked)?,
            );
            if marker.as_slice() != ATTESTATION_MARKER {
                return Err(Error::CredentialLocked);
            }
            Ok(())
        }
        #[cfg(not(any(windows, target_os = "linux")))]
        {
            let _ = binding;
            Err(Error::VaultUnavailable)
        }
    }

    pub(crate) fn use_for<T>(&self, binding: &[u8], callback: impl FnOnce(&str) -> T) -> Result<T> {
        self.validate_blob()?;
        #[cfg(any(windows, target_os = "linux"))]
        {
            #[cfg(target_os = "linux")]
            let bytes = linux::open(linux::Purpose::Credential, binding, &self.blob)?;
            #[cfg(all(test, windows))]
            PASSWORD_OPENS.with(|count| count.set(count.get() + 1));
            #[cfg(windows)]
            let bytes = Zeroizing::new(
                windows_dpapi::decrypt_data(&self.blob, windows_dpapi::Scope::User, Some(binding))
                    .map_err(|_| Error::CredentialLocked)?,
            );
            let plaintext = std::str::from_utf8(&bytes).map_err(|_| Error::InvalidStore)?;
            if !valid_password(plaintext) {
                return Err(Error::InvalidStore);
            }
            Ok(callback(plaintext))
        }
        #[cfg(not(any(windows, target_os = "linux")))]
        {
            let _ = (binding, callback);
            Err(Error::VaultUnavailable)
        }
    }

    pub(crate) fn copy_for(&self, source: &[u8], destination: &[u8]) -> Result<Self> {
        self.use_for(source, |value| Self::seal(value, destination))?
    }
}

#[cfg(all(test, windows))]
mod tests;
