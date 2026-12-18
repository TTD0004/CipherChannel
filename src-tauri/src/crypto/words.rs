//! CC2 uses whole dictionary words for bytes of an authenticated packet.
//! No mnemonic, generated key or passphrase is transmitted here.
use super::{
    decode_canonical, vocabulary, CryptoError, Envelope, Header, MessageFormat, MAX_CONTENT,
};
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};

pub(super) const HEADER_LEN: usize = 98;
const NONCE_LEN: usize = 24;
const SIGNATURE_LEN: usize = 64;
const TAG_LEN: usize = 16;
const OVERHEAD: usize = NONCE_LEN + TAG_LEN + SIGNATURE_LEN + HEADER_LEN;

#[cfg(test)]
mod tests;

struct Dictionary {
    format: MessageFormat,
    tag: u8,
    prefix: &'static str,
    words: &'static [&'static str; 256],
}

const DICTIONARIES: [Dictionary; 2] = [
    Dictionary {
        format: MessageFormat::Japanese,
        tag: 1,
        prefix: "ことのは ",
        words: &vocabulary::JAPANESE,
    },
    Dictionary {
        format: MessageFormat::English,
        tag: 2,
        prefix: "cipher words ",
        words: &vocabulary::ENGLISH,
    },
];

fn dictionary(format: MessageFormat) -> Result<&'static Dictionary, CryptoError> {
    DICTIONARIES
        .iter()
        .find(|d| d.format == format)
        .ok_or(CryptoError::Format)
}

// CC2 header bytes are used verbatim for AAD and signature verification.
// Its fixed layout avoids spelling out CC1's JSON and base64 as hundreds of extra words.
pub(super) fn header_bytes(format: MessageFormat, header: &Header) -> Result<Vec<u8>, CryptoError> {
    let mut bytes = Vec::with_capacity(HEADER_LEN);
    bytes.push(header.protocol_version);
    bytes.push(format_tag(format)?);
    bytes.extend(decode_canonical(&header.room_id)?);
    bytes.extend(decode_canonical(&header.key_id)?);
    for id in [&header.channel_id, &header.sender_bot_id] {
        bytes.extend(
            id.parse::<u64>()
                .map_err(|_| CryptoError::Format)?
                .to_be_bytes(),
        );
    }
    bytes.extend(decode_canonical(&header.signing_key_id)?);
    bytes.extend(decode_canonical(&header.logical_message_id)?);
    if bytes.len() != HEADER_LEN {
        return Err(CryptoError::Format);
    }
    Ok(bytes)
}

fn format_tag(format: MessageFormat) -> Result<u8, CryptoError> {
    match format {
        MessageFormat::Standard => Ok(0),
        _ => Ok(dictionary(format)?.tag),
    }
}

pub(super) fn encode(
    format: MessageFormat,
    header: &[u8],
    nonce: &[u8; NONCE_LEN],
    ciphertext: &[u8],
    signature: &[u8; SIGNATURE_LEN],
) -> Result<String, CryptoError> {
    let dict = dictionary(format)?;
    let mut content = dict.prefix.trim_end().to_owned();
    // Random nonce first, fixed-size header last. No untrusted length fields.
    for bytes in [nonce.as_slice(), ciphertext, signature.as_slice(), header] {
        for &byte in bytes {
            content.push(' ');
            content.push_str(dict.words[usize::from(byte)]);
        }
    }
    Ok(content)
}

pub(super) fn decode(content: &str) -> Result<Envelope, CryptoError> {
    let (dict, payload) = DICTIONARIES
        .iter()
        .find_map(|d| content.strip_prefix(d.prefix).map(|rest| (d, rest)))
        .ok_or(CryptoError::Format)?;
    // Both alphabets are BMP only and use at most 3 UTF-8 bytes per character.
    if content.len() > MAX_CONTENT * 3 || content.chars().count() > MAX_CONTENT {
        return Err(CryptoError::Format);
    }
    // split(' ') rejects doubled/trailing spaces and every other separator.
    let mut bytes = payload
        .split(' ')
        .map(|word| {
            dict.words
                .binary_search(&word)
                .map(|index| index as u8)
                .map_err(|_| CryptoError::Format)
        })
        .collect::<Result<Vec<_>, _>>()?;
    if bytes.len() >= HEADER_LEN && bytes[bytes.len() - HEADER_LEN] == 3 {
        return super::multipart::unpack(dict.format, bytes);
    }
    if bytes.len() <= OVERHEAD {
        return Err(CryptoError::Format);
    }
    let h = bytes.split_off(bytes.len() - HEADER_LEN);
    let signature = bytes.split_off(bytes.len() - SIGNATURE_LEN);
    let ciphertext = bytes.split_off(NONCE_LEN);
    let header = parse_header(&h, dict.format)?;
    header.validate(dict.format)?;
    Ok(Envelope {
        format: dict.format,
        header,
        header_bytes: h,
        nonce: bytes,
        ciphertext,
        signature,
    })
}

pub(super) fn parse_header(h: &[u8], format: MessageFormat) -> Result<Header, CryptoError> {
    if h.len() != HEADER_LEN || h[1] != format_tag(format)? {
        return Err(CryptoError::Format);
    }
    let id = |part: &[u8]| -> Result<String, CryptoError> {
        Ok(u64::from_be_bytes(part.try_into().map_err(|_| CryptoError::Format)?).to_string())
    };
    let header = Header {
        protocol_version: h[0],
        room_id: URL_SAFE_NO_PAD.encode(&h[2..18]),
        key_id: URL_SAFE_NO_PAD.encode(&h[18..34]),
        channel_id: id(&h[34..42])?,
        sender_bot_id: id(&h[42..50])?,
        signing_key_id: URL_SAFE_NO_PAD.encode(&h[50..82]),
        logical_message_id: URL_SAFE_NO_PAD.encode(&h[82..98]),
    };
    Ok(header)
}
