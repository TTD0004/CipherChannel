//! CC4. Discord carries a signed manifest in the attachment description.
//! Only the encrypted payload (including its AEAD tag) is in the .bin file.
use super::*;

pub(crate) const PREFIX: &str = "CC4.";
pub(crate) const FILENAME: &str = "cipher.bin";
pub(crate) const MAX_IMAGE: usize = 8 * 1024 * 1024;
pub(crate) const MAX_PACKET: usize = 2 + MAX_BODY_BYTES + MAX_IMAGE;
pub(crate) const MAX_BLOB: usize = MAX_PACKET + 16;
pub(super) const DOMAIN: &[u8] = b"CipherChannel/CC4/image-signature\0";
const NONCE_END: usize = words::HEADER_LEN + 24;
const DESCRIPTOR_END: usize = NONCE_END + 4 + 32;
const MANIFEST: usize = DESCRIPTOR_END + 64;

#[cfg(test)]
mod tests;

pub(crate) fn prepare(
    secrets: &Secrets,
    packet: &[u8],
) -> Result<(PreparedMessage, Vec<u8>), CryptoError> {
    if !(3..=MAX_PACKET).contains(&packet.len()) {
        return Err(CryptoError::Format);
    }
    let header = new_header(secrets, 4, random_id()?)?;
    let mut manifest = words::header_bytes(MessageFormat::Standard, &header)?;
    let (nonce, blob) = seal(secrets, &header, &manifest, packet)?;
    let mut descriptor = (blob.len() as u32).to_be_bytes().to_vec();
    descriptor.extend_from_slice(&Sha256::digest(&blob));
    let signature = SigningKey::from_bytes(&secrets.signing_secret).sign(&frame_signature(
        DOMAIN,
        &manifest,
        &nonce,
        &descriptor,
    ));
    manifest.extend_from_slice(&nonce);
    manifest.extend_from_slice(&descriptor);
    manifest.extend_from_slice(&signature.to_bytes());
    Ok((
        PreparedMessage {
            content: format!("{PREFIX}{}", URL_SAFE_NO_PAD.encode(manifest)),
            logical_message_id: header.logical_message_id,
            discord_request_nonce: random_id()?,
        },
        blob,
    ))
}

pub(super) fn unpack(content: &str) -> Result<Envelope, CryptoError> {
    let encoded = content.strip_prefix(PREFIX).ok_or(CryptoError::Format)?;
    if encoded.len() != (MANIFEST * 4).div_ceil(3) {
        return Err(CryptoError::Format);
    }
    let bytes = decode_canonical(encoded)?;
    if bytes.len() != MANIFEST {
        return Err(CryptoError::Format);
    }
    let format = MessageFormat::Standard;
    let h = &bytes[..words::HEADER_LEN];
    let header = words::parse_header(h, format)?;
    if header.protocol_version != 4 {
        return Err(CryptoError::Version);
    }
    header.validate_ids()?;
    let descriptor = &bytes[NONCE_END..DESCRIPTOR_END];
    if !(19..=MAX_BLOB).contains(&size(descriptor)) {
        return Err(CryptoError::Format);
    }
    Ok(Envelope {
        format,
        header,
        header_bytes: h.to_vec(),
        nonce: bytes[words::HEADER_LEN..NONCE_END].to_vec(),
        ciphertext: descriptor.to_vec(),
        signature: bytes[DESCRIPTOR_END..].to_vec(),
    })
}

fn size(descriptor: &[u8]) -> usize {
    u32::from_be_bytes([descriptor[0], descriptor[1], descriptor[2], descriptor[3]]) as usize
}

pub(crate) fn file_size(manifest: &str) -> Option<usize> {
    unpack(manifest).ok().map(|e| size(&e.ciphertext))
}

fn matches(envelope: &Envelope, blob: &[u8]) -> bool {
    envelope.header.protocol_version == 4
        && blob.len() == size(&envelope.ciphertext)
        && Sha256::digest(blob)[..] == envelope.ciphertext[4..]
}

/// A transport/outbox check only. Reading plaintext always requires VerifiedPost.
pub(crate) fn matches_blob(manifest: &str, blob: &[u8]) -> bool {
    unpack(manifest).is_ok_and(|e| matches(&e, blob))
}

/// A revision handle for the UI. Never give it a file path or a signed CDN URL.
pub(crate) fn identifier(
    secrets: &Secrets,
    post: &VerifiedPost,
) -> Result<Option<String>, CryptoError> {
    let envelope = &post.envelope;
    if envelope.header.protocol_version != 4 {
        return Ok(None);
    }
    let room = secrets.room.as_ref().ok_or(CryptoError::Configuration)?;
    if !room.keys.contains_key(&envelope.header.key_id) {
        return Err(CryptoError::UnknownKey);
    }
    Ok(Some(
        URL_SAFE_NO_PAD.encode(Sha256::digest(&envelope.signature)),
    ))
}

pub(crate) fn open(
    secrets: &Secrets,
    post: &VerifiedPost,
    blob: &[u8],
) -> Result<Zeroizing<Vec<u8>>, CryptoError> {
    if !matches(&post.envelope, blob) {
        return Err(CryptoError::Authentication);
    }
    open_bytes(secrets, &post.envelope, blob)
}
