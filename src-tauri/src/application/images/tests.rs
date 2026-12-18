use super::*;
use crate::discord::{DiscordTransport, MessagePatch};
use std::sync::atomic::AtomicBool;

const PNG: &[u8] = include_bytes!("../../../icons/32x32.png");
const CAPTION: &str = "PRIVATE_IMAGE_CAPTION\n秘密の写真😊";

fn packet() -> Vec<u8> {
    [
        (CAPTION.len() as u16).to_be_bytes().as_slice(),
        CAPTION.as_bytes(),
        PNG,
    ]
    .concat()
}

fn row(p: &PendingSend) -> RawMessage {
    RawMessage {
        id: "178900000000000001".into(),
        channel_id: p.channel_id.clone(),
        author_id: p.sender_bot_id.clone(),
        content: p.ciphertext.clone(),
        timestamp: "2026-12-18T10:22:00Z".into(),
        edited_timestamp: None,
        nonce: None,
    }
}

struct Mock {
    row: RawMessage,
    blob: Vec<u8>,
    sent: Mutex<Vec<(String, String, Vec<u8>)>>,
    reads: AtomicUsize,
    fail_once: AtomicBool,
    history_has_image: AtomicBool,
    wait: Option<(tokio::sync::Notify, tokio::sync::Notify)>,
}

impl Mock {
    fn new(p: &PendingSend) -> Self {
        Self {
            row: row(p),
            blob: p.image.clone().unwrap(),
            sent: Mutex::new(Vec::new()),
            reads: AtomicUsize::new(0),
            fail_once: AtomicBool::new(false),
            history_has_image: AtomicBool::new(false),
            wait: None,
        }
    }
}

#[async_trait::async_trait]
impl DiscordTransport for Mock {
    async fn history(
        &self,
        _: &str,
        _: Option<&str>,
        _: u8,
    ) -> Result<Vec<RawMessage>, DiscordFailure> {
        Ok(if self.history_has_image.load(Ordering::SeqCst) {
            vec![self.row.clone()]
        } else {
            vec![]
        })
    }
    async fn message(&self, _: &str, _: &str) -> Result<Option<RawMessage>, DiscordFailure> {
        Ok(Some(self.row.clone()))
    }
    async fn send(&self, _: &str, _: &str, _: &str) -> Result<RawMessage, DiscordFailure> {
        panic!("an image must never be submitted as text")
    }
    async fn send_image(
        &self,
        channel: &str,
        manifest: &str,
        nonce: &str,
        file: Vec<u8>,
    ) -> Result<RawMessage, DiscordFailure> {
        assert_eq!(self.row.channel_id, channel);
        self.sent
            .lock()
            .unwrap()
            .push((manifest.into(), nonce.into(), file));
        if self.fail_once.swap(false, Ordering::SeqCst) {
            return Err(DiscordFailure::new(FailureKind::Network));
        }
        Ok(self.row.clone())
    }
    async fn download_image(&self, message: &RawMessage) -> Result<Vec<u8>, DiscordFailure> {
        assert_eq!(message.content, self.row.content);
        self.reads.fetch_add(1, Ordering::SeqCst);
        if let Some((start, finish)) = &self.wait {
            start.notify_one();
            finish.notified().await;
        }
        Ok(self.blob.clone())
    }
}

fn receiver(dir: &Path, sender: &Secrets) -> Arc<Core> {
    let core = Arc::new(Core::open(dir).unwrap());
    let mut secrets = Secrets::new("受信者").unwrap();
    secrets.bot_id = Some("90009".into());
    secrets.room.clone_from(&sender.room);
    secrets.channel_id.clone_from(&sender.channel_id);
    let p = sender.public_profile().unwrap();
    secrets.trusted_profiles.insert(p.bot_id.clone(), p);
    *core.secrets.lock().unwrap() = secrets;
    core
}

fn put(core: &Core, row: &RawMessage) -> String {
    core.cache
        .lock()
        .unwrap()
        .put_gateway(&row.channel_id, row)
        .unwrap();
    let snapshot = core.snapshot().unwrap();
    assert_eq!(snapshot.messages.len(), 1);
    let json = serde_json::to_string(&snapshot).unwrap();
    assert!(!json.contains(CAPTION) && !json.contains("PRIVATE_IMAGE_CAPTION"));
    assert!(!json.contains(&row.content));
    snapshot.messages[0].image_id.clone().unwrap()
}

