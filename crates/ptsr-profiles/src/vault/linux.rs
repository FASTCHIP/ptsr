//! Linux Secret Service. No cache, unlock request, session collection or plaintext fallback.
use crate::{Error, Result};
use ring::{
    aead::{AES_256_GCM, Aad, LessSafeKey, NONCE_LEN, Nonce, UnboundKey},
    rand::{SecureRandom, SystemRandom},
};
use secret_service::{EncryptionType, blocking::SecretService};
use std::{collections::HashMap, time::Duration};
use zbus::{address::Transport, blocking::connection::Builder};
use zeroize::Zeroizing;

pub(crate) enum Purpose {
    Metadata,
    Credential,
    EditorDraft,
}

fn key(purpose: Purpose, create: bool) -> Option<LessSafeKey> {
    // Do not probe a fallback bus, remote transport or alternate collection.
    let address: zbus::Address = std::env::var("DBUS_SESSION_BUS_ADDRESS")
        .ok()?
        .parse()
        .ok()?;
    if !matches!(address.transport(), Transport::Unix(_)) {
        return None;
    }
    let bus = Builder::address(address)
        .ok()?
        .method_timeout(Duration::from_secs(5))
        .build()
        .ok()?;
    let (purpose, writer, label) = match purpose {
        Purpose::Metadata => (
            "local-metadata-v1",
            "org.ptsr.LocalMetadata.Writer",
            "PTSR local metadata",
        ),
        Purpose::EditorDraft => (
            "editor-draft-v1",
            "org.ptsr.EditorDraft.Writer",
            "PTSR editor recovery",
        ),
        Purpose::Credential => (
            "credential-v1",
            "org.ptsr.Credential.Writer",
            "PTSR credentials",
        ),
    };
    if create {
        // Serialize first writes on this bus; the connection owns the name until drop.
        bus.request_name(writer).ok()?;
    }
    let service = SecretService::connect_with_existing(EncryptionType::Dh, bus).ok()?;
    let collection = service.get_default_collection().ok()?;
    collection.ensure_unlocked().ok()?;
    match service.get_collection_by_alias("session") {
        Ok(session) if session.collection_path == collection.collection_path => return None,
        Ok(_) | Err(secret_service::Error::NoResult) => (),
        Err(_) => return None,
    }
    let attrs = HashMap::from([("application", "ptsr"), ("purpose", purpose)]);
    let mut items = collection.search_items(attrs.clone()).ok()?;
    if items.is_empty() && create {
        let mut bytes = Zeroizing::new([0u8; 32]);
        SystemRandom::new().fill(bytes.as_mut()).ok()?;
        let created = collection
            .create_item(
                label,
                attrs.clone(),
                bytes.as_ref(),
                false,
                "application/octet-stream",
            )
            .ok()?;
        items = collection.search_items(attrs).ok()?;
        if !matches!(items.as_slice(), [item] if item.item_path == created.item_path) {
            return None;
        }
        let check = Zeroizing::new(created.get_secret().ok()?);
        if check.as_slice() != bytes.as_ref() {
            return None;
        }
    }
    let [item] = items.as_slice() else {
        return None;
    };
    item.ensure_unlocked().ok()?;
    let bytes = Zeroizing::new(item.get_secret().ok()?);
    UnboundKey::new(&AES_256_GCM, &bytes)
        .ok()
        .map(LessSafeKey::new)
}

pub(crate) fn seal(purpose: Purpose, binding: &[u8], bytes: Zeroizing<Vec<u8>>) -> Result<Vec<u8>> {
    seal_with(&writer(purpose)?, binding, bytes)
}

pub(super) struct Writer(LessSafeKey);

pub(super) fn writer(purpose: Purpose) -> Result<Writer> {
    key(purpose, true)
        .map(Writer)
        .ok_or(Error::VaultUnavailable)
}

pub(super) fn seal_with(
    Writer(key): &Writer,
    binding: &[u8],
    mut bytes: Zeroizing<Vec<u8>>,
) -> Result<Vec<u8>> {
    let mut nonce = [0; NONCE_LEN];
    SystemRandom::new()
        .fill(&mut nonce)
        .map_err(|_| Error::VaultUnavailable)?;
    let tag = key
        .seal_in_place_separate_tag(
            Nonce::assume_unique_for_key(nonce),
            Aad::from(binding),
            &mut bytes,
        )
        .map_err(|_| Error::VaultUnavailable)?;
    let mut output = Vec::with_capacity(NONCE_LEN + bytes.len() + tag.as_ref().len());
    output.extend_from_slice(&nonce);
    output.extend_from_slice(&bytes);
    output.extend_from_slice(tag.as_ref());
    Ok(output)
}

pub(crate) fn open(purpose: Purpose, binding: &[u8], input: &[u8]) -> Result<Zeroizing<Vec<u8>>> {
    let (nonce, ciphertext) = input
        .split_first_chunk::<NONCE_LEN>()
        .filter(|(_, b)| b.len() >= AES_256_GCM.tag_len())
        .ok_or(Error::CredentialLocked)?;
    let key = key(purpose, false).ok_or(Error::VaultUnavailable)?;
    let mut bytes = Zeroizing::new(ciphertext.to_vec());
    let len = key
        .open_in_place(
            Nonce::assume_unique_for_key(*nonce),
            Aad::from(binding),
            &mut bytes,
        )
        .map_err(|_| Error::CredentialLocked)?
        .len();
    bytes.truncate(len);
    Ok(bytes)
}
