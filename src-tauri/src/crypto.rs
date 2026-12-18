//! CC1–CC4 share encryption and trust checks with a separate signature domain per version.
mod multipart;
pub(crate) mod photo;
mod vocabulary;
mod words;
pub use multipart::MAX_BODY_BYTES;
pub(crate) use multipart::{prepare_posts, standard_limit, Assembly, VerifiedPost};

use crate::secrets::Secrets;
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use chacha20poly1305::{
    aead::{Aead, Payload},
    KeyInit, XChaCha20Poly1305, XNonce,
};
use ed25519_dalek::{Signature, Signer, SigningKey, VerifyingKey};
use rand::{rngs::OsRng, RngCore};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use zeroize::Zeroizing;

pub const MAX_CONTENT: usize = 2000;
const DOMAIN: &[u8] = b"CipherChannel/CC1/message-signature\0";
const WORDS_DOMAIN: &[u8] = b"CipherChannel/CC2/message-signature\0";

#[derive(Clone, Copy, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum MessageFormat {
    #[default]
    Standard,
    Japanese,
    English,
}

impl MessageFormat {
    fn version(self) -> u8 {
        match self {
            Self::Standard => 1,
            Self::Japanese | Self::English => 2,
        }
    }

    fn signature_domain(self) -> &'static [u8] {
        match self {
            Self::Standard => DOMAIN,
            Self::Japanese | Self::English => WORDS_DOMAIN,
        }
    }
}

// Keep the exact authenticated bytes, even for non-minified CC1 JSON.
#[derive(PartialEq, Eq)]
struct Envelope {
    format: MessageFormat,
    header: Header,
    header_bytes: Vec<u8>,
    nonce: Vec<u8>,
    ciphertext: Vec<u8>,
    signature: Vec<u8>,
}

/// A public word prefix alone must not cause ordinary text to be stored or posted.
pub(crate) fn is_binary_envelope(content: &str) -> bool {
    decode_binary(content).is_ok()
}

/// Bind the durable outbox row to the exact authenticated part metadata.
/// The sender creates all new packets locally. This also rejects incomplete
/// or mismatched batches when a previous send is resumed from disk.
pub(crate) fn matches_outbox(
    content: &str,
    logical_id: &str,
    channel: &str,
    author: &str,
    index: u8,
    total: u8,
) -> bool {
    if content.starts_with("CC1.") {
        return (index, total) == (0, 1);
    }
    decode_binary(content).is_ok_and(|e| {
        let version = e.header.protocol_version;
        if version != 3 && version != 4 {
            return (index, total) == (0, 1);
        }
        e.header.logical_message_id == logical_id
            && e.header.channel_id == channel
            && e.header.sender_bot_id == author
            && if version == 4 {
                (index, total) == (0, 1)
            } else {
                e.ciphertext[0] == index && e.header_bytes[0] == total
            }
    })
}

