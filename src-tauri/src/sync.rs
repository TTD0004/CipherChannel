//! Synchronization is independent of the GUI and verified with a mock transport.
use crate::{
    cache::{snowflake_cmp, Cache, PendingSend, SendState},
    discord::{parse_id, DiscordEvent, DiscordFailure, DiscordTransport, FailureKind, RawMessage},
};
use serde::Serialize;
use std::{
    collections::BTreeSet,
    sync::{Arc, Mutex, MutexGuard},
};

#[derive(Clone, Serialize)]
pub struct HistoryPage {
    pub messages: Vec<RawMessage>,
    pub before: Option<String>,
    pub has_more: bool,
}
pub struct SyncEngine {
    channel_id: String,
    transport: Arc<dyn DiscordTransport>,
    cache: Arc<Mutex<Cache>>,
    sync_gate: tokio::sync::Mutex<()>,
    send_gate: tokio::sync::Mutex<()>,
    visible: Mutex<BTreeSet<String>>,
    history_before: Mutex<Option<String>>,
}
impl SyncEngine {
    pub fn new(
        channel_id: String,
        transport: Arc<dyn DiscordTransport>,
        cache: Arc<Mutex<Cache>>,
    ) -> Self {
        Self {
            channel_id,
            transport,
            cache,
            sync_gate: tokio::sync::Mutex::new(()),
            send_gate: tokio::sync::Mutex::new(()),
            visible: Mutex::new(BTreeSet::new()),
            history_before: Mutex::new(None),
        }
    }
    fn cache(&self) -> Result<MutexGuard<'_, Cache>, DiscordFailure> {
        self.cache
            .lock()
            .map_err(|_| DiscordFailure::new(FailureKind::Storage))
    }
    pub fn history_cursor(&self) -> Option<String> {
        self.history_before.lock().ok().and_then(|v| v.clone())
    }
    pub fn mark_visible(&self, ids: &[String]) {
        if let Ok(mut visible) = self.visible.lock() {
            visible.extend(ids.iter().cloned());
        }
    }
    /// Run after Gateway READY/RESUMED and at startup. Keep consuming message events concurrently.
    /// Only a fully traversed gap commits a new checkpoint; events NEVER advance it.
    pub async fn synchronize(&self) -> Result<(), DiscordFailure> {
        let _guard = self.sync_gate.lock().await;
        parse_id(&self.channel_id)?;
        let (checkpoint, cached) = {
            let cache = self.cache()?;
            (
                cache.checkpoint(&self.channel_id)?,
                cache.messages(&self.channel_id, None, 100)?,
            )
        };
        self.mark_visible(&cached.into_iter().map(|m| m.id).collect::<Vec<_>>());
        let mut before: Option<String> = None;
        let mut newest: Option<String> = None;
        loop {
            let epoch = self.cache()?.epoch();
            let page = self
                .transport
                .history(&self.channel_id, before.as_deref(), 100)
                .await?;
            validate_page(&self.channel_id, &page, before.as_deref())?;
            if page.is_empty() {
                break;
            }
            let oldest = page
                .iter()
                .map(|m| m.id.as_str())
                .min_by(|a, b| snowflake_cmp(a, b))
                .unwrap()
                .to_owned();
            if newest.is_none() {
                newest = page
                    .iter()
                    .map(|m| m.id.as_str())
                    .max_by(|a, b| snowflake_cmp(a, b))
                    .map(str::to_owned);
            }
            let reached = checkpoint
                .as_ref()
                .is_some_and(|target| snowflake_cmp(&oldest, target).is_le());
            {
                let mut cache = self.cache()?;
                for message in &page {
                    cache.put_rest(&self.channel_id, message, epoch)?;
                }
            }
            if self
                .history_cursor()
                .as_ref()
                .is_none_or(|current| snowflake_cmp(&oldest, current).is_lt())
            {
                *self
                    .history_before
                    .lock()
                    .map_err(|_| DiscordFailure::new(FailureKind::Storage))? = Some(oldest.clone());
            }
            if checkpoint.is_none() || reached || page.len() < 100 {
                break;
            }
            before = Some(oldest);
        }
        // Persisting is deliberately last: network failure leaves the previous anchor intact.
        if let Some(newest) = newest {
            self.cache()?.set_checkpoint(&self.channel_id, &newest)?;
        }
        let latest = self.cache()?.messages(&self.channel_id, None, 100)?;
        self.mark_visible(&latest.into_iter().map(|m| m.id).collect::<Vec<_>>());
        let visible = self
            .visible
            .lock()
            .map_err(|_| DiscordFailure::new(FailureKind::Storage))?
            .iter()
            .cloned()
            .collect::<Vec<_>>();
        self.reconcile_ids(&visible).await
    }
    /// Direct GET checks find edits and deletions older than the reconnect gap.
    pub async fn reconcile_ids(&self, ids: &[String]) -> Result<(), DiscordFailure> {
        for id in ids {
            let epoch = self.cache()?.epoch();
            match self.transport.message(&self.channel_id, id).await? {
                Some(message) => {
                    self.cache()?.put_rest(&self.channel_id, &message, epoch)?;
                }
                None => {
                    self.cache()?.delete_rest(&self.channel_id, id, epoch)?;
                }
            }
        }
        Ok(())
    }
    pub async fn load_older(&self, before: &str) -> Result<HistoryPage, DiscordFailure> {
        parse_id(before)?;
        let _guard = self.sync_gate.lock().await;
        let epoch = self.cache()?.epoch();
        let page = self
            .transport
            .history(&self.channel_id, Some(before), 100)
            .await?;
        validate_page(&self.channel_id, &page, Some(before))?;
        let oldest = page
            .iter()
            .map(|m| m.id.as_str())
            .min_by(|a, b| snowflake_cmp(a, b))
            .map(str::to_owned);
        let mut messages = Vec::new();
        {
            let mut cache = self.cache()?;
            for message in &page {
                cache.put_rest(&self.channel_id, message, epoch)?;
                if let Some(current) = cache.get(&self.channel_id, &message.id)? {
                    messages.push(current);
                }
            }
        }
        messages.sort_by(|a, b| snowflake_cmp(&a.id, &b.id));
        self.mark_visible(&messages.iter().map(|m| m.id.clone()).collect::<Vec<_>>());
        if let Some(oldest) = &oldest {
            *self
                .history_before
                .lock()
                .map_err(|_| DiscordFailure::new(FailureKind::Storage))? = Some(oldest.clone());
        }
        Ok(HistoryPage {
            messages,
            before: oldest,
            has_more: page.len() == 100,
        })
    }
    /// State/Ready events are handled by the single application connection owner.
    pub async fn apply_event(&self, event: DiscordEvent) -> Result<(), DiscordFailure> {
        match event {
            DiscordEvent::Create(message) => {
                self.cache()?.put_gateway(&self.channel_id, &message)?;
            }
            DiscordEvent::Update(patch) if patch.channel_id == self.channel_id => {
                if patch.content.is_none() && patch.image_manifest.is_none() {
                    return Ok(());
                }
                let existed = self.cache()?.get(&self.channel_id, &patch.id)?.is_some();
                self.cache()?.apply_patch(&self.channel_id, &patch)?;
                if !existed {
                    let epoch = self.cache()?.epoch();
                    if let Some(message) =
                        self.transport.message(&self.channel_id, &patch.id).await?
                    {
                        self.cache()?.put_rest(&self.channel_id, &message, epoch)?;
                    }
                }
            }
            DiscordEvent::Delete { channel_id, id } if channel_id == self.channel_id => {
                self.cache()?.delete(&self.channel_id, &id)?
            }
            DiscordEvent::DeleteBulk { channel_id, ids } if channel_id == self.channel_id => {
                let mut cache = self.cache()?;
                for id in ids {
                    cache.delete(&self.channel_id, &id)?;
                }
            }
            _ => {}
        }
        Ok(())
    }
    pub async fn send(&self, pending: PendingSend) -> Result<RawMessage, DiscordFailure> {
        self.send_batch(vec![pending]).await
    }
    pub(crate) async fn download_image(&self, row: &RawMessage) -> Result<Vec<u8>, DiscordFailure> {
        if row.channel_id != self.channel_id
            || crate::crypto::photo::file_size(&row.content).is_none()
        {
            return Err(DiscordFailure::new(FailureKind::InvalidImage));
        }
        self.transport.download_image(row).await
    }
    pub async fn send_batch(
        &self,
        mut parts: Vec<PendingSend>,
    ) -> Result<RawMessage, DiscordFailure> {
        let _guard = self.send_gate.lock().await;
        let now = chrono::Utc::now().timestamp();
        for part in &mut parts {
            if part.channel_id != self.channel_id {
                return Err(DiscordFailure::new(FailureKind::InvalidInput));
            }
            part.created_at = now;
            part.state = SendState::Queued;
            part.discord_message_id = None;
        }
        self.cache()?.save_batch(&parts)?;
        self.post_remaining(parts).await
    }
    /// Explicit retry only. Keep confirmed pieces and use the exact original
    /// ciphertext and Discord request nonce for every outstanding position.
    pub async fn retry(&self, logical_id: &str) -> Result<RawMessage, DiscordFailure> {
        let _guard = self.send_gate.lock().await;
        let summary = self
            .cache()?
            .summaries(&self.channel_id, Some(logical_id))?
            .pop()
            .ok_or_else(|| DiscordFailure::new(FailureKind::NotFound))?;
        if summary.state != SendState::Sent && !summary.can_retry(chrono::Utc::now().timestamp()) {
            return Err(DiscordFailure::new(FailureKind::StalePending));
        }
        let parts = self.cache()?.batch(&self.channel_id, logical_id)?;
        Cache::check_batch(&parts)?;
        // A lost HTTP response may have been delivered while the Gateway was
        // offline. Check the latest page once before an explicit retry. Only
        // matching posts from the same Bot may confirm this group.
        if summary.state == SendState::Unknown {
            let epoch = self.cache()?.epoch();
            let page = self.transport.history(&self.channel_id, None, 100).await?;
            validate_page(&self.channel_id, &page, None)?;
            let mut cache = self.cache()?;
            for message in page {
                if message.author_id == summary.sender_bot_id
                    && parts
                        .iter()
                        .any(|p| p.state == SendState::Unknown && p.ciphertext == message.content)
                {
                    cache.put_rest(&self.channel_id, &message, epoch)?;
                }
            }
            if !summary.can_retry(chrono::Utc::now().timestamp()) {
                return Err(DiscordFailure::new(FailureKind::StalePending));
            }
        }
        self.post_remaining(parts).await
    }
    async fn post_remaining(&self, parts: Vec<PendingSend>) -> Result<RawMessage, DiscordFailure> {
        let id = parts
            .first()
            .ok_or_else(|| DiscordFailure::new(FailureKind::InvalidInput))?
            .logical_message_id
            .clone();
        let mut last = None;
        for part in parts {
            // Atomic claim also skips late confirmations that arrived while a
            // different part was in flight. Stop on the first unresolved send.
            if part.state == SendState::Sent
                || !self
                    .cache()?
                    .update_pending(&id, part.part_index, SendState::Sending, None)?
            {
                continue;
            }
            let index = part.part_index;
            match self.post_existing(part).await {
                Ok(message) => last = Some(message),
                Err(error) => {
                    let state = if matches!(
                        error.kind,
                        FailureKind::Network
                            | FailureKind::RateLimited
                            | FailureKind::Fatal
                            | FailureKind::Storage
                    ) {
                        SendState::Unknown
                    } else {
                        SendState::Failed
                    };
                    let mut cache = self.cache()?;
                    if cache.update_pending(&id, index, state, None)? {
                        return Err(error);
                    }
                    // A matching Gateway echo already confirmed this position.
                    // Subsequent queued positions have never been attempted.
                    last = cache
                        .batch(&self.channel_id, &id)?
                        .into_iter()
                        .find(|p| p.part_index == index && p.state == SendState::Sent)
                        .and_then(|p| p.discord_message_id)
                        .and_then(|message_id| {
                            cache.get(&self.channel_id, &message_id).ok().flatten()
                        });
                    if last.is_none() {
                        return Err(error);
                    }
                }
            }
        }
        if let Some(message) = last {
            return Ok(message);
        }
        let cache = self.cache()?;
        let message_id = cache
            .batch(&self.channel_id, &id)?
            .last()
            .and_then(|p| p.discord_message_id.clone())
            .ok_or_else(|| DiscordFailure::new(FailureKind::NotFound))?;
        cache
            .get(&self.channel_id, &message_id)?
            .ok_or_else(|| DiscordFailure::new(FailureKind::NotFound))
    }
    async fn post_existing(&self, pending: PendingSend) -> Result<RawMessage, DiscordFailure> {
        let epoch = self.cache()?.epoch();
        let message = match pending.image {
            Some(blob) => {
                self.transport
                    .send_image(
                        &self.channel_id,
                        &pending.ciphertext,
                        &pending.discord_request_nonce,
                        blob,
                    )
                    .await?
            }
            None => {
                self.transport
                    .send(
                        &self.channel_id,
                        &pending.ciphertext,
                        &pending.discord_request_nonce,
                    )
                    .await?
            }
        };
        if message.channel_id != self.channel_id
            || message.author_id != pending.sender_bot_id
            || message.content != pending.ciphertext
        {
            return Err(DiscordFailure::new(FailureKind::Fatal));
        }
        let mut cache = self.cache()?;
        cache.put_rest(&self.channel_id, &message, epoch)?;
        cache.update_pending(
            &pending.logical_message_id,
            pending.part_index,
            SendState::Sent,
            Some(&message.id),
        )?;
        Ok(message)
    }
}
fn validate_page(
    channel: &str,
    page: &[RawMessage],
    before: Option<&str>,
) -> Result<(), DiscordFailure> {
    if page.len() > 100 {
        return Err(DiscordFailure::new(FailureKind::Fatal));
    }
    let mut seen = BTreeSet::new();
    for message in page {
        parse_id(&message.id)?;
        if message.channel_id != channel
            || !seen.insert(&message.id)
            || before.is_some_and(|b| snowflake_cmp(&message.id, b).is_ge())
        {
            return Err(DiscordFailure::new(FailureKind::Fatal));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::discord::MessagePatch;
    use async_trait::async_trait;
    struct MockTransport {
        messages: Mutex<Vec<RawMessage>>,
        calls: Mutex<usize>,
        fail_page: Option<usize>,
        fail_send_number: Option<usize>,
        send_error: Mutex<Option<FailureKind>>,
        sent: Mutex<Vec<(String, String)>>,
        barrier: Option<(Arc<tokio::sync::Notify>, Arc<tokio::sync::Notify>)>,
    }
    fn raw(id: u64) -> RawMessage {
        RawMessage {
            id: id.to_string(),
            channel_id: "100".into(),
            author_id: if id.is_multiple_of(2) {
                "200".into()
            } else {
                "201".into()
            },
            content: format!("CC1.encrypted-{id}"),
            timestamp: "2026-01-01T00:00:00Z".into(),
            edited_timestamp: None,
            nonce: None,
        }
    }
    impl MockTransport {
        fn new(messages: Vec<RawMessage>) -> Self {
            Self {
                messages: Mutex::new(messages),
                calls: Mutex::new(0),
                fail_page: None,
                fail_send_number: None,
                send_error: Mutex::new(None),
                sent: Mutex::new(Vec::new()),
                barrier: None,
            }
        }
    }
    #[async_trait]
    impl DiscordTransport for MockTransport {
        async fn history(
            &self,
            _: &str,
            before: Option<&str>,
            limit: u8,
        ) -> Result<Vec<RawMessage>, DiscordFailure> {
            let call = {
                let mut calls = self.calls.lock().unwrap();
                *calls += 1;
                *calls
            };
            if self.fail_page == Some(call) {
                return Err(DiscordFailure::new(FailureKind::Network));
            }
            let mut rows = self
                .messages
                .lock()
                .unwrap()
                .iter()
                .filter(|m| before.is_none_or(|b| snowflake_cmp(&m.id, b).is_lt()))
                .cloned()
                .collect::<Vec<_>>();
            rows.sort_by(|a, b| snowflake_cmp(&b.id, &a.id));
            rows.truncate(limit as usize);
            if call == 1 {
                if let Some((started, release)) = &self.barrier {
                    started.notify_one();
                    release.notified().await;
                }
            }
            Ok(rows)
        }
        async fn message(&self, _: &str, id: &str) -> Result<Option<RawMessage>, DiscordFailure> {
            Ok(self
                .messages
                .lock()
                .unwrap()
                .iter()
                .find(|m| m.id == id)
                .cloned())
        }
        async fn send(
            &self,
            _: &str,
            ciphertext: &str,
            nonce: &str,
        ) -> Result<RawMessage, DiscordFailure> {
            let attempt = {
                let mut sent = self.sent.lock().unwrap();
                sent.push((ciphertext.into(), nonce.into()));
                sent.len()
            };
            if self.fail_send_number == Some(attempt) {
                return Err(DiscordFailure::new(FailureKind::Network));
            }
            if let Some(kind) = *self.send_error.lock().unwrap() {
                return Err(DiscordFailure::new(kind));
            }
            let mut message = raw(998 + attempt as u64);
            message.author_id = "200".into();
            message.content = ciphertext.into();
            message.nonce = Some(nonce.into());
            self.messages.lock().unwrap().push(message.clone());
            Ok(message)
        }
    }
    fn setup(transport: Arc<MockTransport>) -> (SyncEngine, Arc<Mutex<Cache>>) {
        let cache = Arc::new(Mutex::new(Cache::memory().unwrap()));
        (
            SyncEngine::new("100".into(), transport, cache.clone()),
            cache,
        )
    }
    fn make_batch() -> (crate::secrets::Secrets, Vec<PendingSend>) {
        let mut sender = crate::crypto::fixture();
        sender.bot_id = Some("200".into());
        sender.channel_id = Some("100".into());
        sender.room.as_mut().unwrap().channel_id = "100".into();
        let body = "PRIVATE_SPLIT_DRAFT".repeat(36);
        let posts =
            crate::crypto::prepare_posts(&sender, &body, crate::crypto::MessageFormat::English)
                .unwrap();
        assert_eq!(posts.len(), 3);
        (
            sender,
            PendingSend::from_posts(posts, "100", "200").unwrap(),
        )
    }

    #[tokio::test]
    async fn mid_send_failure_persists_remaining_posts_for_a_single_explicit_retry_after_restart() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("outbox.sqlite3");
        let (sender, parts) = make_batch();
        let id = &parts[0].logical_message_id;
        let mut transport = MockTransport::new(vec![]);
        transport.fail_send_number = Some(2);
        let transport = Arc::new(transport);
        {
            let cache = Arc::new(Mutex::new(Cache::open(&path).unwrap()));
            let engine = SyncEngine::new("100".into(), transport.clone(), cache.clone());
            assert!(engine.send_batch(parts.clone()).await.is_err());
            assert_eq!(transport.sent.lock().unwrap().len(), 2);
            let cache = cache.lock().unwrap();
            let outstanding = cache.summaries("100", None).unwrap();
            assert_eq!(outstanding.len(), 1);
            let summary = &outstanding[0];
            assert_eq!(
                (summary.sent, summary.total, summary.state),
                (1, 3, SendState::Unknown)
            );
            assert!(summary.can_retry(summary.created_at + 120));
            assert!(!summary.can_retry(summary.created_at + 121));
            let stored = cache.batch("100", id).unwrap();
            assert_eq!(
                stored.iter().map(|p| p.state).collect::<Vec<_>>(),
                [SendState::Sent, SendState::Unknown, SendState::Queued]
            );
            for (old, new) in parts.iter().zip(stored.iter()) {
                assert_eq!(old.ciphertext, new.ciphertext);
                assert_eq!(old.discord_request_nonce, new.discord_request_nonce);
            }
        }
        {
            let cache = Arc::new(Mutex::new(Cache::open(&path).unwrap()));
            let engine = SyncEngine::new("100".into(), transport.clone(), cache.clone());
            engine.synchronize().await.unwrap();
            assert_eq!(transport.sent.lock().unwrap().len(), 2);
            engine.retry(id).await.unwrap();
            engine.retry(id).await.unwrap();
            let attempts = transport.sent.lock().unwrap();
            assert_eq!(attempts.len(), 4);
            for (request, original) in attempts.iter().zip([0, 1, 1, 2]) {
                assert_eq!(request.0, parts[original].ciphertext);
                assert_eq!(request.1, parts[original].discord_request_nonce);
            }
            let cache = cache.lock().unwrap();
            assert!(cache.summaries("100", None).unwrap().is_empty());
            let summary = cache.summaries("100", Some(id)).unwrap().pop().unwrap();
            assert_eq!((summary.sent, summary.state), (3, SendState::Sent));
            let mut rows = cache.messages("100", None, 100).unwrap().into_iter();
            let read = |row: RawMessage| {
                crate::crypto::verify_post(&sender, &row.content, &row.author_id, &row.channel_id)
                    .unwrap()
            };
            let mut group = crate::crypto::Assembly::new(read(rows.next().unwrap()));
            for row in rows {
                group.insert(read(row)).unwrap();
            }
            assert_eq!(
                group.finish(&sender).unwrap().plaintext,
                "PRIVATE_SPLIT_DRAFT".repeat(36)
            );
        }
        for file in std::fs::read_dir(directory.path()).unwrap() {
            assert!(
                !String::from_utf8_lossy(&std::fs::read(file.unwrap().path()).unwrap())
                    .contains("PRIVATE_SPLIT_DRAFT")
            );
        }
    }

    #[tokio::test]
    async fn explicit_retry_checks_missing_http_ack_in_history_before_sending() {
        let (_, parts) = make_batch();
        let mut transport = MockTransport::new(vec![]);
        transport.fail_send_number = Some(2);
        let transport = Arc::new(transport);
        let (engine, cache) = setup(transport.clone());
        assert!(engine.send_batch(parts.clone()).await.is_err());
        // No Gateway event. History has the second post but no request nonce.
        let mut delivered = raw(1000);
        delivered.content = parts[1].ciphertext.clone();
        delivered.nonce = None;
        transport.messages.lock().unwrap().push(delivered);
        engine.retry(&parts[0].logical_message_id).await.unwrap();
        let attempts = transport.sent.lock().unwrap();
        assert_eq!(attempts.len(), 3);
        assert_eq!(attempts[2].0, parts[2].ciphertext);
        assert_eq!(*transport.calls.lock().unwrap(), 1);
        assert!(cache
            .lock()
            .unwrap()
            .summaries("100", None)
            .unwrap()
            .is_empty());
    }

    #[tokio::test]
    async fn late_echo_updates_just_one_position_and_does_not_auto_post_the_tail() {
        let (_, parts) = make_batch();
        let mut transport = MockTransport::new(vec![]);
        transport.fail_send_number = Some(2);
        let transport = Arc::new(transport);
        let (engine, cache) = setup(transport.clone());
        assert!(engine.send_batch(parts.clone()).await.is_err());
        let mut echo = raw(1000);
        echo.content = parts[1].ciphertext.clone();
        echo.nonce = None;
        engine
            .apply_event(DiscordEvent::Create(echo.clone()))
            .await
            .unwrap();
        engine
            .apply_event(DiscordEvent::Create(echo))
            .await
            .unwrap();
        let summary = cache
            .lock()
            .unwrap()
            .summaries("100", None)
            .unwrap()
            .pop()
            .unwrap();
        assert_eq!(
            (summary.sent, summary.total, summary.state),
            (2, 3, SendState::Queued)
        );
        assert_eq!(transport.sent.lock().unwrap().len(), 2);
        engine.retry(&parts[0].logical_message_id).await.unwrap();
        let attempts = transport.sent.lock().unwrap();
        assert_eq!(attempts.len(), 3);
        assert_eq!(attempts[2].0, parts[2].ciphertext);
    }

    #[tokio::test]
    async fn invalid_final_part_or_storage_collision_prevents_all_network_requests() {
        let transport = Arc::new(MockTransport::new(vec![]));
        let (engine, cache) = setup(transport.clone());
        let (_, parts) = make_batch();
        let mut invalid = parts.clone();
        invalid[2].ciphertext = "not encrypted".into();
        assert!(engine.send_batch(invalid).await.is_err());
        let mut invalid = parts.clone();
        invalid.swap(1, 2);
        assert!(engine.send_batch(invalid).await.is_err());
        let mut invalid = parts.clone();
        invalid[2].discord_request_nonce = parts[0].discord_request_nonce.clone();
        assert!(engine.send_batch(invalid).await.is_err());
        let mut invalid = parts.clone();
        invalid.pop();
        assert!(engine.send_batch(invalid).await.is_err());
        cache
            .lock()
            .unwrap()
            .save_pending(&PendingSend::new(
                "other".into(),
                "100".into(),
                "200".into(),
                "CC1.other".into(),
                parts[2].discord_request_nonce.clone(),
            ))
            .unwrap();
        assert!(engine.send_batch(parts.clone()).await.is_err());
        assert!(cache
            .lock()
            .unwrap()
            .batch("100", &parts[0].logical_message_id)
            .unwrap()
            .is_empty());
        assert!(transport.sent.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn reconnect_fills_over_250_messages_from_two_bots_without_gaps() {
        let transport = Arc::new(MockTransport::new((1..=351).map(raw).collect()));
        let (engine, cache) = setup(transport.clone());
        cache.lock().unwrap().put_gateway("100", &raw(1)).unwrap();
        cache.lock().unwrap().set_checkpoint("100", "1").unwrap();
        engine.synchronize().await.unwrap();
        let messages = cache.lock().unwrap().messages("100", None, 1000).unwrap();
        assert_eq!(messages.len(), 351);
        assert_eq!(
            cache.lock().unwrap().checkpoint("100").unwrap(),
            Some("351".into())
        );
        assert_eq!(*transport.calls.lock().unwrap(), 4);
        assert!(messages.iter().any(|m| m.author_id == "200"));
        assert!(messages.iter().any(|m| m.author_id == "201"));
    }
    #[tokio::test]
    async fn failed_gap_does_not_advance_checkpoint() {
        let mut transport = MockTransport::new((1..=351).map(raw).collect());
        transport.fail_page = Some(2);
        let (engine, cache) = setup(Arc::new(transport));
        cache.lock().unwrap().set_checkpoint("100", "1").unwrap();
        assert!(engine.synchronize().await.is_err());
        assert_eq!(
            cache.lock().unwrap().checkpoint("100").unwrap(),
            Some("1".into())
        );
    }
    #[tokio::test]
    async fn rest_and_gateway_both_arrival_orders_deduplicate_and_bulk_delete() {
        let (engine, cache) = setup(Arc::new(MockTransport::new(vec![raw(1), raw(2)])));
        engine
            .apply_event(DiscordEvent::Create(raw(1)))
            .await
            .unwrap();
        engine.synchronize().await.unwrap();
        engine
            .apply_event(DiscordEvent::Create(raw(2)))
            .await
            .unwrap();
        assert_eq!(
            cache
                .lock()
                .unwrap()
                .messages("100", None, 100)
                .unwrap()
                .len(),
            2
        );
        engine
            .apply_event(DiscordEvent::Update(MessagePatch {
                image_manifest: None,
                id: "1".into(),
                channel_id: "100".into(),
                content: None,
                edited_timestamp: None,
            }))
            .await
            .unwrap();
        assert!(cache.lock().unwrap().get("100", "1").unwrap().is_some());
        engine
            .apply_event(DiscordEvent::DeleteBulk {
                channel_id: "100".into(),
                ids: vec!["1".into(), "2".into()],
            })
            .await
            .unwrap();
        engine.synchronize().await.unwrap();
        assert!(cache
            .lock()
            .unwrap()
            .messages("100", None, 100)
            .unwrap()
            .is_empty());
    }
    #[tokio::test]
    async fn previously_displayed_old_edits_and_deletes_are_reconciled() {
        let transport = Arc::new(MockTransport::new((1..=250).map(raw).collect()));
        let (engine, cache) = setup(transport.clone());
        cache.lock().unwrap().put_gateway("100", &raw(1)).unwrap();
        cache.lock().unwrap().put_gateway("100", &raw(2)).unwrap();
        cache.lock().unwrap().set_checkpoint("100", "250").unwrap();
        engine.mark_visible(&["1".into(), "2".into()]);
        {
            let mut messages = transport.messages.lock().unwrap();
            messages.retain(|m| m.id != "1");
            let edited = messages.iter_mut().find(|m| m.id == "2").unwrap();
            edited.content = "CC1.edited".into();
            edited.edited_timestamp = Some("2026-01-02T00:00:00Z".into());
        }
        engine.synchronize().await.unwrap();
        assert!(cache.lock().unwrap().get("100", "1").unwrap().is_none());
        assert_eq!(
            cache
                .lock()
                .unwrap()
                .get("100", "2")
                .unwrap()
                .unwrap()
                .content,
            "CC1.edited"
        );
    }
    #[tokio::test]
    async fn unknown_send_retries_identical_ciphertext_and_nonce_only_when_explicit() {
        let transport = Arc::new(MockTransport::new(vec![]));
        *transport.send_error.lock().unwrap() = Some(FailureKind::Network);
        let (engine, cache) = setup(transport.clone());
        let pending = PendingSend::new(
            "logical".into(),
            "100".into(),
            "200".into(),
            "CC1.once".into(),
            "fixed_nonce".into(),
        );
        assert!(engine.send(pending).await.is_err());
        assert_eq!(
            cache.lock().unwrap().pending("100").unwrap()[0].state,
            SendState::Unknown
        );
        assert_eq!(transport.sent.lock().unwrap().len(), 1);
        *transport.send_error.lock().unwrap() = None;
        engine.retry("logical").await.unwrap();
        let sent = transport.sent.lock().unwrap();
        assert_eq!(sent.len(), 2);
        assert_eq!(sent[0], sent[1]);
    }
    #[tokio::test]
    async fn word_posts_survive_rest_sync_and_explicit_retry_unchanged() {
        use crate::crypto::{decrypt_message, encrypt_message_as, fixture, MessageFormat};
        let mut sender = fixture();
        sender.channel_id = Some("100".into());
        sender.room.as_mut().unwrap().channel_id = "100".into();
        sender.bot_id = Some("200".into());
        for format in [MessageFormat::Japanese, MessageFormat::English] {
            let previous = encrypt_message_as(&sender, "履歴", format).unwrap();
            let mut row = raw(2);
            row.content = previous.content;
            let transport = Arc::new(MockTransport::new(vec![row]));
            let (engine, cache) = setup(transport.clone());
            engine.synchronize().await.unwrap();
            let saved = cache.lock().unwrap().get("100", "2").unwrap().unwrap();
            assert_eq!(
                decrypt_message(&sender, &saved.content, "200", "100")
                    .unwrap()
                    .plaintext,
                "履歴"
            );

            let next = encrypt_message_as(&sender, "再試行", format).unwrap();
            let pending = PendingSend::new(
                next.logical_message_id.clone(),
                "100".into(),
                "200".into(),
                next.content.clone(),
                next.discord_request_nonce.clone(),
            );
            *transport.send_error.lock().unwrap() = Some(FailureKind::Network);
            assert!(engine.send(pending).await.is_err());
            *transport.send_error.lock().unwrap() = None;
            engine.retry(&next.logical_message_id).await.unwrap();
            let attempts = transport.sent.lock().unwrap();
            assert_eq!(attempts.len(), 2);
            assert_eq!(attempts[0], attempts[1]);
            assert_eq!(attempts[0], (next.content, next.discord_request_nonce));
            assert_eq!(
                cache.lock().unwrap().pending("100").unwrap()[0].state,
                SendState::Sent
            );
        }
    }
    #[tokio::test]
    async fn old_unknown_send_cannot_be_reposted_and_error_classes_never_retry_automatically() {
        for kind in [
            FailureKind::RateLimited,
            FailureKind::InvalidToken,
            FailureKind::AccessDenied,
            FailureKind::Network,
        ] {
            let transport = Arc::new(MockTransport::new(vec![]));
            *transport.send_error.lock().unwrap() = Some(kind);
            let (engine, cache) = setup(transport.clone());
            assert_eq!(
                engine
                    .send(PendingSend::new(
                        "logical".into(),
                        "100".into(),
                        "200".into(),
                        "CC1.once".into(),
                        "fixed".into()
                    ))
                    .await
                    .err()
                    .unwrap()
                    .kind,
                kind
            );
            assert_eq!(transport.sent.lock().unwrap().len(), 1);
            let mut old = PendingSend::new(
                "old".into(),
                "100".into(),
                "200".into(),
                "CC1.old".into(),
                "old_nonce".into(),
            );
            old.created_at -= 121;
            old.state = SendState::Unknown;
            cache.lock().unwrap().save_pending(&old).unwrap();
            assert_eq!(
                engine.retry("old").await.err().unwrap().kind,
                FailureKind::StalePending
            );
            assert_eq!(transport.sent.lock().unwrap().len(), 1);
        }
    }
    #[tokio::test]
    async fn inflight_history_preserves_gateway_create_edit_and_delete() {
        let started = Arc::new(tokio::sync::Notify::new());
        let release = Arc::new(tokio::sync::Notify::new());
        let mut mock = MockTransport::new((1..=3).map(raw).collect());
        mock.barrier = Some((started.clone(), release.clone()));
        let transport = Arc::new(mock);
        let (engine, cache) = setup(transport.clone());
        let engine = Arc::new(engine);
        cache.lock().unwrap().put_gateway("100", &raw(1)).unwrap();
        cache.lock().unwrap().put_gateway("100", &raw(2)).unwrap();
        let background = engine.clone();
        let task = tokio::spawn(async move { background.synchronize().await });
        started.notified().await;
        let mut edited = raw(1);
        edited.content = "CC1.new-edit".into();
        edited.edited_timestamp = Some("2026-01-02T00:00:00Z".into());
        {
            let mut server = transport.messages.lock().unwrap();
            server.retain(|m| m.id != "1" && m.id != "2");
            server.push(edited.clone());
            server.push(raw(4));
        }
        engine
            .apply_event(DiscordEvent::Update(MessagePatch {
                image_manifest: None,
                id: "1".into(),
                channel_id: "100".into(),
                content: Some(edited.content.clone()),
                edited_timestamp: edited.edited_timestamp.clone(),
            }))
            .await
            .unwrap();
        engine
            .apply_event(DiscordEvent::Delete {
                channel_id: "100".into(),
                id: "2".into(),
            })
            .await
            .unwrap();
        engine
            .apply_event(DiscordEvent::Create(raw(4)))
            .await
            .unwrap();
        release.notify_one();
        task.await.unwrap().unwrap();
        let rows = cache.lock().unwrap().messages("100", None, 100).unwrap();
        assert_eq!(
            rows.iter().map(|m| m.id.as_str()).collect::<Vec<_>>(),
            vec!["1", "3", "4"]
        );
        assert_eq!(rows[0].content, "CC1.new-edit");
        assert_eq!(
            cache.lock().unwrap().checkpoint("100").unwrap(),
            Some("3".into())
        );
    }
    #[tokio::test]
    async fn non_protocol_pages_still_supply_a_history_cursor() {
        let mut messages = (1..=100).map(raw).collect::<Vec<_>>();
        for message in &mut messages {
            message.content = "ordinary public post".into();
        }
        let (engine, cache) = setup(Arc::new(MockTransport::new(messages)));
        engine.synchronize().await.unwrap();
        assert!(cache
            .lock()
            .unwrap()
            .messages("100", None, 100)
            .unwrap()
            .is_empty());
        assert_eq!(engine.history_cursor(), Some("1".into()));
    }
}
