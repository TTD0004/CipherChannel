//! Staged, bounded age transfers. Invitation and backup payloads are separate types.
use crate::{
    crypto::{random_bytes, valid_id, valid_snowflake, PublicProfile},
    secrets::{unique_map, RoomSecrets, SecretError, SecretKey, Secrets},
};
use age::secrecy::SecretString;
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    io::{Read, Write},
};
use zeroize::{Zeroize, Zeroizing};

pub const MAX_ENCRYPTED_BYTES: usize = 1_048_576;
pub const MAX_DECRYPTED_BYTES: usize = 524_288;
pub const MAX_SCRYPT_WORK_FACTOR: u8 = 16;
const EXPORT_WORK_FACTOR: u8 = 15;
const INVITE_KIND: &str = "cipherchannel-room-invite";
const BACKUP_KIND: &str = "cipherchannel-personal-backup";

#[derive(Debug, thiserror::Error)]
pub enum TransferError {
    #[error("ファイルのサイズが取り込み上限を超えています")]
    Size,
    #[error("解除コードが違うか、暗号化ファイルが破損しています")]
    Authentication,
    #[error("ファイルが要求するscrypt処理コストが上限を超えています")]
    Cost,
    #[error("招待・バックアップの種類、版、または内容が不正です")]
    Invalid,
    #[error("別のルームまたはチャンネルの招待は適用できません")]
    RoomMismatch,
    #[error("同じ鍵IDに異なる鍵が含まれています")]
    KeyConflict,
    #[error("ファイルの暗号化に失敗しました")]
    Encryption,
    #[error(transparent)]
    Secret(#[from] SecretError),
}
pub struct EncryptedExport {
    pub bytes: Vec<u8>,
    pub unlock_code: String,
}
impl Drop for EncryptedExport {
    fn drop(&mut self) {
        self.unlock_code.zeroize();
    }
}
impl EncryptedExport {
    pub fn into_parts(mut self) -> (Vec<u8>, String) {
        (
            std::mem::take(&mut self.bytes),
            std::mem::take(&mut self.unlock_code),
        )
    }
}
#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct InvitePayload {
    kind: String,
    schema_version: u32,
    room_id: String,
    channel_id: String,
    key_id: String,
    room_key: SecretKey,
    profiles: Vec<PublicProfile>,
}
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct BackupPayload {
    kind: String,
    schema_version: u32,
    bot_id: Option<String>,
    display_name: String,
    signing_secret: SecretKey,
    channel_id: Option<String>,
    room: Option<RoomSecrets>,
    #[serde(deserialize_with = "unique_map")]
    trusted_profiles: BTreeMap<String, PublicProfile>,
}
#[derive(Clone)]
pub struct StagedInvite {
    payload: InvitePayload,
}
#[derive(Clone, Debug, Serialize)]
pub struct InvitePreview {
    pub room_id: String,
    pub channel_id: String,
    pub key_id: String,
    pub profiles: Vec<PublicProfile>,
}
impl StagedInvite {
    pub fn preview(&self) -> InvitePreview {
        InvitePreview {
            room_id: self.payload.room_id.clone(),
            channel_id: self.payload.channel_id.clone(),
            key_id: self.payload.key_id.clone(),
            profiles: self.payload.profiles.clone(),
        }
    }
}
fn invitation(secrets: &Secrets) -> Result<InvitePayload, TransferError> {
    secrets.validate()?;
    let room = secrets.room.as_ref().ok_or(TransferError::Invalid)?;
    let mut profiles = secrets.trusted_profiles.clone();
    let own = secrets.public_profile()?;
    profiles.insert(own.bot_id.clone(), own);
    Ok(InvitePayload {
        kind: INVITE_KIND.into(),
        schema_version: 1,
        room_id: room.room_id.clone(),
        channel_id: room.channel_id.clone(),
        key_id: room.active_key_id.clone(),
        room_key: room
            .keys
            .get(&room.active_key_id)
            .ok_or(TransferError::Invalid)?
            .clone(),
        profiles: profiles.into_values().collect(),
    })
}
pub fn export_invite(secrets: &Secrets) -> Result<EncryptedExport, TransferError> {
    encrypt_payload(&invitation(secrets)?)
}
pub fn export_backup(secrets: &Secrets) -> Result<EncryptedExport, TransferError> {
    secrets.validate()?;
    // This DTO cannot contain a Bot token and cannot be serialized as an invitation.
    encrypt_payload(&BackupPayload {
        kind: BACKUP_KIND.into(),
        schema_version: 1,
        bot_id: secrets.bot_id.clone(),
        display_name: secrets.display_name.clone(),
        signing_secret: SecretKey(secrets.signing_secret),
        channel_id: secrets.channel_id.clone(),
        room: secrets.room.clone(),
        trusted_profiles: secrets.trusted_profiles.clone(),
    })
}
fn encrypt_payload(payload: &impl Serialize) -> Result<EncryptedExport, TransferError> {
    let plaintext =
        Zeroizing::new(serde_json::to_vec(payload).map_err(|_| TransferError::Invalid)?);
    if plaintext.len() > MAX_DECRYPTED_BYTES {
        return Err(TransferError::Size);
    }
    // 256 bits of OS randomness. The user shares this separately from the encrypted file.
    let unlock_code =
        Zeroizing::new(URL_SAFE_NO_PAD.encode(random_bytes::<32>().map_err(SecretError::from)?));
    let bytes = seal_bytes(&plaintext, &unlock_code)?;
    if bytes.len() > MAX_ENCRYPTED_BYTES {
        return Err(TransferError::Size);
    }
    Ok(EncryptedExport {
        bytes,
        unlock_code: unlock_code.to_string(),
    })
}
fn seal_bytes(plaintext: &[u8], code: &str) -> Result<Vec<u8>, TransferError> {
    let mut recipient = age::scrypt::Recipient::new(SecretString::from(code.to_owned()));
    recipient.set_work_factor(EXPORT_WORK_FACTOR);
    let encryptor =
        age::Encryptor::with_recipients(std::iter::once(&recipient as &dyn age::Recipient))
            .map_err(|_| TransferError::Encryption)?;
    let mut encrypted = Vec::new();
    let mut writer = encryptor
        .wrap_output(&mut encrypted)
        .map_err(|_| TransferError::Encryption)?;
    writer
        .write_all(plaintext)
        .map_err(|_| TransferError::Encryption)?;
    writer.finish().map_err(|_| TransferError::Encryption)?;
    Ok(encrypted)
}
fn age_error(error: age::DecryptError) -> TransferError {
    match error {
        age::DecryptError::ExcessiveWork { .. } => TransferError::Cost,
        _ => TransferError::Authentication,
    }
}
fn decrypt_bytes(encrypted: &[u8], code: &str) -> Result<Zeroizing<Vec<u8>>, TransferError> {
    if encrypted.is_empty() || encrypted.len() > MAX_ENCRYPTED_BYTES {
        return Err(TransferError::Size);
    }
    if code.is_empty() || code.len() > 256 {
        return Err(TransferError::Authentication);
    }
    let decryptor = age::Decryptor::new_buffered(encrypted).map_err(age_error)?;
    if !decryptor.is_scrypt() {
        return Err(TransferError::Invalid);
    }
    let mut identity = age::scrypt::Identity::new(SecretString::from(code.to_owned()));
    identity.set_max_work_factor(MAX_SCRYPT_WORK_FACTOR);
    let reader = decryptor
        .decrypt(std::iter::once(&identity as &dyn age::Identity))
        .map_err(age_error)?;
    let mut plaintext = Zeroizing::new(Vec::new());
    // EOF must be reached successfully, including final stream authentication, before parsing/applying.
    reader
        .take((MAX_DECRYPTED_BYTES + 1) as u64)
        .read_to_end(&mut plaintext)
        .map_err(|_| TransferError::Authentication)?;
    if plaintext.len() > MAX_DECRYPTED_BYTES {
        return Err(TransferError::Size);
    }
    Ok(plaintext)
}
pub fn inspect_invite(encrypted: &[u8], code: &str) -> Result<StagedInvite, TransferError> {
    let plaintext = decrypt_bytes(encrypted, code)?;
    parse_invite(&plaintext)
}
fn parse_invite(plaintext: &[u8]) -> Result<StagedInvite, TransferError> {
    let payload: InvitePayload =
        serde_json::from_slice(plaintext).map_err(|_| TransferError::Invalid)?;
    validate_invite(&payload)?;
    Ok(StagedInvite { payload })
}
fn validate_invite(payload: &InvitePayload) -> Result<(), TransferError> {
    if payload.kind != INVITE_KIND
        || payload.schema_version != 1
        || !valid_id(&payload.room_id, 16)
        || !valid_id(&payload.key_id, 16)
        || !valid_snowflake(&payload.channel_id)
        || payload.profiles.is_empty()
        || payload.profiles.len() > 256
    {
        return Err(TransferError::Invalid);
    }
    let mut seen = std::collections::BTreeSet::new();
    for profile in &payload.profiles {
        profile.validate().map_err(SecretError::from)?;
        if !seen.insert(&profile.bot_id) {
            return Err(TransferError::Invalid);
        }
    }
    Ok(())
}
/// Returns a candidate only; caller persists it successfully before replacing live state.
/// Profiles in an invitation remain untrusted until a separate fingerprint confirmation.
pub fn apply_invite(
    current: &Secrets,
    staged: &StagedInvite,
    activate_key: bool,
) -> Result<Secrets, TransferError> {
    validate_invite(&staged.payload)?;
    let p = &staged.payload;
    if current
        .channel_id
        .as_ref()
        .is_some_and(|id| id != &p.channel_id)
    {
        return Err(TransferError::RoomMismatch);
    }
    for profile in &p.profiles {
        if current
            .trusted_profiles
            .get(&profile.bot_id)
            .is_some_and(|existing| existing.public_key != profile.public_key)
            || (current.bot_id.as_ref() == Some(&profile.bot_id)
                && current.public_profile()?.public_key != profile.public_key)
        {
            return Err(SecretError::KeyReplacement.into());
        }
    }
    let mut next = current.clone();
    match next.room.as_mut() {
        Some(room) => {
            if room.room_id != p.room_id || room.channel_id != p.channel_id {
                return Err(TransferError::RoomMismatch);
            }
            if room
                .keys
                .get(&p.key_id)
                .is_some_and(|key| key.0 != p.room_key.0)
            {
                return Err(TransferError::KeyConflict);
            }
            room.keys.insert(p.key_id.clone(), p.room_key.clone());
            if activate_key {
                room.active_key_id = p.key_id.clone();
            }
        }
        None => {
            let mut keys = BTreeMap::new();
            keys.insert(p.key_id.clone(), p.room_key.clone());
            next.room = Some(RoomSecrets {
                room_id: p.room_id.clone(),
                channel_id: p.channel_id.clone(),
                active_key_id: p.key_id.clone(),
                keys,
            });
        }
    }
    next.channel_id = Some(p.channel_id.clone());
    next.validate()?;
    Ok(next)
}
/// A fully authenticated/validated candidate. Bot token is always absent after restore.
pub fn restore_backup(encrypted: &[u8], code: &str) -> Result<Secrets, TransferError> {
    let plaintext = decrypt_bytes(encrypted, code)?;
    parse_backup(&plaintext)
}
fn parse_backup(plaintext: &[u8]) -> Result<Secrets, TransferError> {
    let payload: BackupPayload =
        serde_json::from_slice(plaintext).map_err(|_| TransferError::Invalid)?;
    if payload.kind != BACKUP_KIND || payload.schema_version != 1 {
        return Err(TransferError::Invalid);
    }
    let candidate = Secrets {
        schema_version: 1,
        bot_token: None,
        bot_id: payload.bot_id,
        display_name: payload.display_name,
        signing_secret: payload.signing_secret.0,
        channel_id: payload.channel_id,
        room: payload.room,
        trusted_profiles: payload.trusted_profiles,
    };
    candidate.validate()?;
    Ok(candidate)
}

