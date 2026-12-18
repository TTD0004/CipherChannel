//! Persistent state contains ciphertext and transport metadata only; never decrypted text or drafts.
use crate::discord::{
    parse_id, valid_ciphertext, validate_outgoing, DiscordFailure, FailureKind, MessagePatch,
    RawMessage,
};
use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use std::path::Path;

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum SendState {
    Queued,
    Sending,
    Sent,
    Failed,
    Unknown,
}
#[derive(Clone, Serialize, Deserialize)]
pub struct PendingSend {
    pub logical_message_id: String,
    pub part_index: u8,
    pub part_count: u8,
    pub channel_id: String,
    pub sender_bot_id: String,
    pub ciphertext: String,
    pub discord_request_nonce: String,
    pub created_at: i64,
    pub state: SendState,
    pub discord_message_id: Option<String>,
    #[serde(skip)]
    pub(crate) image: Option<Vec<u8>>,
}
impl PendingSend {
    pub fn new(
        logical_message_id: String,
        channel_id: String,
        sender_bot_id: String,
        ciphertext: String,
        discord_request_nonce: String,
    ) -> Self {
        Self {
            logical_message_id,
            part_index: 0,
            part_count: 1,
            channel_id,
            sender_bot_id,
            ciphertext,
            discord_request_nonce,
            created_at: chrono::Utc::now().timestamp(),
            state: SendState::Sending,
            discord_message_id: None,
            image: None,
        }
    }
    pub fn from_posts(
        posts: Vec<crate::crypto::PreparedMessage>,
        channel_id: &str,
        sender_bot_id: &str,
    ) -> Result<Vec<Self>, DiscordFailure> {
        let count = u8::try_from(posts.len())
            .map_err(|_| DiscordFailure::new(FailureKind::InvalidInput))?;
        if count == 0 {
            return Err(DiscordFailure::new(FailureKind::InvalidInput));
        }
        Ok(posts
            .into_iter()
            .enumerate()
            .map(|(index, post)| {
                let mut item = Self::new(
                    post.logical_message_id,
                    channel_id.to_owned(),
                    sender_bot_id.to_owned(),
                    post.content,
                    post.discord_request_nonce,
                );
                item.part_index = index as u8;
                item.part_count = count;
                item
            })
            .collect())
    }
}

pub struct PendingSummary {
    pub logical_message_id: String,
    pub sender_bot_id: String,
    pub sent: usize,
    pub total: usize,
    pub state: SendState,
    pub created_at: i64,
}

