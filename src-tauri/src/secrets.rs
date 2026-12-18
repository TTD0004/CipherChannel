//! Per-user protected configuration, separate from the ciphertext-only SQLite cache.
use crate::crypto::{
    random_bytes, random_id, valid_id, valid_snowflake, CryptoError, PublicProfile,
};
use serde::{
    de::{MapAccess, Visitor},
    Deserialize, Deserializer, Serialize,
};
use std::{
    collections::BTreeMap,
    fs::File,
    io::{Read, Write},
    path::{Path, PathBuf},
};
use zeroize::{Zeroize, Zeroizing};

pub const MAX_SECRET_STORE: usize = 1_048_576;
const STORE_PREFIX: &[u8] = b"CipherChannel-DPAPI-1\n";
#[derive(Debug, thiserror::Error)]
pub enum SecretError {
    #[error("秘密ストアのOS保護に失敗しました。平文では保存しません")]
    Protection,
    #[error("この秘密ストアはWindowsユーザー範囲DPAPIを必要とします")]
    Unsupported,
    #[error("秘密ストアの読み書きに失敗しました")]
    Io,
    #[error("秘密ストアの形式または設定が不正です")]
    Invalid,
    #[error("別経路で確認した公開鍵指紋が一致しません")]
    Fingerprint,
    #[error("このBot IDには異なる公開鍵が登録済みです。自動で置き換えできません")]
    KeyReplacement,
    #[error("ルームは既にあります。鍵更新を使用してください")]
    ExistingRoom,
    #[error(transparent)]
    Crypto(#[from] CryptoError),
}
#[derive(Clone, Serialize, Deserialize)]
#[serde(transparent)]
pub struct SecretKey(pub [u8; 32]);
impl Drop for SecretKey {
    fn drop(&mut self) {
        self.0.zeroize();
    }
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RoomSecrets {
    pub room_id: String,
    pub channel_id: String,
    pub active_key_id: String,
    #[serde(deserialize_with = "unique_map")]
    pub keys: BTreeMap<String, SecretKey>,
}
impl RoomSecrets {
    pub fn validate(&self) -> Result<(), SecretError> {
        if !valid_id(&self.room_id, 16)
            || !valid_snowflake(&self.channel_id)
            || self.keys.is_empty()
            || self.keys.len() > 256
            || !self.keys.contains_key(&self.active_key_id)
            || self.keys.keys().any(|k| !valid_id(k, 16))
        {
            return Err(SecretError::Invalid);
        }
        Ok(())
    }
}
#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Secrets {
    pub schema_version: u32,
    pub bot_token: Option<String>,
    pub bot_id: Option<String>,
    pub display_name: String,
    pub channel_id: Option<String>,
    pub signing_secret: [u8; 32],
    pub room: Option<RoomSecrets>,
    #[serde(deserialize_with = "unique_map")]
    pub trusted_profiles: BTreeMap<String, PublicProfile>,
}
impl Drop for Secrets {
    fn drop(&mut self) {
        self.signing_secret.zeroize();
        if let Some(token) = self.bot_token.as_mut() {
            token.zeroize();
        }
    }
}
impl Secrets {
    pub fn new(display_name: impl Into<String>) -> Result<Self, SecretError> {
        let s = Self {
            schema_version: 1,
            bot_token: None,
            bot_id: None,
            display_name: display_name.into(),
            channel_id: None,
            signing_secret: random_bytes()?,
            room: None,
            trusted_profiles: BTreeMap::new(),
        };
        s.validate()?;
        Ok(s)
    }
    pub fn public_profile(&self) -> Result<PublicProfile, SecretError> {
        PublicProfile::from_secret(
            self.bot_id.as_deref().ok_or(SecretError::Invalid)?,
            &self.display_name,
            &self.signing_secret,
        )
        .map_err(Into::into)
    }
    pub fn validate(&self) -> Result<(), SecretError> {
        if self.schema_version != 1
            || self.display_name.trim().is_empty()
            || self.display_name.chars().count() > 80
            || self.display_name.chars().any(char::is_control)
            || self.bot_id.as_ref().is_some_and(|s| !valid_snowflake(s))
            || self
                .channel_id
                .as_ref()
                .is_some_and(|s| !valid_snowflake(s))
            || self.bot_token.as_ref().is_some_and(|s| {
                s.is_empty() || s.len() > 512 || s.chars().any(char::is_whitespace)
            })
            || self.trusted_profiles.len() > 256
        {
            return Err(SecretError::Invalid);
        }
        if let Some(room) = &self.room {
            room.validate()?;
            if self.channel_id.as_deref() != Some(&room.channel_id) {
                return Err(SecretError::Invalid);
            }
        }
        for (id, p) in &self.trusted_profiles {
            if id != &p.bot_id {
                return Err(SecretError::Invalid);
            }
            p.validate()?;
            if self.bot_id.as_ref() == Some(id) && self.public_profile()?.public_key != p.public_key
            {
                return Err(SecretError::KeyReplacement);
            }
        }
        Ok(())
    }
    pub fn create_room(&mut self) -> Result<(), SecretError> {
        if self.room.is_some() {
            return Err(SecretError::ExistingRoom);
        }
        let channel_id = self
            .channel_id
            .as_ref()
            .filter(|s| valid_snowflake(s))
            .ok_or(SecretError::Invalid)?
            .clone();
        let key_id = random_id()?;
        let mut keys = BTreeMap::new();
        keys.insert(key_id.clone(), SecretKey(random_bytes()?));
        self.room = Some(RoomSecrets {
            room_id: random_id()?,
            channel_id,
            active_key_id: key_id,
            keys,
        });
        Ok(())
    }
    pub fn rotate_room_key(&mut self) -> Result<String, SecretError> {
        let room = self.room.as_mut().ok_or(SecretError::Invalid)?;
        if room.keys.len() >= 256 {
            return Err(SecretError::Invalid);
        }
        let id = random_id()?;
        let key = SecretKey(random_bytes()?);
        room.keys.insert(id.clone(), key);
        room.active_key_id = id.clone();
        Ok(id)
    }
    pub fn trust_profile(
        &mut self,
        profile: PublicProfile,
        confirmed_fingerprint: &str,
    ) -> Result<(), SecretError> {
        profile.validate()?;
        if confirmed_fingerprint != profile.fingerprint {
            return Err(SecretError::Fingerprint);
        }
        if let Some(existing) = self.trusted_profiles.get(&profile.bot_id) {
            if existing.public_key != profile.public_key {
                return Err(SecretError::KeyReplacement);
            }
        }
        if self.bot_id.as_ref() == Some(&profile.bot_id)
            && self.public_profile()?.public_key != profile.public_key
        {
            return Err(SecretError::KeyReplacement);
        }
        if self.trusted_profiles.len() >= 256
            && !self.trusted_profiles.contains_key(&profile.bot_id)
        {
            return Err(SecretError::Invalid);
        }
        self.trusted_profiles
            .insert(profile.bot_id.clone(), profile);
        Ok(())
    }
}
pub(crate) fn unique_map<'de, D, T>(deserializer: D) -> Result<BTreeMap<String, T>, D::Error>
where
    D: Deserializer<'de>,
    T: Deserialize<'de>,
{
    struct Unique<T>(std::marker::PhantomData<T>);
    impl<'de, T: Deserialize<'de>> Visitor<'de> for Unique<T> {
        type Value = BTreeMap<String, T>;
        fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
            f.write_str("unique object keys")
        }
        fn visit_map<M: MapAccess<'de>>(self, mut map: M) -> Result<Self::Value, M::Error> {
            let mut result = BTreeMap::new();
            while let Some((key, value)) = map.next_entry::<String, T>()? {
                if result.insert(key, value).is_some() {
                    return Err(serde::de::Error::custom("duplicate object key"));
                }
                if result.len() > 256 {
                    return Err(serde::de::Error::custom("object limit"));
                }
            }
            Ok(result)
        }
    }
    deserializer.deserialize_map(Unique(std::marker::PhantomData))
}
pub trait Protector {
    fn protect(&self, plaintext: &[u8]) -> Result<Vec<u8>, SecretError>;
    fn unprotect(&self, ciphertext: &[u8]) -> Result<Zeroizing<Vec<u8>>, SecretError>;
}
pub struct DpapiProtector;
impl Protector for DpapiProtector {
    fn protect(&self, plaintext: &[u8]) -> Result<Vec<u8>, SecretError> {
        dpapi(plaintext, true).map(|v| v.to_vec())
    }
    fn unprotect(&self, ciphertext: &[u8]) -> Result<Zeroizing<Vec<u8>>, SecretError> {
        dpapi(ciphertext, false)
    }
}
#[cfg(not(windows))]
fn dpapi(_input: &[u8], _protect: bool) -> Result<Zeroizing<Vec<u8>>, SecretError> {
    Err(SecretError::Unsupported)
}
#[cfg(windows)]
fn dpapi(bytes: &[u8], protect: bool) -> Result<Zeroizing<Vec<u8>>, SecretError> {
    use windows_sys::Win32::{
        Foundation::LocalFree,
        Security::Cryptography::{
            CryptProtectData, CryptUnprotectData, CRYPTPROTECT_UI_FORBIDDEN, CRYPT_INTEGER_BLOB,
        },
    };
    if bytes.is_empty() || bytes.len() > MAX_SECRET_STORE {
        return Err(SecretError::Invalid);
    }
    let input = CRYPT_INTEGER_BLOB {
        cbData: bytes.len() as u32,
        pbData: bytes.as_ptr() as *mut u8,
    };
    let entropy_bytes = b"CipherChannel/DPAPI/user-store/v1";
    let entropy = CRYPT_INTEGER_BLOB {
        cbData: entropy_bytes.len() as u32,
        pbData: entropy_bytes.as_ptr() as *mut u8,
    };
    let mut output = CRYPT_INTEGER_BLOB {
        cbData: 0,
        pbData: std::ptr::null_mut(),
    };
    // SAFETY: input/entropy remain live, correct bounded lengths, output is initialized. No UI and no LOCAL_MACHINE flag.
    let success = unsafe {
        if protect {
            CryptProtectData(
                &input,
                std::ptr::null(),
                &entropy,
                std::ptr::null(),
                std::ptr::null(),
                CRYPTPROTECT_UI_FORBIDDEN,
                &mut output,
            )
        } else {
            CryptUnprotectData(
                &input,
                std::ptr::null_mut(),
                &entropy,
                std::ptr::null(),
                std::ptr::null(),
                CRYPTPROTECT_UI_FORBIDDEN,
                &mut output,
            )
        }
    };
    if success == 0 {
        return Err(SecretError::Protection);
    }
    // SAFETY: a successful DPAPI call owns output.pbData allocated by Windows. Copy, wipe, and free it exactly once.
    unsafe {
        if output.pbData.is_null() {
            return Err(SecretError::Protection);
        }
        let slice = std::slice::from_raw_parts_mut(output.pbData, output.cbData as usize);
        let result = if slice.len() <= MAX_SECRET_STORE {
            Ok(Zeroizing::new(slice.to_vec()))
        } else {
            Err(SecretError::Invalid)
        };
        slice.zeroize();
        LocalFree(output.pbData.cast());
        result
    }
}
pub struct SecretStore {
    path: PathBuf,
}
impl SecretStore {
    pub fn new(path: impl Into<PathBuf>) -> Self {
        Self { path: path.into() }
    }
    pub fn load(&self) -> Result<Option<Secrets>, SecretError> {
        self.load_with(&DpapiProtector)
    }
    pub fn save(&self, secrets: &Secrets) -> Result<(), SecretError> {
        self.save_with(secrets, &DpapiProtector)
    }
    pub fn load_with(&self, protector: &dyn Protector) -> Result<Option<Secrets>, SecretError> {
        let file = match File::open(&self.path) {
            Ok(f) => f,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(_) => return Err(SecretError::Io),
        };
        let mut bytes = Vec::new();
        file.take((MAX_SECRET_STORE + 1) as u64)
            .read_to_end(&mut bytes)
            .map_err(|_| SecretError::Io)?;
        if bytes.len() > MAX_SECRET_STORE || !bytes.starts_with(STORE_PREFIX) {
            return Err(SecretError::Invalid);
        }
        let plaintext = protector.unprotect(&bytes[STORE_PREFIX.len()..])?;
        if plaintext.len() > MAX_SECRET_STORE {
            return Err(SecretError::Invalid);
        }
        let secrets: Secrets =
            serde_json::from_slice(&plaintext).map_err(|_| SecretError::Invalid)?;
        secrets.validate()?;
        Ok(Some(secrets))
    }
    pub fn save_with(
        &self,
        secrets: &Secrets,
        protector: &dyn Protector,
    ) -> Result<(), SecretError> {
        secrets.validate()?;
        let plaintext =
            Zeroizing::new(serde_json::to_vec(secrets).map_err(|_| SecretError::Invalid)?);
        if plaintext.len() > MAX_SECRET_STORE {
            return Err(SecretError::Invalid);
        }
        // Protection must succeed before opening any output or temporary file.
        let protected = protector.protect(&plaintext)?;
        if protected.len() + STORE_PREFIX.len() > MAX_SECRET_STORE {
            return Err(SecretError::Invalid);
        }
        let mut bytes = Vec::with_capacity(STORE_PREFIX.len() + protected.len());
        bytes.extend_from_slice(STORE_PREFIX);
        bytes.extend_from_slice(&protected);
        atomic_write(&self.path, &bytes)
    }
}
pub(crate) fn atomic_write(path: &Path, bytes: &[u8]) -> Result<(), SecretError> {
    let parent = path.parent().ok_or(SecretError::Io)?;
    std::fs::create_dir_all(parent).map_err(|_| SecretError::Io)?;
    let mut temporary = tempfile::NamedTempFile::new_in(parent).map_err(|_| SecretError::Io)?;
    temporary.write_all(bytes).map_err(|_| SecretError::Io)?;
    temporary
        .as_file()
        .sync_all()
        .map_err(|_| SecretError::Io)?;
    temporary.persist(path).map_err(|_| SecretError::Io)?;
    Ok(())
}
#[cfg(test)]
mod tests {
    use super::*;
    use crate::crypto::{decrypt_message, encrypt_message, fixture};
    struct Fail;
    impl Protector for Fail {
        fn protect(&self, _: &[u8]) -> Result<Vec<u8>, SecretError> {
            Err(SecretError::Protection)
        }
        fn unprotect(&self, _: &[u8]) -> Result<Zeroizing<Vec<u8>>, SecretError> {
            Err(SecretError::Protection)
        }
    }
    #[test]
    fn protection_failure_never_writes_plaintext_or_replaces_store() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("secrets.dpapi");
        let store = SecretStore::new(&path);
        let mut s = fixture();
        s.bot_token = Some("TEST_SECRET_MARKER".into());
        assert!(store.save_with(&s, &Fail).is_err());
        assert!(!path.exists());
        std::fs::write(&path, b"previous encrypted store").unwrap();
        assert!(store.save_with(&s, &Fail).is_err());
        assert_eq!(std::fs::read(&path).unwrap(), b"previous encrypted store");
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 1);
    }
    #[test]
    fn trust_checks_fingerprint_and_forbids_silent_replacement() {
        let mut s = fixture();
        let mut friend = fixture();
        friend.bot_id = Some("345678901234567890".into());
        let p = friend.public_profile().unwrap();
        assert!(matches!(
            s.trust_profile(p.clone(), "no"),
            Err(SecretError::Fingerprint)
        ));
        s.trust_profile(p.clone(), &p.fingerprint).unwrap();
        friend.signing_secret = random_bytes().unwrap();
        let replacement = friend.public_profile().unwrap();
        assert!(matches!(
            s.trust_profile(replacement.clone(), &replacement.fingerprint),
            Err(SecretError::KeyReplacement)
        ));
        assert_eq!(s.trusted_profiles.get(&p.bot_id).unwrap(), &p);
    }
    #[test]
    fn old_generation_survives_serialized_restart() {
        let mut s = fixture();
        let old = encrypt_message(&s, "過去の本文").unwrap();
        let before = s.room.as_ref().unwrap().active_key_id.clone();
        s.rotate_room_key().unwrap();
        assert_ne!(s.room.as_ref().unwrap().active_key_id, before);
        let encoded = Zeroizing::new(serde_json::to_vec(&s).unwrap());
        let loaded: Secrets = serde_json::from_slice(&encoded).unwrap();
        loaded.validate().unwrap();
        assert_eq!(
            decrypt_message(
                &loaded,
                &old.content,
                s.bot_id.as_deref().unwrap(),
                s.channel_id.as_deref().unwrap()
            )
            .unwrap()
            .plaintext,
            "過去の本文"
        );
    }
    #[test]
    fn malformed_secret_key_and_duplicate_profile_are_rejected() {
        let s = fixture();
        let mut json = serde_json::to_value(&s).unwrap();
        json["signing_secret"] = serde_json::json!([1, 2]);
        assert!(serde_json::from_value::<Secrets>(json).is_err());
        let p = s.public_profile().unwrap();
        let profile = serde_json::to_string(&p).unwrap();
        let repeated = format!(
            "{{\"{}\":{},\"{}\":{}}}",
            p.bot_id, profile, p.bot_id, profile
        );
        #[derive(Deserialize)]
        struct Map(#[serde(deserialize_with = "unique_map")] BTreeMap<String, PublicProfile>);
        assert!(serde_json::from_str::<Map>(&repeated).is_err());
        let valid = format!("{{\"{}\":{}}}", p.bot_id, profile);
        let decoded: Map = serde_json::from_str(&valid).unwrap();
        assert_eq!(decoded.0.get(&p.bot_id), Some(&p));
    }
    #[cfg(windows)]
    #[test]
    fn dpapi_roundtrip_marker_absent_and_corruption_fails() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("secrets.dpapi");
        let store = SecretStore::new(&path);
        let mut s = fixture();
        s.bot_token = Some("TEST_SECRET_MARKER_NO_LEAK".into());
        store.save(&s).unwrap();
        let bytes = std::fs::read(&path).unwrap();
        assert!(!bytes
            .windows(26)
            .any(|v| v == b"TEST_SECRET_MARKER_NO_LEAK"));
        let loaded = store.load().unwrap().unwrap();
        assert_eq!(loaded.signing_secret, s.signing_secret);
        assert_eq!(loaded.bot_token, s.bot_token);
        let mut corrupted = bytes;
        let index = corrupted.len() - 1;
        corrupted[index] ^= 1;
        std::fs::write(&path, corrupted).unwrap();
        assert!(store.load().is_err());
    }
    #[cfg(not(windows))]
    #[test]
    fn no_cross_platform_plaintext_fallback() {
        assert!(matches!(
            DpapiProtector.protect(b"secret"),
            Err(SecretError::Unsupported)
        ));
    }

    #[test]
    fn atomic_replacement_failure_preserves_existing_target() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("existing-directory");
        std::fs::create_dir(&target).unwrap();
        std::fs::write(target.join("kept"), b"existing encrypted data").unwrap();
        assert!(atomic_write(&target, b"new encrypted data").is_err());
        assert_eq!(
            std::fs::read(target.join("kept")).unwrap(),
            b"existing encrypted data"
        );
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 1);
    }
}