pub enum StagedTransfer {
    Invite(StagedInvite),
    Backup(Secrets),
}
pub fn inspect_transfer(encrypted: &[u8], code: &str) -> Result<StagedTransfer, TransferError> {
    let plaintext = decrypt_bytes(encrypted, code)?;
    #[derive(Deserialize)]
    struct Kind {
        kind: String,
    }
    let kind: Kind = serde_json::from_slice(&plaintext).map_err(|_| TransferError::Invalid)?;
    match kind.kind.as_str() {
        INVITE_KIND => parse_invite(&plaintext).map(StagedTransfer::Invite),
        BACKUP_KIND => parse_backup(&plaintext).map(StagedTransfer::Backup),
        _ => Err(TransferError::Invalid),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        crypto::{decrypt_message, encrypt_message, fixture},
        secrets::{Protector, SecretStore},
    };
    #[test]
    fn invitation_is_structurally_free_of_token_and_signing_secret() {
        let mut s = fixture();
        s.bot_token = Some("TOKEN_MARKER_ONLY_IN_LOCAL".into());
        let p = invitation(&s).unwrap();
        let bytes = Zeroizing::new(serde_json::to_vec(&p).unwrap());
        let text = std::str::from_utf8(&bytes).unwrap();
        assert!(!text.contains("bot_token"));
        assert!(!text.contains("signing_secret"));
        assert!(!text.contains("TOKEN_MARKER_ONLY_IN_LOCAL"));
        let profile = serde_json::to_string(&s.public_profile().unwrap()).unwrap();
        assert!(!profile.contains("room_key"));
        assert!(!profile.contains("signing_secret"));
        assert!(!profile.contains("bot_token"));
    }
    #[test]
    fn invitation_requires_separate_trust_and_preserves_identity() {
        let sender = fixture();
        let exported = export_invite(&sender).unwrap();
        assert_eq!(
            URL_SAFE_NO_PAD.decode(&exported.unlock_code).unwrap().len(),
            32
        );
        let staged = inspect_invite(&exported.bytes, &exported.unlock_code).unwrap();
        let mut receiver = Secrets::new("受信側").unwrap();
        receiver.bot_id = Some("345678901234567890".into());
        let joined = apply_invite(&receiver, &staged, false).unwrap();
        assert!(joined.trusted_profiles.is_empty());
        assert_eq!(joined.signing_secret, receiver.signing_secret);
        assert_eq!(
            joined.room.as_ref().unwrap().room_id,
            sender.room.as_ref().unwrap().room_id
        );
        assert!(receiver.room.is_none());
    }
    #[test]
    fn old_invitation_does_not_rewind_active_key() {
        let mut s = fixture();
        let staged = StagedInvite {
            payload: invitation(&s).unwrap(),
        };
        let old = s.room.as_ref().unwrap().active_key_id.clone();
        let new = s.rotate_room_key().unwrap();
        let merged = apply_invite(&s, &staged, false).unwrap();
        assert_eq!(merged.room.as_ref().unwrap().active_key_id, new);
        assert!(merged.room.as_ref().unwrap().keys.contains_key(&old));
        let explicit = apply_invite(&s, &staged, true).unwrap();
        assert_eq!(explicit.room.as_ref().unwrap().active_key_id, old);
    }
    #[test]
    fn wrong_code_truncation_tamper_and_kind_are_rejected() {
        let s = fixture();
        let exported = export_invite(&s).unwrap();
        assert!(matches!(
            inspect_invite(&exported.bytes, "wrong code"),
            Err(TransferError::Authentication)
        ));
        let mut tampered = exported.bytes.clone();
        let last = tampered.len() - 1;
        tampered[last] ^= 1;
        assert!(inspect_invite(&tampered, &exported.unlock_code).is_err());
        assert!(inspect_invite(&exported.bytes[..last], &exported.unlock_code).is_err());
        assert!(restore_backup(&exported.bytes, &exported.unlock_code).is_err());
        assert_eq!(s.room.as_ref().unwrap().keys.len(), 1);
    }
    #[test]
    fn size_and_excessive_scrypt_cost_rejected() {
        assert!(matches!(
            inspect_invite(&vec![0; MAX_ENCRYPTED_BYTES + 1], "code"),
            Err(TransferError::Size)
        ));
        let s = fixture();
        let exported = export_invite(&s).unwrap();
        // Change the public age stanza before it can trigger expensive scrypt.
        let newline = exported
            .bytes
            .iter()
            .enumerate()
            .filter(|(_, b)| **b == b'\n')
            .map(|(i, _)| i)
            .nth(1)
            .unwrap();
        let header = std::str::from_utf8(&exported.bytes[..newline]).unwrap();
        let changed = header.strip_suffix(" 15").unwrap().to_owned() + " 30";
        let mut costly = changed.into_bytes();
        costly.extend_from_slice(&exported.bytes[newline..]);
        assert!(matches!(
            inspect_invite(&costly, &exported.unlock_code),
            Err(TransferError::Cost)
        ));
        let huge = seal_bytes(&vec![b' '; MAX_DECRYPTED_BYTES + 1], &exported.unlock_code).unwrap();
        assert!(matches!(
            inspect_invite(&huge, &exported.unlock_code),
            Err(TransferError::Size)
        ));
    }
    #[test]
    fn backup_restores_old_keys_and_never_token() {
        let mut s = fixture();
        s.bot_token = Some("TOKEN_BACKUP_MUST_EXCLUDE".into());
        let old = encrypt_message(&s, "古い本文").unwrap();
        s.rotate_room_key().unwrap();
        let exported = export_backup(&s).unwrap();
        let plaintext = decrypt_bytes(&exported.bytes, &exported.unlock_code).unwrap();
        let text = std::str::from_utf8(&plaintext).unwrap();
        assert!(!text.contains("bot_token"));
        assert!(!text.contains("TOKEN_BACKUP_MUST_EXCLUDE"));
        let restored = restore_backup(&exported.bytes, &exported.unlock_code).unwrap();
        assert!(restored.bot_token.is_none());
        assert_eq!(restored.signing_secret, s.signing_secret);
        assert_eq!(restored.room.as_ref().unwrap().keys.len(), 2);
        assert_eq!(
            decrypt_message(
                &restored,
                &old.content,
                s.bot_id.as_deref().unwrap(),
                s.channel_id.as_deref().unwrap()
            )
            .unwrap()
            .plaintext,
            "古い本文"
        );
        assert!(inspect_invite(&exported.bytes, &exported.unlock_code).is_err());
    }
    #[test]
    fn failed_apply_or_persist_cannot_mutate_existing_settings() {
        let mut s = fixture();
        let before = Zeroizing::new(serde_json::to_vec(&s).unwrap());
        let different = fixture();
        let stage = StagedInvite {
            payload: invitation(&different).unwrap(),
        };
        assert!(apply_invite(&s, &stage, false).is_err());
        assert_eq!(serde_json::to_vec(&s).unwrap(), *before);
        struct Failing;
        impl Protector for Failing {
            fn protect(&self, _: &[u8]) -> Result<Vec<u8>, SecretError> {
                Err(SecretError::Protection)
            }
            fn unprotect(&self, _: &[u8]) -> Result<Zeroizing<Vec<u8>>, SecretError> {
                Err(SecretError::Protection)
            }
        }
        let mut source = s.clone();
        source.rotate_room_key().unwrap();
        let stage = StagedInvite {
            payload: invitation(&source).unwrap(),
        };
        let candidate = apply_invite(&s, &stage, true).unwrap();
        let dir = tempfile::tempdir().unwrap();
        let store = SecretStore::new(dir.path().join("secret"));
        if store.save_with(&candidate, &Failing).is_ok() {
            s = candidate;
        }
        assert_eq!(serde_json::to_vec(&s).unwrap(), *before);
        assert!(!dir.path().join("secret").exists());
    }
}