fn decode_binary(content: &str) -> Result<Envelope, CryptoError> {
    if content.starts_with(photo::PREFIX) {
        photo::unpack(content)
    } else if let Some(payload) = content.strip_prefix("CC3.") {
        if content.len() > MAX_CONTENT {
            return Err(CryptoError::Format);
        }
        multipart::unpack(MessageFormat::Standard, decode_canonical(payload)?)
    } else {
        words::decode(content)
    }
}

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum CryptoError {
    #[error("暗号文の形式または長さが不正です")]
    Format,
    #[error("未対応のプロトコルです")]
    Version,
    #[error("投稿は暗号化後に2,000文字を超えます。本文を短くしてください")]
    TooLong,
    #[error("本文はUTF-8で16,384バイトまでです。短くしてください")]
    BodyTooLong,
    #[error("分割メッセージの一部が不足しています")]
    Incomplete,
    #[error("分割メッセージの内容が競合しています")]
    Conflict,
    #[error("空のメッセージは送信できません")]
    Empty,
    #[error("画像を開くには暗号化された添付ファイルが必要です")]
    Attachment,
    #[error("ルームまたはチャンネルが一致しません")]
    WrongRoom,
    #[error("Discord投稿者と署名者が一致しません")]
    WrongAuthor,
    #[error("送信者の公開プロフィールが信頼登録されていません")]
    Untrusted,
    #[error("署名が正しくありません")]
    Signature,
    #[error("この世代のルーム鍵がありません")]
    UnknownKey,
    #[error("暗号文を認証・復号できません")]
    Authentication,
    #[error("プロフィールまたはルームの設定が必要です")]
    Configuration,
    #[error("安全な乱数を生成できません")]
    Random,
    #[error("公開プロフィールが不正です")]
    Profile,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct PublicProfile {
    pub bot_id: String,
    pub display_name: String,
    pub public_key: String,
    pub fingerprint: String,
    pub signing_key_id: String,
}
impl PublicProfile {
    pub fn from_secret(
        bot_id: &str,
        display_name: &str,
        secret: &[u8; 32],
    ) -> Result<Self, CryptoError> {
        let public = SigningKey::from_bytes(secret).verifying_key().to_bytes();
        let digest = Sha256::digest(public);
        let profile = Self {
            bot_id: bot_id.to_owned(),
            display_name: display_name.to_owned(),
            public_key: URL_SAFE_NO_PAD.encode(public),
            fingerprint: digest
                .iter()
                .map(|b| format!("{b:02X}"))
                .collect::<Vec<_>>()
                .join(":"),
            signing_key_id: URL_SAFE_NO_PAD.encode(digest),
        };
        profile.validate()?;
        Ok(profile)
    }
    pub fn validate(&self) -> Result<VerifyingKey, CryptoError> {
        if !valid_snowflake(&self.bot_id)
            || self.display_name.trim().is_empty()
            || self.display_name.chars().count() > 80
            || self.display_name.chars().any(char::is_control)
        {
            return Err(CryptoError::Profile);
        }
        let public: [u8; 32] = decode_canonical(&self.public_key)?
            .try_into()
            .map_err(|_| CryptoError::Profile)?;
        let key = VerifyingKey::from_bytes(&public).map_err(|_| CryptoError::Profile)?;
        if key.is_weak() {
            return Err(CryptoError::Profile);
        }
        let digest = Sha256::digest(public);
        let fingerprint = digest
            .iter()
            .map(|b| format!("{b:02X}"))
            .collect::<Vec<_>>()
            .join(":");
        if self.fingerprint != fingerprint || self.signing_key_id != URL_SAFE_NO_PAD.encode(digest)
        {
            return Err(CryptoError::Profile);
        }
        Ok(key)
    }
}
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Header {
    pub protocol_version: u8,
    pub room_id: String,
    pub key_id: String,
    pub channel_id: String,
    pub sender_bot_id: String,
    pub signing_key_id: String,
    pub logical_message_id: String,
}
impl Header {
    fn validate(&self, format: MessageFormat) -> Result<(), CryptoError> {
        if self.protocol_version != format.version() {
            return Err(CryptoError::Version);
        }
        self.validate_ids()
    }
    fn validate_ids(&self) -> Result<(), CryptoError> {
        if !valid_id(&self.room_id, 16)
            || !valid_id(&self.key_id, 16)
            || !valid_id(&self.logical_message_id, 16)
            || !valid_id(&self.signing_key_id, 32)
            || !valid_snowflake(&self.channel_id)
            || !valid_snowflake(&self.sender_bot_id)
        {
            return Err(CryptoError::Format);
        }
        Ok(())
    }
}
#[derive(Clone)]
pub struct PreparedMessage {
    pub content: String,
    pub logical_message_id: String,
    pub discord_request_nonce: String,
}
pub struct VerifiedMessage {
    pub header: Header,
    pub plaintext: String,
    pub display_name: String,
}
pub fn random_bytes<const N: usize>() -> Result<[u8; N], CryptoError> {
    let mut bytes = [0; N];
    OsRng
        .try_fill_bytes(&mut bytes)
        .map_err(|_| CryptoError::Random)?;
    Ok(bytes)
}
pub fn random_id() -> Result<String, CryptoError> {
    Ok(URL_SAFE_NO_PAD.encode(random_bytes::<16>()?))
}
pub fn valid_snowflake(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 20
        && !id.starts_with('0')
        && id.bytes().all(|b| b.is_ascii_digit())
        && id.parse::<u64>().is_ok()
}
pub fn valid_id(id: &str, bytes: usize) -> bool {
    decode_canonical(id).is_ok_and(|v| v.len() == bytes)
}
fn decode_canonical(text: &str) -> Result<Vec<u8>, CryptoError> {
    let bytes = URL_SAFE_NO_PAD
        .decode(text)
        .map_err(|_| CryptoError::Format)?;
    if URL_SAFE_NO_PAD.encode(&bytes) != text {
        return Err(CryptoError::Format);
    }
    Ok(bytes)
}
fn signed_bytes(format: MessageFormat, header: &[u8], nonce: &[u8], ciphertext: &[u8]) -> Vec<u8> {
    frame_signature(format.signature_domain(), header, nonce, ciphertext)
}

fn frame_signature(domain: &[u8], header: &[u8], nonce: &[u8], ciphertext: &[u8]) -> Vec<u8> {
    let mut data =
        Vec::with_capacity(domain.len() + header.len() + nonce.len() + ciphertext.len() + 12);
    data.extend_from_slice(domain);
    for part in [header, nonce, ciphertext] {
        data.extend_from_slice(&(part.len() as u32).to_be_bytes());
        data.extend_from_slice(part);
    }
    data
}
pub fn encrypt_message(secrets: &Secrets, plaintext: &str) -> Result<PreparedMessage, CryptoError> {
    encrypt_message_as(secrets, plaintext, MessageFormat::Standard)
}

pub fn encrypt_message_as(
    secrets: &Secrets,
    plaintext: &str,
    format: MessageFormat,
) -> Result<PreparedMessage, CryptoError> {
    if plaintext.trim().is_empty() {
        return Err(CryptoError::Empty);
    }
    if plaintext.len() > MAX_CONTENT {
        return Err(CryptoError::TooLong);
    }
    let header = new_header(secrets, format.version(), random_id()?)?;
    let header_bytes = match format {
        MessageFormat::Standard => serde_json::to_vec(&header).map_err(|_| CryptoError::Format)?,
        _ => words::header_bytes(format, &header)?,
    };
    let (nonce, ciphertext) = seal(secrets, &header, &header_bytes, plaintext)?;
    let signature = SigningKey::from_bytes(&secrets.signing_secret).sign(&signed_bytes(
        format,
        &header_bytes,
        &nonce,
        &ciphertext,
    ));
    let content = match format {
        MessageFormat::Standard => format!(
            "CC1.{}.{}.{}.{}",
            URL_SAFE_NO_PAD.encode(&header_bytes),
            URL_SAFE_NO_PAD.encode(nonce),
            URL_SAFE_NO_PAD.encode(&ciphertext),
            URL_SAFE_NO_PAD.encode(signature.to_bytes())
        ),
        _ => words::encode(
            format,
            &header_bytes,
            &nonce,
            &ciphertext,
            &signature.to_bytes(),
        )?,
    };
    if content.chars().count() > MAX_CONTENT {
        return Err(CryptoError::TooLong);
    }
    Ok(PreparedMessage {
        content,
        logical_message_id: header.logical_message_id,
        discord_request_nonce: random_id()?,
    })
}

fn new_header(
    secrets: &Secrets,
    version: u8,
    logical_message_id: String,
) -> Result<Header, CryptoError> {
    let room = secrets.room.as_ref().ok_or(CryptoError::Configuration)?;
    let channel = secrets
        .channel_id
        .as_ref()
        .ok_or(CryptoError::Configuration)?;
    if channel != &room.channel_id {
        return Err(CryptoError::WrongRoom);
    }
    let profile = secrets
        .public_profile()
        .map_err(|_| CryptoError::Configuration)?;
    let header = Header {
        protocol_version: version,
        room_id: room.room_id.clone(),
        key_id: room.active_key_id.clone(),
        channel_id: channel.clone(),
        sender_bot_id: profile.bot_id,
        signing_key_id: profile.signing_key_id,
        logical_message_id,
    };
    header.validate_ids()?;
    Ok(header)
}

fn seal(
    secrets: &Secrets,
    header: &Header,
    header_bytes: &[u8],
    plaintext: impl AsRef<[u8]>,
) -> Result<([u8; 24], Vec<u8>), CryptoError> {
    let room = secrets.room.as_ref().ok_or(CryptoError::Configuration)?;
    let key = room
        .keys
        .get(&header.key_id)
        .ok_or(CryptoError::UnknownKey)?;
    let nonce = random_bytes::<24>()?;
    let cipher = XChaCha20Poly1305::new((&key.0).into());
    let ciphertext = cipher
        .encrypt(
            XNonce::from_slice(&nonce),
            Payload {
                msg: plaintext.as_ref(),
                aad: header_bytes,
            },
        )
        .map_err(|_| CryptoError::Authentication)?;
    Ok((nonce, ciphertext))
}
fn decode_standard(content: &str) -> Result<Envelope, CryptoError> {
    if content.len() > MAX_CONTENT || !content.is_ascii() {
        return Err(CryptoError::Format);
    }
    let parts: Vec<_> = content.split('.').collect();
    if parts.len() != 5 || parts[0] != "CC1" {
        return Err(CryptoError::Format);
    }
    let header_bytes = decode_canonical(parts[1])?;
    if header_bytes.len() > 1024 {
        return Err(CryptoError::Format);
    }
    // Struct deserialization rejects duplicate fields. Verification uses the original bytes.
    let header: Header = serde_json::from_slice(&header_bytes).map_err(|_| CryptoError::Format)?;
    header.validate(MessageFormat::Standard)?;
    let nonce = decode_canonical(parts[2])?;
    let ciphertext = decode_canonical(parts[3])?;
    let signature = decode_canonical(parts[4])?;
    if nonce.len() != 24 || ciphertext.len() < 16 || signature.len() != 64 {
        return Err(CryptoError::Format);
    }
    Ok(Envelope {
        format: MessageFormat::Standard,
        header,
        header_bytes,
        nonce,
        ciphertext,
        signature,
    })
}

pub fn decrypt_message(
    secrets: &Secrets,
    content: &str,
    actual_author_id: &str,
    actual_channel_id: &str,
) -> Result<VerifiedMessage, CryptoError> {
    let post = verify_post(secrets, content, actual_author_id, actual_channel_id)?;
    Assembly::new(post).finish(secrets)
}

pub(crate) fn verify_post(
    secrets: &Secrets,
    content: &str,
    actual_author_id: &str,
    actual_channel_id: &str,
) -> Result<VerifiedPost, CryptoError> {
    let envelope = if content.starts_with("CC1.") {
        decode_standard(content)?
    } else {
        decode_binary(content)?
    };
    let header = &envelope.header;
    let room = secrets.room.as_ref().ok_or(CryptoError::Configuration)?;
    if header.room_id != room.room_id
        || header.channel_id != room.channel_id
        || header.channel_id != actual_channel_id
        || secrets.channel_id.as_deref() != Some(actual_channel_id)
    {
        return Err(CryptoError::WrongRoom);
    }
    if header.sender_bot_id != actual_author_id {
        return Err(CryptoError::WrongAuthor);
    }
    let own_profile = secrets.public_profile().ok();
    let profile = if own_profile
        .as_ref()
        .is_some_and(|p| p.bot_id == header.sender_bot_id)
    {
        own_profile.as_ref().ok_or(CryptoError::Untrusted)?
    } else {
        secrets
            .trusted_profiles
            .get(&header.sender_bot_id)
            .ok_or(CryptoError::Untrusted)?
    };
    if profile.signing_key_id != header.signing_key_id {
        return Err(CryptoError::Untrusted);
    }
    let verifying_key = profile.validate()?;
    let signature = Signature::from_slice(&envelope.signature).map_err(|_| CryptoError::Format)?;
    let domain = match header.protocol_version {
        3 => multipart::DOMAIN,
        4 => photo::DOMAIN,
        _ => envelope.format.signature_domain(),
    };
    verifying_key
        .verify_strict(
            &frame_signature(
                domain,
                &envelope.header_bytes,
                &envelope.nonce,
                &envelope.ciphertext,
            ),
            &signature,
        )
        .map_err(|_| CryptoError::Signature)?;
    Ok(VerifiedPost {
        envelope,
        display_name: profile.display_name.clone(),
    })
}

fn open_body(
    secrets: &Secrets,
    envelope: &Envelope,
    ciphertext: &[u8],
) -> Result<String, CryptoError> {
    if envelope.header.protocol_version == 4 {
        return Err(CryptoError::Attachment);
    }
    let plaintext = open_bytes(secrets, envelope, ciphertext)?;
    std::str::from_utf8(&plaintext)
        .map(str::to_owned)
        .map_err(|_| CryptoError::Format)
}

fn open_bytes(
    secrets: &Secrets,
    envelope: &Envelope,
    ciphertext: &[u8],
) -> Result<Zeroizing<Vec<u8>>, CryptoError> {
    let room = secrets.room.as_ref().ok_or(CryptoError::Configuration)?;
    let key = room
        .keys
        .get(&envelope.header.key_id)
        .ok_or(CryptoError::UnknownKey)?;
    let cipher = XChaCha20Poly1305::new((&key.0).into());
    let plaintext = Zeroizing::new(
        cipher
            .decrypt(
                XNonce::from_slice(&envelope.nonce),
                Payload {
                    msg: ciphertext,
                    aad: &envelope.header_bytes,
                },
            )
            .map_err(|_| CryptoError::Authentication)?,
    );
    Ok(plaintext)
}
#[cfg(test)]
pub(crate) fn fixture() -> Secrets {
    let mut secrets = Secrets::new("テストさん").unwrap();
    secrets.bot_id = Some("123456789012345678".into());
    secrets.channel_id = Some("234567890123456789".into());
    secrets.create_room().unwrap();
    secrets
}
#[cfg(test)]
mod tests {
    use super::*;
    fn decrypt(s: &Secrets, c: &str) -> Result<VerifiedMessage, CryptoError> {
        decrypt_message(
            s,
            c,
            s.bot_id.as_deref().unwrap(),
            s.channel_id.as_deref().unwrap(),
        )
    }
    #[test]
    fn japanese_emoji_newlines_round_trip() {
        let s = fixture();
        let message = "こんにちは🌸\n二行目 😀";
        let p = encrypt_message(&s, message).unwrap();
        assert_eq!(decrypt(&s, &p.content).unwrap().plaintext, message);
        assert!(p.discord_request_nonce.len() <= 25);
        assert_ne!(encrypt_message(&s, message).unwrap().content, p.content);
        assert!(!p.content.contains(message));
    }
    #[test]
    fn tampering_every_component_is_rejected() {
        let s = fixture();
        let p = encrypt_message(&s, "secret text").unwrap();
        for component in 1..5 {
            let mut parts: Vec<String> = p.content.split('.').map(str::to_owned).collect();
            let mut bytes = URL_SAFE_NO_PAD.decode(&parts[component]).unwrap();
            let index = if component == 3 { bytes.len() - 1 } else { 0 };
            bytes[index] ^= 1;
            parts[component] = URL_SAFE_NO_PAD.encode(bytes);
            assert!(decrypt(&s, &parts.join(".")).is_err());
        }
        let mut parts: Vec<String> = p.content.split('.').map(str::to_owned).collect();
        let mut bytes = URL_SAFE_NO_PAD.decode(&parts[3]).unwrap();
        bytes[0] ^= 1;
        parts[3] = URL_SAFE_NO_PAD.encode(bytes);
        assert!(decrypt(&s, &parts.join(".")).is_err());
    }
    #[test]
    fn wrong_keys_authors_channels_untrusted() {
        let mut s = fixture();
        let p = encrypt_message(&s, "a").unwrap();
        assert!(matches!(
            decrypt_message(&s, &p.content, "999", s.channel_id.as_deref().unwrap()),
            Err(CryptoError::WrongAuthor)
        ));
        assert!(matches!(
            decrypt_message(&s, &p.content, s.bot_id.as_deref().unwrap(), "999"),
            Err(CryptoError::WrongRoom)
        ));
        let room = s.room.as_mut().unwrap();
        room.keys.get_mut(&room.active_key_id).unwrap().0[0] ^= 1;
        assert!(matches!(
            decrypt(&s, &p.content),
            Err(CryptoError::Authentication)
        ));
        s.room.as_mut().unwrap().keys.clear();
        assert!(matches!(
            decrypt(&s, &p.content),
            Err(CryptoError::UnknownKey)
        ));
        s.bot_id = Some("999".into());
        assert!(matches!(
            decrypt_message(
                &s,
                &p.content,
                "123456789012345678",
                s.channel_id.as_deref().unwrap()
            ),
            Err(CryptoError::Untrusted)
        ));
    }
    #[test]
    fn malformed_duplicate_and_large_inputs() {
        let s = fixture();
        for text in ["", "CC1.", "CC1.a.b.c.d", "CC1.あ", &"A".repeat(2001)] {
            assert!(decrypt(&s, text).is_err());
        }
        let p = encrypt_message(&s, "a").unwrap();
        let mut parts: Vec<_> = p.content.split('.').map(str::to_owned).collect();
        let h = String::from_utf8(URL_SAFE_NO_PAD.decode(&parts[1]).unwrap()).unwrap();
        parts[1] = URL_SAFE_NO_PAD.encode(h.replacen('{', "{\"protocol_version\":1,", 1));
        assert!(matches!(
            decrypt(&s, &parts.join(".")),
            Err(CryptoError::Format)
        ));
        for i in [2, 4] {
            let mut p: Vec<_> = p.content.split('.').map(str::to_owned).collect();
            p[i] = URL_SAFE_NO_PAD.encode([0; 3]);
            assert!(decrypt(&s, &p.join(".")).is_err());
        }
    }
    #[test]
    fn final_ascii_limit_boundary() {
        let s = fixture();
        let mut low = 1;
        let mut high = 2000;
        while low + 1 < high {
            let n = (low + high) / 2;
            match encrypt_message(&s, &"a".repeat(n)) {
                Ok(p) => {
                    assert!(p.content.len() <= 2000);
                    low = n;
                }
                Err(CryptoError::TooLong) => high = n,
                Err(e) => panic!("{e}"),
            }
        }
        assert!(low > 100);
        assert!(encrypt_message(&s, &"a".repeat(low)).is_ok());
        assert!(matches!(
            encrypt_message(&s, &"a".repeat(low + 1)),
            Err(CryptoError::TooLong)
        ));
        assert!(matches!(
            encrypt_message(&s, " \n"),
            Err(CryptoError::Empty)
        ));
    }
    #[test]
    fn distinct_bot_messages_require_explicit_trust() {
        let sender = fixture();
        let p = encrypt_message(&sender, "友人から").unwrap();
        let mut recipient = fixture();
        recipient.bot_id = Some("345678901234567890".into());
        recipient.room = sender.room.clone();
        assert!(matches!(
            decrypt_message(
                &recipient,
                &p.content,
                sender.bot_id.as_deref().unwrap(),
                sender.channel_id.as_deref().unwrap()
            ),
            Err(CryptoError::Untrusted)
        ));
        let profile = sender.public_profile().unwrap();
        recipient
            .trust_profile(profile.clone(), &profile.fingerprint)
            .unwrap();
        assert_eq!(
            decrypt_message(
                &recipient,
                &p.content,
                &profile.bot_id,
                sender.channel_id.as_deref().unwrap()
            )
            .unwrap()
            .plaintext,
            "友人から"
        );
    }

    #[test]
    fn original_header_bytes_are_both_aad_and_signature_input() {
        let s = fixture();
        let p = encrypt_message(&s, "元のバイト列").unwrap();
        let parts: Vec<_> = p.content.split('.').collect();
        let original = URL_SAFE_NO_PAD.decode(parts[1]).unwrap();
        let header: Header = serde_json::from_slice(&original).unwrap();
        let pretty = serde_json::to_vec_pretty(&header).unwrap();
        assert_ne!(original, pretty);
        let nonce = URL_SAFE_NO_PAD.decode(parts[2]).unwrap();
        let old_cipher = URL_SAFE_NO_PAD.decode(parts[3]).unwrap();
        let signing = SigningKey::from_bytes(&s.signing_secret);
        // Re-signing a reserialized header cannot authenticate old ciphertext: the AAD differs.
        let signature = signing.sign(&signed_bytes(
            MessageFormat::Standard,
            &pretty,
            &nonce,
            &old_cipher,
        ));
        let changed = format!(
            "CC1.{}.{}.{}.{}",
            URL_SAFE_NO_PAD.encode(&pretty),
            parts[2],
            parts[3],
            URL_SAFE_NO_PAD.encode(signature.to_bytes())
        );
        assert!(matches!(
            decrypt(&s, &changed),
            Err(CryptoError::Authentication)
        ));
        // A sender may choose different JSON whitespace if the actual bytes are authenticated.
        let room = s.room.as_ref().unwrap();
        let cipher =
            XChaCha20Poly1305::new((&room.keys.get(&room.active_key_id).unwrap().0).into());
        let new_nonce = random_bytes::<24>().unwrap();
        let ciphertext = cipher
            .encrypt(
                XNonce::from_slice(&new_nonce),
                Payload {
                    msg: "別形式も正しく検証".as_bytes(),
                    aad: &pretty,
                },
            )
            .unwrap();
        let signature = signing.sign(&signed_bytes(
            MessageFormat::Standard,
            &pretty,
            &new_nonce,
            &ciphertext,
        ));
        let content = format!(
            "CC1.{}.{}.{}.{}",
            URL_SAFE_NO_PAD.encode(pretty),
            URL_SAFE_NO_PAD.encode(new_nonce),
            URL_SAFE_NO_PAD.encode(ciphertext),
            URL_SAFE_NO_PAD.encode(signature.to_bytes())
        );
        assert_eq!(
            decrypt(&s, &content).unwrap().plaintext,
            "別形式も正しく検証"
        );
    }
    #[test]
    fn signed_unsupported_version_and_foreign_room_are_rejected() {
        let s = fixture();
        let p = encrypt_message(&s, "a").unwrap();
        let mut parts: Vec<_> = p.content.split('.').map(str::to_owned).collect();
        let mut h: Header =
            serde_json::from_slice(&URL_SAFE_NO_PAD.decode(&parts[1]).unwrap()).unwrap();
        h.protocol_version = 2;
        parts[1] = URL_SAFE_NO_PAD.encode(serde_json::to_vec(&h).unwrap());
        assert!(matches!(
            decrypt(&s, &parts.join(".")),
            Err(CryptoError::Version)
        ));
        h.protocol_version = 1;
        h.room_id = random_id().unwrap();
        parts[1] = URL_SAFE_NO_PAD.encode(serde_json::to_vec(&h).unwrap());
        assert!(matches!(
            decrypt(&s, &parts.join(".")),
            Err(CryptoError::WrongRoom)
        ));
    }
}