impl PendingSummary {
    pub fn can_retry(&self, now: i64) -> bool {
        matches!(
            self.state,
            SendState::Unknown | SendState::Failed | SendState::Queued
        ) && (0..=120).contains(&now.saturating_sub(self.created_at))
    }
}
fn storage(_: rusqlite::Error) -> DiscordFailure {
    DiscordFailure::new(FailureKind::Storage)
}
pub struct Cache {
    connection: Connection,
    epoch: i64,
}
impl Cache {
    pub fn open(path: impl AsRef<Path>) -> Result<Self, DiscordFailure> {
        Self::initialize(Connection::open(path).map_err(storage)?)
    }
    pub fn memory() -> Result<Self, DiscordFailure> {
        Self::initialize(Connection::open_in_memory().map_err(storage)?)
    }
    fn initialize(mut connection: Connection) -> Result<Self, DiscordFailure> {
        connection
            .busy_timeout(std::time::Duration::from_secs(5))
            .map_err(storage)?;
        connection
            .execute_batch(
                "PRAGMA journal_mode=WAL; PRAGMA secure_delete=ON; PRAGMA foreign_keys=ON;",
            )
            .map_err(storage)?;
        let tx = connection
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
            .map_err(storage)?;
        let version: i64 = tx
            .pragma_query_value(None, "user_version", |row| row.get(0))
            .map_err(storage)?;
        if !(0..=3).contains(&version) {
            return Err(DiscordFailure::new(FailureKind::Storage));
        }
        // v0 was CC1-only. v1 added word posts. v2 keys sends by (logical ID, part).
        // v3 accepts signed CC4 attachment manifests and stores the ciphertext
        // in a separate, bounded table. No image is read for a text snapshot.
        let legacy_table = |name: &str| -> Result<bool, DiscordFailure> {
            if version >= 3 {
                return Ok(false);
            }
            tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE type='table' AND name=?1)",
                [name],
                |row| row.get(0),
            )
            .map_err(storage)
        };
        let old_messages = legacy_table("messages")?;
        let old_pending = legacy_table("pending")?;
        if old_messages {
            tx.execute_batch("ALTER TABLE messages RENAME TO messages_v0;")
                .map_err(storage)?;
        }
        if old_pending {
            tx.execute_batch("ALTER TABLE pending RENAME TO pending_v0;")
                .map_err(storage)?;
        }
        tx.execute_batch("
            CREATE TABLE IF NOT EXISTS messages (
                channel_id TEXT NOT NULL, id TEXT NOT NULL, author_id TEXT NOT NULL,
                content TEXT NOT NULL CHECK(length(content)<=2000 AND
                    (substr(content,1,4) IN ('CC1.','CC3.','CC4.') OR substr(content,1,5)='ことのは ' OR substr(content,1,13)='cipher words ')),
                timestamp TEXT NOT NULL, edited_timestamp TEXT, nonce TEXT, PRIMARY KEY(channel_id,id));
            CREATE TABLE IF NOT EXISTS versions (channel_id TEXT NOT NULL,id TEXT NOT NULL,epoch INTEGER NOT NULL,deleted INTEGER NOT NULL DEFAULT 0,modified_at INTEGER NOT NULL DEFAULT 0,PRIMARY KEY(channel_id,id));
            CREATE TABLE IF NOT EXISTS checkpoints (channel_id TEXT PRIMARY KEY,id TEXT NOT NULL);
            CREATE TABLE IF NOT EXISTS pending (logical_id TEXT NOT NULL,channel_id TEXT NOT NULL,sender_bot_id TEXT NOT NULL,
                ciphertext TEXT NOT NULL CHECK(length(ciphertext)<=2000 AND
                    (substr(ciphertext,1,4) IN ('CC1.','CC3.','CC4.') OR substr(ciphertext,1,5)='ことのは ' OR substr(ciphertext,1,13)='cipher words ')),
                nonce TEXT NOT NULL CHECK(length(nonce) BETWEEN 1 AND 25),created_at INTEGER NOT NULL,state TEXT NOT NULL,discord_id TEXT,
                part_index INTEGER NOT NULL CHECK(part_index >= 0 AND part_index < part_count),
                part_count INTEGER NOT NULL CHECK(part_count BETWEEN 1 AND 54),
                PRIMARY KEY(logical_id,part_index),
                UNIQUE(channel_id,sender_bot_id,nonce));
            CREATE TABLE IF NOT EXISTS image_blobs (
                manifest TEXT NOT NULL UNIQUE CHECK(length(manifest)=300 AND substr(manifest,1,4)='CC4.'),
                blob BLOB NOT NULL CHECK(length(blob) BETWEEN 19 AND 8405010));
            CREATE TRIGGER IF NOT EXISTS image_removed AFTER DELETE ON messages
              WHEN substr(OLD.content,1,4)='CC4.'
              BEGIN
                DELETE FROM image_blobs WHERE manifest=OLD.content
                    AND NOT EXISTS (SELECT 1 FROM messages WHERE content=OLD.content);
              END;
            CREATE TRIGGER IF NOT EXISTS image_edited AFTER UPDATE OF content ON messages
              WHEN substr(OLD.content,1,4)='CC4.' AND NEW.content!=OLD.content
              BEGIN
                DELETE FROM image_blobs WHERE manifest=OLD.content
                    AND NOT EXISTS (SELECT 1 FROM messages WHERE content=OLD.content);
              END;").map_err(storage)?;
        if old_messages {
            tx.execute_batch("INSERT INTO messages SELECT channel_id,id,author_id,content,timestamp,edited_timestamp,nonce FROM messages_v0;
                DROP TABLE messages_v0;").map_err(storage)?;
        }
        if old_pending && version == 2 {
            tx.execute_batch("INSERT INTO pending SELECT logical_id,channel_id,sender_bot_id,ciphertext,nonce,created_at,state,discord_id,part_index,part_count FROM pending_v0;
                DROP TABLE pending_v0;").map_err(storage)?;
        } else if old_pending {
            tx.execute_batch("INSERT INTO pending SELECT logical_id,channel_id,sender_bot_id,ciphertext,nonce,created_at,state,discord_id,0,1 FROM pending_v0;
                DROP TABLE pending_v0;").map_err(storage)?;
        }
        if version < 3 {
            tx.execute_batch("PRAGMA user_version=3;")
                .map_err(storage)?;
        }
        tx.execute_batch("UPDATE pending SET state='unknown' WHERE state='sending';")
            .map_err(storage)?;
        Self::prune_images(&tx)?;
        tx.commit().map_err(storage)?;
        let epoch = connection
            .query_row("SELECT coalesce(max(epoch),0) FROM versions", [], |row| {
                row.get(0)
            })
            .map_err(storage)?;
        Ok(Self { connection, epoch })
    }
    pub fn epoch(&self) -> i64 {
        self.epoch
    }
    fn next_epoch(&mut self) -> i64 {
        self.epoch += 1;
        self.epoch
    }
    fn version(
        &self,
        channel_id: &str,
        id: &str,
    ) -> Result<Option<(i64, bool, i64)>, DiscordFailure> {
        self.connection
            .query_row(
                "SELECT epoch,deleted,modified_at FROM versions WHERE channel_id=?1 AND id=?2",
                params![channel_id, id],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
            .optional()
            .map_err(storage)
    }
    pub fn checkpoint(&self, channel_id: &str) -> Result<Option<String>, DiscordFailure> {
        self.connection
            .query_row(
                "SELECT id FROM checkpoints WHERE channel_id=?1",
                [channel_id],
                |row| row.get(0),
            )
            .optional()
            .map_err(storage)
    }
    pub fn set_checkpoint(&mut self, channel_id: &str, id: &str) -> Result<(), DiscordFailure> {
        parse_id(channel_id)?;
        parse_id(id)?;
        if self
            .checkpoint(channel_id)?
            .is_some_and(|previous| snowflake_cmp(&previous, id).is_gt())
        {
            return Ok(());
        }
        self.connection.execute("INSERT INTO checkpoints(channel_id,id) VALUES(?1,?2) ON CONFLICT(channel_id) DO UPDATE SET id=excluded.id", params![channel_id,id]).map_err(storage)?;
        Ok(())
    }
    pub fn get(&self, channel_id: &str, id: &str) -> Result<Option<RawMessage>, DiscordFailure> {
        self.connection.query_row("SELECT id,channel_id,author_id,content,timestamp,edited_timestamp,nonce FROM messages WHERE channel_id=?1 AND id=?2",params![channel_id,id],read_message).optional().map_err(storage)
    }
    pub fn oldest_id(&self, channel_id: &str) -> Result<Option<String>, DiscordFailure> {
        self.connection
            .query_row(
                "SELECT id FROM messages WHERE channel_id=?1 ORDER BY length(id),id LIMIT 1",
                [channel_id],
                |row| row.get(0),
            )
            .optional()
            .map_err(storage)
    }
    pub fn messages(
        &self,
        channel_id: &str,
        before: Option<&str>,
        limit: usize,
    ) -> Result<Vec<RawMessage>, DiscordFailure> {
        let mut statement = self.connection.prepare("SELECT id,channel_id,author_id,content,timestamp,edited_timestamp,nonce FROM messages
            WHERE channel_id=?1 AND (?2 IS NULL OR length(id)<length(?2) OR (length(id)=length(?2) AND id<?2))
            ORDER BY length(id) DESC,id DESC LIMIT ?3").map_err(storage)?;
        let result = statement
            .query_map(
                params![channel_id, before, limit.min(10000) as i64],
                read_message,
            )
            .map_err(storage)?;
        let mut result: Vec<_> = result.collect::<Result<_, _>>().map_err(storage)?;
        result.reverse();
        Ok(result)
    }
    /// The request epoch must be captured BEFORE the REST request is made.
    pub fn put_rest(
        &mut self,
        channel_id: &str,
        message: &RawMessage,
        request_epoch: i64,
    ) -> Result<bool, DiscordFailure> {
        self.put(channel_id, message, Some(request_epoch))
    }
    pub fn put_gateway(
        &mut self,
        channel_id: &str,
        message: &RawMessage,
    ) -> Result<bool, DiscordFailure> {
        self.put(channel_id, message, None)
    }
    fn put(
        &mut self,
        channel_id: &str,
        message: &RawMessage,
        request_epoch: Option<i64>,
    ) -> Result<bool, DiscordFailure> {
        if message.channel_id != channel_id {
            return Ok(false);
        }
        parse_id(&message.id)?;
        parse_id(&message.channel_id)?;
        parse_id(&message.author_id)?;
        if let Some((epoch, deleted, modified_at)) = self.version(channel_id, &message.id)? {
            if deleted
                || modified_at > edited_time(message)
                || request_epoch.is_some_and(|start| epoch > start)
            {
                return Ok(false);
            }
        }
        if let Some(previous) = self.get(channel_id, &message.id)? {
            if edited_time(&previous) > edited_time(message) {
                return Ok(false);
            }
        }
        if !valid_ciphertext(&message.content) {
            self.remove_content(
                channel_id,
                &message.id,
                false,
                request_epoch,
                edited_time(message),
            )?;
            return Ok(false);
        }
        let epoch = self.next_epoch();
        let transaction = self.connection.transaction().map_err(storage)?;
        transaction.execute("INSERT INTO versions(channel_id,id,epoch,deleted,modified_at) VALUES(?1,?2,?3,0,?4) ON CONFLICT(channel_id,id) DO UPDATE SET epoch=excluded.epoch,modified_at=excluded.modified_at",params![channel_id,message.id,epoch,edited_time(message)]).map_err(storage)?;
        transaction.execute("INSERT INTO messages(channel_id,id,author_id,content,timestamp,edited_timestamp,nonce) VALUES(?1,?2,?3,?4,?5,?6,?7)
            ON CONFLICT(channel_id,id) DO UPDATE SET author_id=excluded.author_id,content=excluded.content,timestamp=excluded.timestamp,edited_timestamp=excluded.edited_timestamp,nonce=coalesce(excluded.nonce,messages.nonce)",params![channel_id,message.id,message.author_id,message.content,message.timestamp,message.edited_timestamp,message.nonce]).map_err(storage)?;
        // REST can omit nonce. Exact ciphertext + actual Discord author still identifies our attempt.
        transaction.execute("UPDATE pending SET state='sent',discord_id=?1 WHERE channel_id=?2 AND sender_bot_id=?3 AND ciphertext=?4",params![message.id,channel_id,message.author_id,message.content]).map_err(storage)?;
        transaction.commit().map_err(storage)?;
        Ok(true)
    }
    pub fn apply_patch(
        &mut self,
        channel_id: &str,
        patch: &MessagePatch,
    ) -> Result<bool, DiscordFailure> {
        if patch.channel_id != channel_id
            || (patch.content.is_none() && patch.image_manifest.is_none())
        {
            return Ok(false);
        }
        if let Some(mut message) = self.get(channel_id, &patch.id)? {
            let was_image = message.content.starts_with(crate::crypto::photo::PREFIX);
            if let Some(text) = patch.content.as_ref().filter(|t| !t.is_empty()) {
                message.content.clone_from(text);
            } else if let Some(manifest) = &patch.image_manifest {
                // A partial attachment update does not clear an existing text
                // body. Only a file-only post can be a CC4 message.
                if !was_image && patch.content.is_none() {
                    return Ok(false);
                }
                message.content.clone_from(manifest);
            } else if !was_image {
                message.content.clear();
            }
            if patch.edited_timestamp.is_some() {
                message.edited_timestamp = patch.edited_timestamp.clone();
            }
            self.put_gateway(channel_id, &message)
        } else {
            // Record the event even without a cached body, so an already running REST page cannot overwrite it.
            if self
                .version(channel_id, &patch.id)?
                .is_some_and(|(_, deleted, _)| deleted)
            {
                return Ok(false);
            }
            let modified_at = patch
                .edited_timestamp
                .as_deref()
                .and_then(|t| chrono::DateTime::parse_from_rfc3339(t).ok())
                .map(|t| t.timestamp_millis())
                .unwrap_or(0);
            self.remove_content(channel_id, &patch.id, false, None, modified_at)?;
            Ok(false)
        }
    }
    pub fn delete(&mut self, channel_id: &str, id: &str) -> Result<(), DiscordFailure> {
        self.remove_content(channel_id, id, true, None, 0)
    }
    pub fn delete_rest(
        &mut self,
        channel_id: &str,
        id: &str,
        request_epoch: i64,
    ) -> Result<(), DiscordFailure> {
        self.remove_content(channel_id, id, true, Some(request_epoch), 0)
    }
    fn remove_content(
        &mut self,
        channel_id: &str,
        id: &str,
        deleted: bool,
        request_epoch: Option<i64>,
        modified_at: i64,
    ) -> Result<(), DiscordFailure> {
        parse_id(channel_id)?;
        parse_id(id)?;
        if let Some((epoch, was_deleted, previous_modified)) = self.version(channel_id, id)? {
            if was_deleted
                || (!deleted && modified_at < previous_modified)
                || request_epoch.is_some_and(|start| epoch > start)
            {
                return Ok(());
            }
        }
        let epoch = self.next_epoch();
        let transaction = self.connection.transaction().map_err(storage)?;
        transaction
            .execute(
                "DELETE FROM messages WHERE channel_id=?1 AND id=?2",
                params![channel_id, id],
            )
            .map_err(storage)?;
        transaction.execute("INSERT INTO versions(channel_id,id,epoch,deleted,modified_at) VALUES(?1,?2,?3,?4,?5) ON CONFLICT(channel_id,id) DO UPDATE SET epoch=excluded.epoch,deleted=excluded.deleted,modified_at=excluded.modified_at",params![channel_id,id,epoch,deleted,modified_at]).map_err(storage)?;
        transaction.commit().map_err(storage)?;
        Ok(())
    }
    pub fn save_pending(&mut self, pending: &PendingSend) -> Result<(), DiscordFailure> {
        self.save_batch(std::slice::from_ref(pending))
    }
    pub fn check_batch(parts: &[PendingSend]) -> Result<(), DiscordFailure> {
        let invalid = || DiscordFailure::new(FailureKind::InvalidInput);
        let first = parts.first().ok_or_else(invalid)?;
        parse_id(&first.channel_id)?;
        parse_id(&first.sender_bot_id)?;
        if first.logical_message_id.is_empty()
            || first.logical_message_id.len() > 128
            || parts.len() != usize::from(first.part_count)
            || parts.len() > 54
        {
            return Err(invalid());
        }
        let mut nonces = std::collections::BTreeSet::new();
        for (index, p) in parts.iter().enumerate() {
            validate_outgoing(&p.ciphertext, &p.discord_request_nonce)?;
            match &p.image {
                Some(blob) if !crate::crypto::photo::matches_blob(&p.ciphertext, blob) => {
                    return Err(invalid())
                }
                None if p.ciphertext.starts_with(crate::crypto::photo::PREFIX) => {
                    return Err(invalid())
                }
                _ => {}
            }
            if usize::from(p.part_index) != index
                || p.part_count != first.part_count
                || p.logical_message_id != first.logical_message_id
                || p.channel_id != first.channel_id
                || p.sender_bot_id != first.sender_bot_id
                || !nonces.insert(&p.discord_request_nonce)
                || !crate::crypto::matches_outbox(
                    &p.ciphertext,
                    &p.logical_message_id,
                    &p.channel_id,
                    &p.sender_bot_id,
                    p.part_index,
                    p.part_count,
                )
            {
                return Err(invalid());
            }
        }
        Ok(())
    }
    /// Persist every immutable post and request nonce in one transaction before
    /// making any HTTP request. No plaintext or draft is queued.
    pub fn save_batch(&mut self, parts: &[PendingSend]) -> Result<(), DiscordFailure> {
        Self::check_batch(parts)?;
        let tx = self.connection.transaction().map_err(storage)?;
        for p in parts {
            tx.execute("INSERT INTO pending(logical_id,channel_id,sender_bot_id,ciphertext,nonce,created_at,state,discord_id,part_index,part_count)
                VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10)",params![p.logical_message_id,p.channel_id,p.sender_bot_id,p.ciphertext,p.discord_request_nonce,p.created_at,state_name(p.state),p.discord_message_id,p.part_index,p.part_count]).map_err(storage)?;
            if let Some(blob) = &p.image {
                Self::insert_image(&tx, &p.ciphertext, blob)?;
            }
        }
        tx.commit().map_err(storage)
    }
    pub fn pending(&self, channel_id: &str) -> Result<Vec<PendingSend>, DiscordFailure> {
        self.read_pending(channel_id, None)
    }
    pub fn batch(
        &self,
        channel_id: &str,
        logical_id: &str,
    ) -> Result<Vec<PendingSend>, DiscordFailure> {
        self.read_pending(channel_id, Some(logical_id))
    }
    fn read_pending(
        &self,
        channel_id: &str,
        id: Option<&str>,
    ) -> Result<Vec<PendingSend>, DiscordFailure> {
        let mut statement = self.connection.prepare("SELECT logical_id,channel_id,sender_bot_id,ciphertext,nonce,created_at,state,discord_id,part_index,part_count,
            CASE WHEN ?2 IS NOT NULL AND part_count=1 AND substr(ciphertext,1,4)='CC4.'
                THEN (SELECT blob FROM image_blobs WHERE manifest=pending.ciphertext) END
            FROM pending WHERE channel_id=?1 AND (?2 IS NULL OR logical_id=?2)
            ORDER BY created_at DESC,logical_id,part_index LIMIT 1000").map_err(storage)?;
        let rows = statement
            .query_map(params![channel_id, id], |row| {
                let state: String = row.get(6)?;
                Ok(PendingSend {
                    logical_message_id: row.get(0)?,
                    channel_id: row.get(1)?,
                    sender_bot_id: row.get(2)?,
                    ciphertext: row.get(3)?,
                    discord_request_nonce: row.get(4)?,
                    created_at: row.get(5)?,
                    state: parse_state(&state),
                    discord_message_id: row.get(7)?,
                    part_index: row.get(8)?,
                    part_count: row.get(9)?,
                    image: row.get(10)?,
                })
            })
            .map_err(storage)?;
        rows.collect::<Result<_, _>>().map_err(storage)
    }
    /// One UI entry per logical send. Count confirmed parts in SQL without
    /// loading hundreds of large ciphertext strings on every view refresh.
    pub fn summaries(
        &self,
        channel_id: &str,
        id: Option<&str>,
    ) -> Result<Vec<PendingSummary>, DiscordFailure> {
        let mut stmt = self
            .connection
            .prepare(
                "SELECT logical_id,sender_bot_id,MIN(created_at),SUM(state='sent'),MAX(part_count),
            CASE WHEN SUM(state='sent')=MAX(part_count) THEN 'sent'
                 WHEN MAX(state='sending') THEN 'sending'
                 WHEN MAX(state='unknown') THEN 'unknown'
                 WHEN MAX(state='failed') THEN 'failed'
                 ELSE 'queued' END AS delivery
            FROM pending WHERE channel_id=?1 AND (?2 IS NULL OR logical_id=?2)
            GROUP BY logical_id,sender_bot_id HAVING ?2 IS NOT NULL OR delivery != 'sent'
            ORDER BY MIN(created_at) DESC LIMIT 1000",
            )
            .map_err(storage)?;
        let rows = stmt
            .query_map(params![channel_id, id], |row| {
                let state: String = row.get(5)?;
                Ok(PendingSummary {
                    logical_message_id: row.get(0)?,
                    sender_bot_id: row.get(1)?,
                    created_at: row.get(2)?,
                    sent: usize::from(row.get::<_, u8>(3)?),
                    total: usize::from(row.get::<_, u8>(4)?),
                    state: parse_state(&state),
                })
            })
            .map_err(storage)?;
        rows.collect::<Result<_, _>>().map_err(storage)
    }
    pub fn update_pending(
        &mut self,
        logical_id: &str,
        index: u8,
        state: SendState,
        discord_id: Option<&str>,
    ) -> Result<bool, DiscordFailure> {
        // A Gateway confirmation wins over a later failed/lost HTTP response.
        let changed = self
            .connection
            .execute(
                "UPDATE pending SET state=?3,discord_id=coalesce(?4,discord_id)
            WHERE logical_id=?1 AND part_index=?2 AND (state!='sent' OR ?3='sent')",
                params![logical_id, index, state_name(state), discord_id],
            )
            .map_err(storage)?;
        Ok(changed == 1)
    }

    fn prune_images(connection: &Connection) -> Result<(), DiscordFailure> {
        // Keep the last 16 files, plus any still needed for an exact retry.
        connection
            .execute(
                "DELETE FROM image_blobs WHERE rowid IN (
            SELECT rowid FROM image_blobs ORDER BY rowid DESC LIMIT -1 OFFSET 16)
            AND NOT EXISTS (SELECT 1 FROM pending WHERE ciphertext=manifest
                AND state!='sent' AND (state='sending' OR created_at BETWEEN ?1-120 AND ?1))",
                [chrono::Utc::now().timestamp()],
            )
            .map_err(storage)?;
        Ok(())
    }
    fn insert_image(tx: &Connection, manifest: &str, blob: &[u8]) -> Result<(), DiscordFailure> {
        tx.execute(
            "INSERT OR REPLACE INTO image_blobs(manifest,blob) VALUES(?1,?2)",
            params![manifest, blob],
        )
        .map_err(storage)?;
        Self::prune_images(tx)
    }
    pub(crate) fn image(&self, manifest: &str) -> Result<Option<Vec<u8>>, DiscordFailure> {
        self.connection
            .query_row(
                "SELECT blob FROM image_blobs WHERE manifest=?1",
                [manifest],
                |r| r.get(0),
            )
            .optional()
            .map_err(storage)
    }
    pub(crate) fn store_image(
        &mut self,
        message: &RawMessage,
        blob: &[u8],
    ) -> Result<(), DiscordFailure> {
        if !crate::crypto::photo::matches_blob(&message.content, blob) {
            return Err(DiscordFailure::new(FailureKind::InvalidImage));
        }
        // Never resurrect an attachment deleted or replaced during a download.
        if !self
            .get(&message.channel_id, &message.id)?
            .is_some_and(|m| m.content == message.content && m.author_id == message.author_id)
        {
            return Err(DiscordFailure::new(FailureKind::NotFound));
        }
        let tx = self.connection.transaction().map_err(storage)?;
        Self::insert_image(&tx, &message.content, blob)?;
        tx.commit().map_err(storage)
    }
}
fn state_name(state: SendState) -> &'static str {
    match state {
        SendState::Queued => "queued",
        SendState::Sending => "sending",
        SendState::Sent => "sent",
        SendState::Failed => "failed",
        SendState::Unknown => "unknown",
    }
}
fn parse_state(state: &str) -> SendState {
    match state {
        "queued" => SendState::Queued,
        "sending" => SendState::Sending,
        "sent" => SendState::Sent,
        "failed" => SendState::Failed,
        _ => SendState::Unknown,
    }
}
fn read_message(row: &rusqlite::Row<'_>) -> rusqlite::Result<RawMessage> {
    Ok(RawMessage {
        id: row.get(0)?,
        channel_id: row.get(1)?,
        author_id: row.get(2)?,
        content: row.get(3)?,
        timestamp: row.get(4)?,
        edited_timestamp: row.get(5)?,
        nonce: row.get(6)?,
    })
}
fn edited_time(message: &RawMessage) -> i64 {
    chrono::DateTime::parse_from_rfc3339(
        message
            .edited_timestamp
            .as_deref()
            .unwrap_or(&message.timestamp),
    )
    .map(|t| t.timestamp_millis())
    .unwrap_or(0)
}
pub fn snowflake_cmp(left: &str, right: &str) -> std::cmp::Ordering {
    left.len().cmp(&right.len()).then_with(|| left.cmp(right))
}

#[cfg(test)]
mod tests {
    use super::*;
    fn message(id: &str) -> RawMessage {
        RawMessage {
            id: id.into(),
            channel_id: "100".into(),
            author_id: "200".into(),
            content: "CC1.ciphertext".into(),
            timestamp: "2026-01-01T00:00:00Z".into(),
            edited_timestamp: None,
            nonce: None,
        }
    }
    #[test]
    fn gateway_edits_and_deletions_win_over_inflight_rest() {
        let mut cache = Cache::memory().unwrap();
        let original = message("123");
        cache.put_gateway("100", &original).unwrap();
        let request = cache.epoch();
        let mut edited = original.clone();
        edited.content = "CC1.new".into();
        edited.edited_timestamp = Some("2026-01-02T00:00:00Z".into());
        cache.put_gateway("100", &edited).unwrap();
        cache.put_rest("100", &original, request).unwrap();
        assert_eq!(cache.get("100", "123").unwrap().unwrap().content, "CC1.new");
        cache.delete("100", "123").unwrap();
        cache.put_rest("100", &edited, cache.epoch()).unwrap();
        assert!(cache.get("100", "123").unwrap().is_none());
    }
    #[test]
    fn partial_update_does_not_clear_content_and_ordinary_text_is_never_stored() {
        let mut cache = Cache::memory().unwrap();
        cache.put_gateway("100", &message("123")).unwrap();
        cache
            .apply_patch(
                "100",
                &MessagePatch {
                    image_manifest: None,
                    id: "123".into(),
                    channel_id: "100".into(),
                    content: None,
                    edited_timestamp: None,
                },
            )
            .unwrap();
        assert!(cache.get("100", "123").unwrap().is_some());
        let mut ordinary = message("124");
        ordinary.content = "PLAINTEXT_SECRET_MARKER".into();
        cache.put_gateway("100", &ordinary).unwrap();
        let mut foreign = message("125");
        foreign.channel_id = "999".into();
        cache.put_gateway("100", &foreign).unwrap();
        assert_eq!(cache.messages("100", None, 100).unwrap().len(), 1);
        cache
            .apply_patch(
                "100",
                &MessagePatch {
                    image_manifest: None,
                    id: "123".into(),
                    channel_id: "100".into(),
                    content: Some("ordinary replacement".into()),
                    edited_timestamp: None,
                },
            )
            .unwrap();
        assert!(cache.messages("100", None, 100).unwrap().is_empty());
        let bytes: String = cache
            .connection
            .query_row(
                "SELECT coalesce(group_concat(content),'') FROM messages",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert!(!bytes.contains("SECRET"));
    }
    #[test]
    fn later_plaintext_edit_cannot_be_resurrected_by_stale_create() {
        let mut cache = Cache::memory().unwrap();
        let original = message("123");
        cache.put_gateway("100", &original).unwrap();
        let patch = MessagePatch {
            image_manifest: None,
            id: "123".into(),
            channel_id: "100".into(),
            content: Some("ordinary text".into()),
            edited_timestamp: Some("2026-01-02T00:00:00Z".into()),
        };
        cache.apply_patch("100", &patch).unwrap();
        cache.put_gateway("100", &original).unwrap();
        assert!(cache.get("100", "123").unwrap().is_none());
        let mut latest = original;
        latest.content = "CC1.restored-encrypted".into();
        latest.edited_timestamp = Some("2026-01-03T00:00:00Z".into());
        cache.put_gateway("100", &latest).unwrap();
        assert!(cache.get("100", "123").unwrap().is_some());
    }
    #[test]
    fn restart_preserves_ciphertext_tombstones_and_marks_interrupted_send_unknown() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("cache.sqlite3");
        {
            let mut cache = Cache::open(&path).unwrap();
            cache.put_gateway("100", &message("123")).unwrap();
            cache.put_gateway("100", &message("124")).unwrap();
            cache.delete("100", "124").unwrap();
            cache
                .save_pending(&PendingSend::new(
                    "logical".into(),
                    "100".into(),
                    "200".into(),
                    "CC1.pending".into(),
                    "fixed".into(),
                ))
                .unwrap();
            let mut ordinary = message("125");
            ordinary.content = "PLAINTEXT_SECRET_MARKER".into();
            cache.put_gateway("100", &ordinary).unwrap();
        }
        {
            let mut cache = Cache::open(&path).unwrap();
            assert_eq!(cache.pending("100").unwrap()[0].state, SendState::Unknown);
            cache
                .put_rest("100", &message("124"), cache.epoch())
                .unwrap();
            assert!(cache.get("100", "124").unwrap().is_none());
            assert!(cache.get("100", "123").unwrap().is_some());
        }
        for file in std::fs::read_dir(directory.path()).unwrap() {
            let bytes = std::fs::read(file.unwrap().path()).unwrap();
            assert!(!String::from_utf8_lossy(&bytes).contains("PLAINTEXT_SECRET_MARKER"));
        }
    }
    #[test]
    fn cc1_only_database_upgrades_without_losing_history_or_retry_data() {
        let connection = Connection::open_in_memory().unwrap();
        connection.execute_batch("
            CREATE TABLE messages (channel_id TEXT, id TEXT, author_id TEXT, content TEXT CHECK(substr(content,1,4)='CC1.' AND length(content)<=2000),
                timestamp TEXT, edited_timestamp TEXT, nonce TEXT, PRIMARY KEY(channel_id,id));
            CREATE TABLE pending (logical_id TEXT PRIMARY KEY,channel_id TEXT,sender_bot_id TEXT,
                ciphertext TEXT CHECK(substr(ciphertext,1,4)='CC1.' AND length(ciphertext)<=2000),nonce TEXT,created_at INTEGER,state TEXT,discord_id TEXT,
                UNIQUE(channel_id,sender_bot_id,nonce));
            CREATE TABLE versions (channel_id TEXT,id TEXT,epoch INTEGER,deleted INTEGER,modified_at INTEGER,PRIMARY KEY(channel_id,id));
            CREATE TABLE checkpoints (channel_id TEXT PRIMARY KEY,id TEXT);
            INSERT INTO messages VALUES ('100','123','200','CC1.old','2026-01-01T00:00:00Z',NULL,NULL);
            INSERT INTO pending VALUES ('old','100','200','CC1.pending','original_nonce',12345,'sending',NULL);
            INSERT INTO versions VALUES ('100','124',7,1,0);
            INSERT INTO checkpoints VALUES ('100','124');").unwrap();
        let mut cache = Cache::initialize(connection).unwrap();
        assert_eq!(cache.epoch(), 7);
        assert_eq!(cache.checkpoint("100").unwrap().as_deref(), Some("124"));
        assert_eq!(cache.get("100", "123").unwrap().unwrap().content, "CC1.old");
        cache
            .put_rest("100", &message("124"), cache.epoch())
            .unwrap();
        assert!(cache.get("100", "124").unwrap().is_none());
        let old = cache.pending("100").unwrap().pop().unwrap();
        assert_eq!(old.state, SendState::Unknown);
        assert_eq!(old.ciphertext, "CC1.pending");
        assert_eq!(old.discord_request_nonce, "original_nonce");
        assert_eq!(old.created_at, 12345);
        let mut secrets = crate::crypto::fixture();
        secrets.bot_id = Some("200".into());
        secrets.channel_id = Some("100".into());
        secrets.room.as_mut().unwrap().channel_id = "100".into();
        for (id, format) in [
            ("125", crate::crypto::MessageFormat::Japanese),
            ("126", crate::crypto::MessageFormat::English),
        ] {
            let prepared = crate::crypto::encrypt_message_as(&secrets, "テスト", format).unwrap();
            let pending = PendingSend::new(
                prepared.logical_message_id,
                "100".into(),
                "200".into(),
                prepared.content.clone(),
                prepared.discord_request_nonce,
            );
            cache.save_pending(&pending).unwrap();
            let mut delivered = message(id);
            delivered.nonce = Some(pending.discord_request_nonce);
            delivered.content = prepared.content.clone();
            cache.put_gateway("100", &delivered).unwrap();
            assert_eq!(
                cache.get("100", id).unwrap().unwrap().content,
                prepared.content
            );
        }
        let cache = Cache::initialize(cache.connection).unwrap();
        assert_eq!(
            cache
                .connection
                .pragma_query_value(None, "user_version", |row| row.get::<_, i64>(0))
                .unwrap(),
            3
        );
        assert_eq!(
            cache
                .pending("100")
                .unwrap()
                .iter()
                .filter(|p| p.state == SendState::Sent)
                .count(),
            2
        );
        assert_eq!(cache.messages("100", None, 100).unwrap().len(), 3);
    }
    #[test]
    fn v1_word_outbox_survives_v2_upgrade_and_reopening() {
        let connection = Connection::open_in_memory().unwrap();
        connection.execute_batch("
            PRAGMA user_version=1;
            CREATE TABLE messages (channel_id TEXT,id TEXT,author_id TEXT,content TEXT,timestamp TEXT,edited_timestamp TEXT,nonce TEXT,PRIMARY KEY(channel_id,id));
            CREATE TABLE pending (logical_id TEXT PRIMARY KEY,channel_id TEXT,sender_bot_id TEXT,ciphertext TEXT,nonce TEXT,created_at INTEGER,state TEXT,discord_id TEXT,UNIQUE(channel_id,sender_bot_id,nonce));").unwrap();
        let s = crate::crypto::fixture();
        let bot = s.bot_id.as_deref().unwrap();
        let channel = s.channel_id.as_deref().unwrap();
        let old = crate::crypto::encrypt_message_as(
            &s,
            "以前の履歴",
            crate::crypto::MessageFormat::Japanese,
        )
        .unwrap();
        let waiting =
            crate::crypto::encrypt_message_as(&s, "再試行", crate::crypto::MessageFormat::English)
                .unwrap();
        connection
            .execute(
                "INSERT INTO messages VALUES (?1,'10',?2,?3,'2026-01-01T00:00:00Z',NULL,NULL)",
                params![channel, bot, old.content],
            )
            .unwrap();
        connection
            .execute(
                "INSERT INTO pending VALUES (?1,?2,?3,?4,?5,123456,'failed',NULL)",
                params![
                    waiting.logical_message_id,
                    channel,
                    bot,
                    waiting.content,
                    waiting.discord_request_nonce
                ],
            )
            .unwrap();
        let mut cache = Cache::initialize(connection).unwrap();
        let parts = crate::crypto::prepare_posts(
            &s,
            &"長文".repeat(300),
            crate::crypto::MessageFormat::Standard,
        )
        .unwrap();
        let mut batch = PendingSend::from_posts(parts, channel, bot).unwrap();
        batch[1].state = SendState::Queued;
        cache.save_batch(&batch).unwrap();
        let cache = Cache::initialize(cache.connection).unwrap();
        let from_disk = cache.get(channel, "10").unwrap().unwrap();
        assert_eq!(
            crate::crypto::decrypt_message(&s, &from_disk.content, bot, channel)
                .unwrap()
                .plaintext,
            "以前の履歴"
        );
        let pending = cache
            .batch(channel, &waiting.logical_message_id)
            .unwrap()
            .pop()
            .unwrap();
        assert_eq!(
            (pending.part_index, pending.part_count, pending.state),
            (0, 1, SendState::Failed)
        );
        assert_eq!(pending.ciphertext, waiting.content);
        assert_eq!(pending.discord_request_nonce, waiting.discord_request_nonce);
        let unsent = cache.batch(channel, &batch[0].logical_message_id).unwrap();
        assert_eq!(
            (unsent[0].state, unsent[1].state),
            (SendState::Unknown, SendState::Queued)
        );
        assert_eq!(
            unsent[1].discord_request_nonce,
            batch[1].discord_request_nonce
        );
        assert_eq!(cache.summaries(channel, None).unwrap().len(), 2);
    }

    #[test]
    fn pending_is_immutable_and_confirmation_survives_http_failure() {
        let mut cache = Cache::memory().unwrap();
        let pending = PendingSend::new(
            "logical".into(),
            "100".into(),
            "200".into(),
            "CC1.ciphertext".into(),
            "fixed".into(),
        );
        cache.save_pending(&pending).unwrap();
        assert!(cache.save_pending(&pending).is_err());
        cache.put_gateway("100", &message("123")).unwrap();
        cache
            .update_pending("logical", 0, SendState::Unknown, None)
            .unwrap();
        assert_eq!(cache.pending("100").unwrap()[0].state, SendState::Sent);
    }
}

#[cfg(test)]
mod image_cache_tests {
    use super::*;
    use crate::crypto;

    #[test]
    fn an_attachment_update_alone_never_replaces_an_existing_text_body() {
        let mut cache = Cache::memory().unwrap();
        let s = crypto::fixture();
        let (msg, _) = crypto::photo::prepare(&s, b"\0\0picture").unwrap();
        let row = RawMessage {
            id: "15".into(),
            channel_id: s.channel_id.clone().unwrap(),
            author_id: s.bot_id.clone().unwrap(),
            content: "CC1.text".into(),
            nonce: None,
            timestamp: "2026-01-01T00:00:00Z".into(),
            edited_timestamp: None,
        };
        let channel = &row.channel_id;
        cache.put_gateway(channel, &row).unwrap();
        let mut update = MessagePatch {
            id: row.id.clone(),
            channel_id: channel.clone(),
            content: None,
            image_manifest: Some(msg.content.clone()),
            edited_timestamp: None,
        };
        cache.apply_patch(channel, &update).unwrap();
        assert_eq!(
            cache.get(channel, &row.id).unwrap().unwrap().content,
            row.content
        );
        update.content = Some(String::new());
        cache.apply_patch(channel, &update).unwrap();
        assert_eq!(
            cache.get(channel, &row.id).unwrap().unwrap().content,
            msg.content
        );
    }

    #[test]
    fn version_two_split_retries_survive_the_manifest_migration() {
        let mut db = Connection::open_in_memory().unwrap();
        db.execute_batch("PRAGMA user_version=2;
            CREATE TABLE messages(channel_id TEXT,id TEXT,author_id TEXT,content TEXT,timestamp TEXT,edited_timestamp TEXT,nonce TEXT,PRIMARY KEY(channel_id,id));
            CREATE TABLE pending(logical_id TEXT, channel_id TEXT, sender_bot_id TEXT, ciphertext TEXT,
                nonce TEXT, created_at INTEGER, state TEXT, discord_id TEXT, part_index INTEGER,part_count INTEGER, PRIMARY KEY(logical_id,part_index));
            INSERT INTO messages VALUES('10','9','20','CC1.test','2026-01-01',NULL,'nonce');
            INSERT INTO pending VALUES('id','10','20','CC3.part0','a',100,'sent','8',0,2);
            INSERT INTO pending VALUES('id','10','20','CC3.part1','b',100,'sending',NULL,1,2);").unwrap();
        let mut cache = Cache::initialize(db).unwrap();
        assert_eq!(cache.get("10", "9").unwrap().unwrap().content, "CC1.test");
        let parts = cache.batch("10", "id").unwrap();
        assert_eq!(parts.len(), 2);
        assert_eq!((parts[0].state, parts[0].part_count), (SendState::Sent, 2));
        assert_eq!(
            (parts[1].state, parts[1].part_index),
            (SendState::Unknown, 1)
        );
        assert_eq!(parts[1].discord_request_nonce, "b");
        assert_eq!(parts[1].ciphertext, "CC3.part1");
        let s = crypto::fixture();
        let (msg, bytes) = crypto::photo::prepare(&s, b"\0\0image").unwrap();
        let mut p = PendingSend::new(
            msg.logical_message_id,
            s.channel_id.clone().unwrap(),
            s.bot_id.clone().unwrap(),
            msg.content,
            msg.discord_request_nonce,
        );
        p.image = Some(bytes.clone());
        cache.save_pending(&p).unwrap();
        db = cache.connection;
        let cache = Cache::initialize(db).unwrap();
        assert_eq!(cache.image(&p.ciphertext).unwrap().unwrap(), bytes);
        assert_eq!(cache.batch("10", "id").unwrap().len(), 2);
    }

    #[test]
    fn bound_ciphertext_files_but_retain_a_live_retry_and_drop_its_last_deleted_copy() {
        let mut cache = Cache::memory().unwrap();
        let s = crypto::fixture();
        let channel = s.channel_id.as_deref().unwrap();
        let author = s.bot_id.as_deref().unwrap();
        let mut keys = Vec::new();
        for id in 0..20 {
            let (msg, blob) = crypto::photo::prepare(&s, b"\0\0picture").unwrap();
            let mut p = PendingSend::new(
                msg.logical_message_id,
                channel.into(),
                author.into(),
                msg.content,
                msg.discord_request_nonce,
            );
            p.image = Some(blob);
            if id > 0 {
                p.state = SendState::Sent;
            }
            cache.save_pending(&p).unwrap();
            keys.push(p.ciphertext);
        }
        assert!(cache.image(&keys[0]).unwrap().is_some());
        assert!(cache.image(&keys[1]).unwrap().is_none());
        assert_eq!(
            cache
                .connection
                .query_row("SELECT count(*) FROM image_blobs", [], |row| row
                    .get::<_, i64>(0))
                .unwrap(),
            17
        );
        let mut row = RawMessage {
            id: "100".into(),
            channel_id: channel.into(),
            author_id: author.into(),
            content: keys[19].clone(),
            nonce: None,
            timestamp: "2026-01-01".into(),
            edited_timestamp: None,
        };
        cache.put_gateway(channel, &row).unwrap();
        row.id = "101".into();
        cache.put_gateway(channel, &row).unwrap();
        cache.delete(channel, "100").unwrap();
        assert!(cache.image(&row.content).unwrap().is_some());
        cache.delete(channel, "101").unwrap();
        assert!(cache.image(&row.content).unwrap().is_none());
    }
}
