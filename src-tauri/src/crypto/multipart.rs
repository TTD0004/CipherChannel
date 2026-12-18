//! CC3 encrypts the complete UTF-8 message ONCE. The nonce is carried on each
//! post for reassembly, never reused to encrypt other data. Every slice is signed
//! independently, including its position. Only a complete set reaches the AEAD.
use super::{
    encrypt_message_as, frame_signature, new_header, open_body, random_id, seal, words,
    CryptoError, Envelope, MessageFormat, PreparedMessage, VerifiedMessage, MAX_CONTENT,
};
use crate::secrets::Secrets;
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use ed25519_dalek::{Signer, SigningKey};
use std::collections::BTreeMap;

#[cfg(test)]
mod tests;

pub const MAX_BODY_BYTES: usize = 16_384;
pub(super) const DOMAIN: &[u8] = b"CipherChannel/CC3/part-signature\0";
const TAG: usize = 16;
const NONCE: usize = 24;
const SIGNATURE: usize = 64;
const HEADER: usize = 1 + words::HEADER_LEN; // count followed by the common binary header
const OVERHEAD: usize = NONCE + 1 + SIGNATURE + HEADER; // index precedes the ciphertext slice

// The CC1 header length varies with the decimal Discord IDs. Use the real
// serializer and a fixed-width placeholder, without consuming random bytes.
pub(crate) fn standard_limit(secrets: &Secrets) -> Option<usize> {
    let header = new_header(secrets, 1, URL_SAFE_NO_PAD.encode([0; 16])).ok()?;
    let header_length = serde_json::to_vec(&header).ok()?.len();
    // "CC1.", three separators, encoded nonce and signature.
    let fixed = 4 + 3 + 32 + 86 + (header_length * 4).div_ceil(3);
    (MAX_CONTENT.checked_sub(fixed)? * 3 / 4).checked_sub(TAG)
}

fn capacity(format: MessageFormat) -> usize {
    let packet = match format {
        MessageFormat::Standard => (MAX_CONTENT - 4) * 3 / 4,
        MessageFormat::Japanese => (MAX_CONTENT - 4) / 3,
        MessageFormat::English => (MAX_CONTENT - 12) / 4,
    };
    packet - OVERHEAD
}

fn count_for(bytes: usize, format: MessageFormat) -> usize {
    bytes.div_ceil(capacity(format)).max(2)
}

/// Prepare and bound every post before the first one can be persisted or sent.
pub(crate) fn prepare_posts(
    secrets: &Secrets,
    plaintext: &str,
    format: MessageFormat,
) -> Result<Vec<PreparedMessage>, CryptoError> {
    if plaintext.len() > MAX_BODY_BYTES {
        return Err(CryptoError::BodyTooLong);
    }
    if plaintext.trim().is_empty() {
        return Err(CryptoError::Empty);
    }
    let limit = match format {
        MessageFormat::Standard => standard_limit(secrets).ok_or(CryptoError::Configuration)?,
        MessageFormat::Japanese => 463,
        MessageFormat::English => 295,
    };
    if plaintext.len() <= limit {
        return Ok(vec![encrypt_message_as(secrets, plaintext, format)?]);
    }
    let count = count_for(plaintext.len() + TAG, format);
    let header = new_header(secrets, 3, random_id()?)?;
    let mut aad = Vec::with_capacity(HEADER);
    aad.push(u8::try_from(count).map_err(|_| CryptoError::BodyTooLong)?);
    aad.extend(words::header_bytes(format, &header)?);
    let (nonce, ciphertext) = seal(secrets, &header, &aad, plaintext)?;
    let signer = SigningKey::from_bytes(&secrets.signing_secret);
    // Balanced chunks avoid a nearly empty final post. UTF-8 is decoded only
    // after reassembly, so a boundary can fall anywhere in the ciphertext.
    let width = ciphertext.len().div_ceil(count);
    let mut posts = Vec::with_capacity(count);
    for (index, slice) in ciphertext.chunks(width).enumerate() {
        let mut part = Vec::with_capacity(1 + slice.len());
        part.push(index as u8);
        part.extend_from_slice(slice);
        let signature = signer
            .sign(&frame_signature(DOMAIN, &aad, &nonce, &part))
            .to_bytes();
        let content = match format {
            MessageFormat::Standard => {
                let bytes = [nonce.as_slice(), &part, &signature, &aad].concat();
                format!("CC3.{}", URL_SAFE_NO_PAD.encode(bytes))
            }
            _ => words::encode(format, &aad, &nonce, &part, &signature)?,
        };
        if content.chars().count() > MAX_CONTENT {
            return Err(CryptoError::TooLong);
        }
        posts.push(PreparedMessage {
            content,
            logical_message_id: header.logical_message_id.clone(),
            discord_request_nonce: random_id()?,
        });
    }
    if posts.len() != count {
        return Err(CryptoError::Format);
    }
    Ok(posts)
}