#[tokio::test]
async fn two_bots_preview_original_offline_reopen_and_plaintext_only_on_explicit_save() {
    let dir = tempfile::tempdir().unwrap();
    let s = crypto::fixture();
    let pending = prepare_send(&s, &packet()).unwrap();
    let mock = Arc::new(Mock::new(&pending));
    let core = receiver(dir.path(), &s);
    let engine = SyncEngine::new(pending.channel_id.clone(), mock.clone(), core.cache.clone());
    let img = put(&core, &mock.row);
    let id = &mock.row.id;
    assert!(core
        .read_image(id, "wrong", false, Some(&engine))
        .await
        .is_err());
    assert_eq!(mock.reads.load(Ordering::SeqCst), 0);
    let result = core
        .read_image(id, &img, false, Some(&engine))
        .await
        .unwrap();
    assert_eq!(result.kind, media::Kind::Png);
    let (caption, preview) = media::split(&result.packet).unwrap();
    assert_eq!(caption, CAPTION);
    assert!(media::decode(preview).is_ok());
    let original = core.read_image(id, &img, true, None).await.unwrap();
    assert_eq!(original.packet.as_slice(), packet());
    assert_eq!(mock.reads.load(Ordering::SeqCst), 1);
    let inspect = |path: &Path| {
        let data = std::fs::read(path).unwrap();
        for marker in [CAPTION.as_bytes(), PNG] {
            assert!(!data.windows(marker.len()).any(|slice| slice == marker));
        }
    };
    // Windows byte-range locks on the SQLite shared-memory index and
    // profile.lock remain in force until the connection and Core close.
    inspect(&dir.path().join("ciphertext.sqlite3"));
    inspect(&dir.path().join("ciphertext.sqlite3-wal"));
    drop(engine);
    drop(core);
    for file in std::fs::read_dir(dir.path()).unwrap() {
        inspect(&file.unwrap().path());
    }
    let core = receiver(dir.path(), &s);
    let snapshot = core.snapshot().unwrap();
    assert_eq!(snapshot.messages[0].image_id.as_deref(), Some(img.as_str()));
    let original = core.read_image(id, &img, true, None).await.unwrap();
    let path = dir.path().join("写真.png");
    assert!(write_original(&dir.path().join("bad.exe"), &original).is_err());
    assert!(write_original(&dir.path().join("note.txt:photo.png"), &original).is_err());
    assert!(!dir.path().join("note.txt").exists());
    write_original(&path, &original).unwrap();
    assert_eq!(std::fs::read(&path).unwrap(), PNG);
    assert!(write_original(&path, &original).is_err());
}

#[tokio::test]
async fn failure_restart_and_exact_retry_do_not_fall_back_to_a_text_post() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("cache.db");
    let s = crypto::fixture();
    let p = prepare_send(&s, &packet()).unwrap();
    let mock = Arc::new(Mock::new(&p));
    mock.fail_once.store(true, Ordering::SeqCst);
    let logical = &p.logical_message_id;
    {
        let cache = Arc::new(Mutex::new(Cache::open(&path).unwrap()));
        let engine = SyncEngine::new(p.channel_id.clone(), mock.clone(), cache);
        assert!(engine.send(p.clone()).await.is_err());
    }
    let cache = Arc::new(Mutex::new(Cache::open(&path).unwrap()));
    let engine = SyncEngine::new(p.channel_id.clone(), mock.clone(), cache.clone());
    let mut parts = cache.lock().unwrap().batch(&p.channel_id, logical).unwrap();
    assert_eq!(parts[0].state, SendState::Unknown);
    verify_retry(&s, &parts).unwrap();
    parts[0].image.as_mut().unwrap()[0] ^= 1;
    assert!(verify_retry(&s, &parts).is_err());
    assert!(engine.send(parts.remove(0)).await.is_err());
    engine.retry(logical).await.unwrap();
    let sent = mock.sent.lock().unwrap();
    assert_eq!(sent.len(), 2);
    assert_eq!(sent[0], sent[1]);
    assert_eq!(
        sent[0],
        (
            p.ciphertext.clone(),
            p.discord_request_nonce,
            p.image.unwrap()
        )
    );
    let mut cache = cache.lock().unwrap();
    assert_eq!(
        cache.batch(&p.channel_id, logical).unwrap()[0].state,
        SendState::Sent
    );
    cache.delete(&p.channel_id, &mock.row.id).unwrap();
    assert!(cache.image(&p.ciphertext).unwrap().is_none());
    assert!(cache.messages(&p.channel_id, None, 100).unwrap().is_empty());
}

#[tokio::test]
async fn history_already_contains_the_file_after_lost_response() {
    let s = crypto::fixture();
    let p = prepare_send(&s, &packet()).unwrap();
    let mock = Arc::new(Mock::new(&p));
    mock.fail_once.store(true, Ordering::SeqCst);
    let cache = Arc::new(Mutex::new(Cache::memory().unwrap()));
    let engine = SyncEngine::new(p.channel_id.clone(), mock.clone(), cache.clone());
    assert!(engine.send(p.clone()).await.is_err());
    mock.history_has_image.store(true, Ordering::SeqCst);
    engine.retry(&p.logical_message_id).await.unwrap();
    assert_eq!(mock.sent.lock().unwrap().len(), 1);
    engine
        .apply_event(DiscordEvent::Create(mock.row.clone()))
        .await
        .unwrap();
    assert_eq!(
        cache
            .lock()
            .unwrap()
            .messages(&p.channel_id, None, 20)
            .unwrap()
            .len(),
        1
    );
    assert!(cache
        .lock()
        .unwrap()
        .summaries(&p.channel_id, None)
        .unwrap()
        .is_empty());
}

#[tokio::test]
async fn attachment_only_edits_and_removals_invalidate_the_preview_without_reusing_the_old_file() {
    let dir = tempfile::tempdir().unwrap();
    let s = crypto::fixture();
    let original = prepare_send(&s, &packet()).unwrap();
    let next = prepare_send(&s, &packet()).unwrap();
    let mock = Arc::new(Mock::new(&original));
    let core = receiver(dir.path(), &s);
    let engine = SyncEngine::new(
        original.channel_id.clone(),
        mock.clone(),
        core.cache.clone(),
    );
    let id = &mock.row.id;
    let img = put(&core, &mock.row);
    core.read_image(id, &img, false, Some(&engine))
        .await
        .unwrap();
    let mut patch = MessagePatch {
        id: id.clone(),
        channel_id: original.channel_id.clone(),
        content: None,
        image_manifest: None,
        edited_timestamp: None,
    };
    engine
        .apply_event(DiscordEvent::Update(patch.clone()))
        .await
        .unwrap();
    assert!(core.read_image(id, &img, true, None).await.is_ok());
    patch.image_manifest = Some(next.ciphertext.clone());
    engine
        .apply_event(DiscordEvent::Update(patch.clone()))
        .await
        .unwrap();
    let new_img = core.snapshot().unwrap().messages[0]
        .image_id
        .clone()
        .unwrap();
    assert_ne!(img, new_img);
    assert!(core.read_image(id, &img, true, None).await.is_err());
    assert!(core
        .cache
        .lock()
        .unwrap()
        .image(&original.ciphertext)
        .unwrap()
        .is_none());
    patch.image_manifest = Some(String::new());
    engine
        .apply_event(DiscordEvent::Update(patch))
        .await
        .unwrap();
    assert!(core.snapshot().unwrap().messages.is_empty());
    assert!(core
        .read_image(id, &new_img, false, Some(&engine))
        .await
        .is_err());
    assert_eq!(mock.reads.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn in_flight_download_cannot_restore_a_deleted_message() {
    let dir = tempfile::tempdir().unwrap();
    let s = crypto::fixture();
    let p = prepare_send(&s, &packet()).unwrap();
    let mut mock = Mock::new(&p);
    mock.wait = Some(Default::default());
    let mock = Arc::new(mock);
    let core = receiver(dir.path(), &s);
    let engine = SyncEngine::new(p.channel_id.clone(), mock.clone(), core.cache.clone());
    let id = &mock.row.id;
    let token = put(&core, &mock.row);
    let (started, finish) = mock.wait.as_ref().unwrap();
    let (read, ()) = tokio::join!(core.read_image(id, &token, false, Some(&engine)), async {
        started.notified().await;
        core.cache
            .lock()
            .unwrap()
            .delete(&p.channel_id, id)
            .unwrap();
        finish.notify_one();
    });
    assert!(read.is_err());
    assert!(core
        .cache
        .lock()
        .unwrap()
        .image(&p.ciphertext)
        .unwrap()
        .is_none());
    assert!(core.snapshot().unwrap().messages.is_empty());
}

#[tokio::test]
async fn untrusted_missing_key_and_tampered_files_are_not_displayed_or_persisted() {
    let dir = tempfile::tempdir().unwrap();
    let s = crypto::fixture();
    let p = prepare_send(&s, &packet()).unwrap();
    let mut mock = Mock::new(&p);
    mock.blob[1] ^= 1;
    let mock = Arc::new(mock);
    let core = receiver(dir.path(), &s);
    let engine = SyncEngine::new(p.channel_id.clone(), mock.clone(), core.cache.clone());
    let token = put(&core, &mock.row);
    let id = &mock.row.id;
    assert!(core
        .read_image(id, &token, false, Some(&engine))
        .await
        .is_err());
    assert!(core
        .cache
        .lock()
        .unwrap()
        .image(&p.ciphertext)
        .unwrap()
        .is_none());
    core.secrets
        .lock()
        .unwrap()
        .room
        .as_mut()
        .unwrap()
        .keys
        .clear();
    assert!(core.snapshot().unwrap().messages[0].image_id.is_none());
    assert!(core
        .read_image(id, &token, false, Some(&engine))
        .await
        .is_err());
    core.secrets.lock().unwrap().trusted_profiles.clear();
    let snapshot = core.snapshot().unwrap();
    assert!(snapshot.messages[0].error.is_some());
    assert!(core
        .read_image(id, &token, false, Some(&engine))
        .await
        .is_err());
    assert_eq!(mock.reads.load(Ordering::SeqCst), 1);
}

#[test]
fn no_pending_entry_for_invalid_files_and_no_fallback_when_the_blob_is_missing() {
    let secrets = crypto::fixture();
    assert!(prepare_send(&secrets, b"\0\0<svg/>").is_err());
    let mut p = prepare_send(&secrets, &[b"\0\0".as_slice(), PNG].concat()).unwrap();
    p.image = None;
    assert!(Cache::check_batch(&[p.clone()]).is_err());
    assert!(verify_retry(&secrets, &[p]).is_err());
}