pub(super) fn unpack(format: MessageFormat, mut bytes: Vec<u8>) -> Result<Envelope, CryptoError> {
    if bytes.len() <= OVERHEAD || bytes.len() > OVERHEAD + capacity(format) {
        return Err(CryptoError::Format);
    }
    let header_bytes = bytes.split_off(bytes.len() - HEADER);
    let signature = bytes.split_off(bytes.len() - SIGNATURE);
    let ciphertext = bytes.split_off(NONCE);
    let total = usize::from(header_bytes[0]);
    if !(2..=count_for(MAX_BODY_BYTES + TAG, format)).contains(&total)
        || usize::from(ciphertext[0]) >= total
    {
        return Err(CryptoError::Format);
    }
    let header = words::parse_header(&header_bytes[1..], format)?;
    if header.protocol_version != 3 {
        return Err(CryptoError::Version);
    }
    header.validate_ids()?;
    Ok(Envelope {
        format,
        header,
        header_bytes,
        nonce: bytes,
        ciphertext,
        signature,
    })
}

// Construction is restricted to the signature and identity verifier in crypto.rs.
pub(crate) struct VerifiedPost {
    pub(super) envelope: Envelope,
    pub(crate) display_name: String,
}

impl VerifiedPost {
    pub(crate) fn logical_id(&self) -> &str {
        &self.envelope.header.logical_message_id
    }
    fn position(&self) -> (u8, u8) {
        if self.envelope.header.protocol_version == 3 {
            (self.envelope.ciphertext[0], self.envelope.header_bytes[0])
        } else {
            (0, 1)
        }
    }
}

pub(crate) struct Assembly {
    parts: BTreeMap<u8, VerifiedPost>,
    count: u8,
}

impl Assembly {
    pub(crate) fn new(post: VerifiedPost) -> Self {
        let (index, count) = post.position();
        Self {
            parts: BTreeMap::from([(index, post)]),
            count,
        }
    }

    pub(crate) fn progress(&self) -> (usize, usize) {
        (self.parts.len(), self.count.into())
    }
    pub(crate) fn image_id(&self, secrets: &Secrets) -> Result<Option<String>, CryptoError> {
        match self.parts.get(&0) {
            Some(post) => super::photo::identifier(secrets, post),
            None => Ok(None),
        }
    }
    pub(crate) fn needs_earlier_parts(&self) -> bool {
        !self.parts.contains_key(&0)
    }

    pub(crate) fn insert(&mut self, post: VerifiedPost) -> Result<(), CryptoError> {
        let (index, _) = post.position();
        let first = &self
            .parts
            .first_key_value()
            .ok_or(CryptoError::Incomplete)?
            .1
            .envelope;
        let incoming = &post.envelope;
        if incoming.format != first.format
            || incoming.header_bytes != first.header_bytes
            || incoming.nonce != first.nonce
        {
            return Err(CryptoError::Conflict);
        }
        if let Some(old) = self.parts.get(&index) {
            return if old.envelope == post.envelope {
                Ok(())
            } else {
                Err(CryptoError::Conflict)
            };
        }
        self.parts.insert(index, post);
        Ok(())
    }

    pub(crate) fn finish(self, secrets: &Secrets) -> Result<VerifiedMessage, CryptoError> {
        if self.parts.len() != usize::from(self.count) {
            return Err(CryptoError::Incomplete);
        }
        // Each verified position is in [0,count) and occurs at most once.
        let first = self.parts.get(&0).ok_or(CryptoError::Incomplete)?;
        let plaintext = if self.count == 1 {
            open_body(secrets, &first.envelope, &first.envelope.ciphertext)?
        } else {
            let count = usize::from(self.count);
            let length: usize = self
                .parts
                .values()
                .map(|p| p.envelope.ciphertext.len() - 1)
                .sum();
            if !(TAG + 1..=MAX_BODY_BYTES + TAG).contains(&length)
                || count_for(length, first.envelope.format) != count
            {
                return Err(CryptoError::Format);
            }
            let width = length.div_ceil(count);
            let mut ciphertext = Vec::with_capacity(length);
            for part in self.parts.values() {
                let slice = &part.envelope.ciphertext[1..];
                if slice.len() != width.min(length - ciphertext.len()) {
                    return Err(CryptoError::Format);
                }
                ciphertext.extend_from_slice(slice);
            }
            open_body(secrets, &first.envelope, &ciphertext)?
        };
        Ok(VerifiedMessage {
            header: first.envelope.header.clone(),
            plaintext,
            display_name: first.display_name.clone(),
        })
    }
}
