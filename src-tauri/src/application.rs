//! Single connection owner and narrow, domain-specific IPC.
mod images;
use crate::{
    cache::{snowflake_cmp, Cache, PendingSend, SendState},
    crypto::{self, PublicProfile},
    discord::{
        ConnectionState, DiscordEvent, FailureKind, GatewayHandle, RawMessage, SerenityTransport,
    },
    secrets::{SecretStore, Secrets},
    sync::SyncEngine,
    transfer::{self, StagedTransfer},
};
use base64::{engine::general_purpose::STANDARD, Engine};
use serde::Serialize;
use std::{
    collections::{BTreeMap, BTreeSet},
    fs::{File, OpenOptions},
    path::Path,
    sync::{
        atomic::{AtomicU64, AtomicUsize, Ordering},
        Arc, Mutex,
    },
    time::{Duration, Instant},
};
use tauri::{AppHandle, Emitter, Manager, State};
use tokio::{sync::mpsc, task::JoinHandle};
use zeroize::Zeroizing;

type AppResult<T> = Result<T, String>;
const INTERNAL: &str = "アプリの状態を読み書きできません。再起動してください。";
const IMPORT_LIMIT: usize = 1_048_576;

#[derive(Clone, Serialize)]
pub struct ConnectionView {
    status: ConnectionState,
    error: Option<String>,
}
#[derive(Serialize)]
pub struct ConfigView {
    can_attach_files: Option<bool>,
    standard_post_bytes: Option<usize>,
    token_registered: bool,
    bot_id: Option<String>,
    bot_name: Option<String>,
    channel_id: Option<String>,
    channel_name: Option<String>,
    room_id: Option<String>,
    active_key_id: Option<String>,
    display_name: String,
}
#[derive(Serialize)]
pub struct ViewMessage {
    id: String,
    image_id: Option<String>,
    #[serde(skip)]
    source_ids: Vec<String>,
    #[serde(skip)]
    needs_earlier_parts: bool,
    parts_received: usize,
    parts_total: usize,
    author_id: String,
    display_name: String,
    timestamp: String,
    body: Option<String>,
    error: Option<String>,
    logical_message_id: Option<String>,
    own: bool,
}
#[derive(Serialize)]
pub struct PendingView {
    logical_message_id: String,
    parts_sent: usize,
    parts_total: usize,
    status: SendState,
    error: Option<String>,
    created_at: String,
    can_retry: bool,
}
#[derive(Serialize)]
pub struct Snapshot {
    view_revision: String,
    connection: ConnectionView,
    config: ConfigView,
    own_profile: Option<PublicProfile>,
    trusted_profiles: Vec<PublicProfile>,
    messages: Vec<ViewMessage>,
    pending: Vec<PendingView>,
    has_more: bool,
}
impl Snapshot {
    fn visible_ids(&self) -> Vec<String> {
        self.messages
            .iter()
            .flat_map(|m| m.source_ids.iter().cloned())
            .collect()
    }
}
#[derive(Serialize)]
pub struct SendResult {
    logical_message_id: String,
    status: SendState,
    error: Option<String>,
}
#[derive(Serialize)]
pub struct ExportResult {
    data_base64: String,
    passphrase: String,
    filename: String,
    saved: bool,
}
#[derive(Serialize)]
pub struct ImportPreview {
    preview_id: String,
    kind: String,
    room_id: String,
    channel_id: String,
    profiles: Vec<PublicProfile>,
    active_key_id: String,
}
struct Staged {
    id: String,
    created: Instant,
    revision: u64,
    transfer: StagedTransfer,
}
struct Session {
    engine: Arc<SyncEngine>,
    gateway: GatewayHandle,
    events: JoinHandle<()>,
    sync_task: Arc<Mutex<Option<JoinHandle<()>>>>,
}
struct Meta {
    connection: ConnectionView,
    can_attach_files: Option<bool>,
    bot_name: Option<String>,
    channel_name: Option<String>,
    remote_has_more: bool,
    gateway_online: bool,
}
pub struct Core {
    projection: Mutex<()>,
    image_views: Mutex<BTreeMap<String, String>>,
    image_gate: tokio::sync::Mutex<()>,
    image_downloads: tokio::sync::Semaphore,
    view_revision: AtomicU64,
    secrets: Mutex<Secrets>,
    store: SecretStore,
    cache: Arc<Mutex<Cache>>,
    meta: Mutex<Meta>,
    session: tokio::sync::Mutex<Option<Session>>,
    operation: tokio::sync::Mutex<()>,
    staged: Mutex<Option<Staged>>,
    generation: AtomicU64,
    revision: AtomicU64,
    display_limit: AtomicUsize,
    fatal: Option<String>,
    _profile_lock: File,
}
impl Core {
    fn open(directory: &Path) -> AppResult<Self> {
        std::fs::create_dir_all(directory).map_err(|_| INTERNAL.to_owned())?;
        let profile_lock = OpenOptions::new()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .open(directory.join("profile.lock"))
            .map_err(|_| INTERNAL.to_owned())?;
        profile_lock.try_lock().map_err(|_| {
            "CipherChannelは既に起動しています。既存のウィンドウを使用してください。".to_owned()
        })?;
        let store = SecretStore::new(directory.join("secrets.dpapi"));
        let (secrets, fatal) = match store.load() {
            Ok(Some(secrets)) => (secrets, None),
            Ok(None) => (Secrets::new("自分").map_err(|e| e.to_string())?, None),
            // Never silently replace a corrupt or foreign DPAPI identity.
            Err(error) => (
                Secrets::new("自分").map_err(|e| e.to_string())?,
                Some(error.to_string()),
            ),
        };
        let cache = Cache::open(directory.join("ciphertext.sqlite3")).map_err(|e| e.to_string())?;
        let status = if fatal.is_some() {
            ConnectionState::ConfigurationError
        } else {
            ConnectionState::Disconnected
        };
        Ok(Self {
            projection: Mutex::new(()),
            image_views: Mutex::new(BTreeMap::new()),
            image_gate: tokio::sync::Mutex::new(()),
            image_downloads: tokio::sync::Semaphore::new(2),
            view_revision: AtomicU64::new(0),
            secrets: Mutex::new(secrets),
            store,
            cache: Arc::new(Mutex::new(cache)),
            meta: Mutex::new(Meta {
                can_attach_files: None,
                connection: ConnectionView {
                    status,
                    error: fatal.clone(),
                },
                bot_name: None,
                channel_name: None,
                remote_has_more: true,
                gateway_online: false,
            }),
            session: tokio::sync::Mutex::new(None),
            operation: tokio::sync::Mutex::new(()),
            staged: Mutex::new(None),
            generation: AtomicU64::new(0),
            revision: AtomicU64::new(0),
            display_limit: AtomicUsize::new(100),
            fatal,
            _profile_lock: profile_lock,
        })
    }
    fn check(&self) -> AppResult<()> {
        if let Some(error) = &self.fatal {
            Err(error.clone())
        } else {
            Ok(())
        }
    }
    fn secrets(&self) -> AppResult<Secrets> {
        self.secrets
            .lock()
            .map(|s| s.clone())
            .map_err(|_| INTERNAL.into())
    }
    fn persist(&self, candidate: Secrets) -> AppResult<()> {
        self.check()?;
        candidate.validate().map_err(|e| e.to_string())?;
        let mut current = self.secrets.lock().map_err(|_| INTERNAL.to_owned())?;
        // Atomic, OS-protected commit must succeed before changing the in-memory profile.
        self.store.save(&candidate).map_err(|e| e.to_string())?;
        *current = candidate;
        self.revision.fetch_add(1, Ordering::SeqCst);
        Ok(())
    }
    fn status(&self, status: ConnectionState, error: Option<String>) {
        if let Ok(mut meta) = self.meta.lock() {
            meta.connection = ConnectionView { status, error };
        }
    }
    fn snapshot(&self) -> AppResult<Snapshot> {
        let _projection = self.projection.lock().map_err(|_| INTERNAL.to_owned())?;
        let secrets = self.secrets()?;
        let channel = secrets.channel_id.as_deref().unwrap_or("");
        let (rows, pending) = {
            let cache = self.cache.lock().map_err(|_| INTERNAL.to_owned())?;
            let mut rows = Vec::new();
            let mut before: Option<String> = None;
            loop {
                let page = cache
                    .messages(channel, before.as_deref(), 10000)
                    .map_err(|e| e.to_string())?;
                let more = page.len() == 10000;
                before = page.first().map(|m| m.id.clone());
                rows.extend(page);
                if !more {
                    break;
                }
            }
            (
                rows,
                cache.summaries(channel, None).map_err(|e| e.to_string())?,
            )
        };
        let mut messages = project_messages(&secrets, rows);
        let limit = self.display_limit.load(Ordering::SeqCst);
        let more_cached = messages.len() > limit;
        if more_cached {
            messages.drain(..messages.len() - limit);
        }
        *self.image_views.lock().map_err(|_| INTERNAL.to_owned())? = messages
            .iter()
            .filter_map(|m| m.image_id.as_ref().map(|img| (m.id.clone(), img.clone())))
            .collect();
        let now = chrono::Utc::now().timestamp();
        let pending = pending
            .into_iter()
            .map(|p| {
                let can_retry =
                    p.can_retry(now) && secrets.bot_id.as_ref() == Some(&p.sender_bot_id);
                PendingView {
                    logical_message_id: p.logical_message_id,
                    parts_sent: p.sent,
                    parts_total: p.total,
                    status: p.state,
                    error: match p.state {
                        SendState::Unknown => Some(
                            "送信結果を履歴と照合しています。新規投稿として再送しないでください。"
                                .into(),
                        ),
                        SendState::Failed => {
                            Some("送信に失敗しました。接続設定を確認してください。".into())
                        }
                        _ => None,
                    },
                    created_at: chrono::DateTime::from_timestamp(p.created_at, 0)
                        .map(|d| d.to_rfc3339())
                        .unwrap_or_default(),
                    can_retry,
                }
            })
            .collect();
        let meta = self.meta.lock().map_err(|_| INTERNAL.to_owned())?;
        Ok(Snapshot {
            view_revision: (self.view_revision.fetch_add(1, Ordering::SeqCst) + 1).to_string(),
            connection: meta.connection.clone(),
            config: ConfigView {
                can_attach_files: meta.can_attach_files,
                standard_post_bytes: crypto::standard_limit(&secrets),
                token_registered: secrets.bot_token.is_some(),
                bot_id: secrets.bot_id.clone(),
                bot_name: meta.bot_name.clone(),
                channel_id: secrets.channel_id.clone(),
                channel_name: meta.channel_name.clone(),
                room_id: secrets.room.as_ref().map(|r| r.room_id.clone()),
                active_key_id: secrets.room.as_ref().map(|r| r.active_key_id.clone()),
                display_name: secrets.display_name.clone(),
            },
            own_profile: secrets.public_profile().ok(),
            trusted_profiles: secrets.trusted_profiles.values().cloned().collect(),
            messages,
            pending,
            has_more: more_cached || meta.remote_has_more,
        })
    }
    fn emit(&self, app: &AppHandle) {
        if let Ok(snapshot) = self.snapshot() {
            let _ = app.emit("state_changed", &snapshot);
        }
    }
    async fn engine(&self) -> AppResult<Arc<SyncEngine>> {
        self.session
            .lock()
            .await
            .as_ref()
            .map(|s| s.engine.clone())
            .ok_or_else(|| "Discordに接続してください。下書きは保持されています。".into())
    }
    async fn stop(&self) {
        self.generation.fetch_add(1, Ordering::SeqCst);
        if let Some(session) = self.session.lock().await.take() {
            session.events.abort();
            if let Ok(mut job) = session.sync_task.lock() {
                if let Some(job) = job.take() {
                    job.abort();
                }
            }
            session.gateway.shutdown().await;
        }
        if let Ok(mut meta) = self.meta.lock() {
            meta.gateway_online = false;
            meta.can_attach_files = None;
        }
        self.status(ConnectionState::Disconnected, None);
    }
    async fn fetch_earlier_page(&self, engine: &SyncEngine, channel: &str) -> AppResult<()> {
        let oldest = self
            .cache
            .lock()
            .map_err(|_| INTERNAL.to_owned())?
            .oldest_id(channel)
            .map_err(|e| e.to_string())?;
        let before = match (oldest, engine.history_cursor()) {
            (Some(a), Some(b)) => Some(if snowflake_cmp(&a, &b).is_lt() { a } else { b }),
            (a, b) => a.or(b),
        };
        let more = match before {
            Some(before) => {
                engine
                    .load_older(&before)
                    .await
                    .map_err(|e| e.to_string())?
                    .has_more
            }
            None => false,
        };
        self.meta
            .lock()
            .map_err(|_| INTERNAL.to_owned())?
            .remote_has_more = more;
        Ok(())
    }

    // A boundary can cut a logical message in two. Follow a verified missing
    // beginning by at most one extra page per user action or reconnect. Missing
    // or deleted pieces must never result in an unbounded history scan.
    async fn complete_boundary(&self, engine: &SyncEngine, snapshot: &Snapshot) -> AppResult<()> {
        if snapshot.messages.iter().any(|m| m.needs_earlier_parts)
            && self
                .meta
                .lock()
                .map_err(|_| INTERNAL.to_owned())?
                .remote_has_more
        {
            if let Some(channel) = &snapshot.config.channel_id {
                self.fetch_earlier_page(engine, channel).await?;
            }
        }
        Ok(())
    }

    fn start_sync(
        self: &Arc<Self>,
        app: AppHandle,
        engine: Arc<SyncEngine>,
        generation: u64,
        slot: &Arc<Mutex<Option<JoinHandle<()>>>>,
    ) {
        let Ok(mut task) = slot.lock() else {
            return;
        };
        if let Some(previous) = task.take() {
            previous.abort();
        }
        let weak = Arc::downgrade(self);
        *task = Some(tokio::spawn(async move {
            let mut result = Ok(());
            for attempt in 0..3 {
                result = engine.synchronize().await;
                if !matches!(&result, Err(e) if matches!(e.kind, FailureKind::Network | FailureKind::RateLimited))
                {
                    break;
                }
                if attempt < 2 {
                    tokio::time::sleep(Duration::from_secs(1 << attempt)).await;
                }
            }
            let Some(core) = weak.upgrade() else {
                return;
            };
            if core.generation.load(Ordering::SeqCst) != generation {
                return;
            }
            match result {
                Ok(()) => {
                    if let Ok(snapshot) = core.snapshot() {
                        // Failure to fetch an optional older page leaves the
                        // explicit history action available and the body hidden.
                        let _ = core.complete_boundary(&engine, &snapshot).await;
                    }
                    if core.generation.load(Ordering::SeqCst) != generation {
                        return;
                    }
                    if core.meta.lock().is_ok_and(|meta| meta.gateway_online) {
                        core.status(ConnectionState::Connected, None);
                    }
                }
                Err(error) => core.status(
                    if error.is_configuration() {
                        ConnectionState::ConfigurationError
                    } else {
                        ConnectionState::Disconnected
                    },
                    Some(error.to_string()),
                ),
            }
            core.emit(&app);
        }));
    }
    async fn connect(
        self: &Arc<Self>,
        app: AppHandle,
        token: Option<String>,
        channel_input: String,
        display_name: String,
    ) -> AppResult<Snapshot> {
        let _operation = self.operation.lock().await;
        self.check()?;
        let mut candidate = self.secrets()?;
        if let Some(token) = token {
            let token = Zeroizing::new(token);
            candidate.bot_token = Some(token.trim().to_owned());
        }
        candidate.display_name = display_name.trim().to_owned();
        let token = candidate
            .bot_token
            .as_deref()
            .ok_or_else(|| "Botトークンを入力してください。".to_owned())?;
        let transport = Arc::new(SerenityTransport::new(token).map_err(|e| e.to_string())?);
        self.stop().await;
        self.status(ConnectionState::Connecting, None);
        self.emit(&app);
        let info = match transport.validate_channel(&channel_input).await {
            Ok(info) => info,
            Err(error) => {
                self.status(
                    if error.is_configuration() || error.kind == FailureKind::InvalidInput {
                        ConnectionState::ConfigurationError
                    } else {
                        ConnectionState::Disconnected
                    },
                    Some(error.to_string()),
                );
                self.emit(&app);
                return Err(error.to_string());
            }
        };
        if candidate
            .bot_id
            .as_ref()
            .is_some_and(|id| *id != info.bot_id)
        {
            return Err(
                "登録済みプロフィールと異なるBotです。同じBotのトークンを使用してください。".into(),
            );
        }
        if candidate
            .room
            .as_ref()
            .is_some_and(|r| r.channel_id != info.channel_id)
        {
            return Err(
                "既存ルームのチャンネルと一致しません。ルームと同じチャンネルを指定してください。"
                    .into(),
            );
        }
        candidate.bot_id = Some(info.bot_id);
        candidate.channel_id = Some(info.channel_id.clone());
        candidate.validate().map_err(|e| e.to_string())?;
        self.persist(candidate)?;
        self.stop().await;
        let generation = self.generation.load(Ordering::SeqCst);
        {
            let mut meta = self.meta.lock().map_err(|_| INTERNAL.to_owned())?;
            meta.bot_name = Some(info.bot_name);
            meta.can_attach_files = Some(info.can_attach_files);
            meta.channel_name = Some(info.channel_name);
            meta.connection = ConnectionView {
                status: ConnectionState::Connecting,
                error: None,
            };
            meta.remote_has_more = true;
        }
        let engine = Arc::new(SyncEngine::new(
            info.channel_id.clone(),
            transport.clone(),
            self.cache.clone(),
        ));
        if let Ok(snapshot) = self.snapshot() {
            engine.mark_visible(&snapshot.visible_ids());
        }
        let (tx, mut rx) = mpsc::unbounded_channel();
        let gateway = transport
            .start_gateway(info.channel_id, tx)
            .await
            .map_err(|e| e.to_string())?;
        let weak = Arc::downgrade(self);
        let event_engine = engine.clone();
        let event_app = app.clone();
        let sync_task = Arc::new(Mutex::new(None));
        let event_slot = sync_task.clone();
        let events = tokio::spawn(async move {
            while let Some(event) = rx.recv().await {
                let Some(core) = weak.upgrade() else {
                    break;
                };
                if core.generation.load(Ordering::SeqCst) != generation {
                    break;
                }
                match event {
                    DiscordEvent::Ready => {
                        if let Ok(snapshot) = core.snapshot() {
                            event_engine.mark_visible(&snapshot.visible_ids());
                        }
                        if let Ok(mut meta) = core.meta.lock() {
                            meta.gateway_online = true;
                        }
                        core.status(ConnectionState::Reconnecting, None);
                        core.start_sync(
                            event_app.clone(),
                            event_engine.clone(),
                            generation,
                            &event_slot,
                        );
                    }
                    DiscordEvent::State(state) => {
                        if let Ok(mut meta) = core.meta.lock() {
                            meta.gateway_online = state == ConnectionState::Connected;
                        }
                        if state != ConnectionState::Connected {
                            core.status(state, None);
                        }
                    }
                    DiscordEvent::Error(error) => core.status(
                        if error.is_configuration() {
                            ConnectionState::ConfigurationError
                        } else {
                            ConnectionState::Disconnected
                        },
                        Some(error.to_string()),
                    ),
                    event => {
                        if let Err(error) = event_engine.apply_event(event).await {
                            core.status(
                                if error.is_configuration() {
                                    ConnectionState::ConfigurationError
                                } else {
                                    ConnectionState::Disconnected
                                },
                                Some(error.to_string()),
                            );
                        }
                    }
                }
                core.emit(&event_app);
            }
        });
        *self.session.lock().await = Some(Session {
            engine,
            gateway,
            events,
            sync_task,
        });
        self.emit(&app);
        self.snapshot()
    }
}

/// Verify each post's author and signature before it can claim a logical ID.
/// Check conflicts across the complete history before exposing ANY body.
fn project_messages(secrets: &Secrets, mut rows: Vec<RawMessage>) -> Vec<ViewMessage> {
    rows.sort_by(|a, b| snowflake_cmp(&a.id, &b.id));
    let mut output: Vec<ViewMessage> = Vec::new();
    let mut logical: BTreeMap<String, (usize, Option<crypto::Assembly>)> = BTreeMap::new();
    for row in rows {
        let mut view = ViewMessage {
            image_id: None,
            source_ids: vec![row.id.clone()],
            id: row.id,
            own: secrets.bot_id.as_ref() == Some(&row.author_id),
            author_id: row.author_id,
            timestamp: row.timestamp,
            display_name: "検証できない投稿".into(),
            body: None,
            error: None,
            logical_message_id: None,
            parts_received: 0,
            parts_total: 1,
            needs_earlier_parts: false,
        };
        match crypto::verify_post(secrets, &row.content, &view.author_id, &row.channel_id) {
            Ok(post) => {
                let id = post.logical_id().to_owned();
                view.logical_message_id = Some(id.clone());
                view.display_name = post.display_name.clone();
                if let Some((index, group)) = logical.get_mut(&id) {
                    if group
                        .as_mut()
                        .is_some_and(|assembly| assembly.insert(post).is_ok())
                    {
                        output[*index].source_ids.push(view.id);
                        continue;
                    }
                    // Never finish a previously conflicted group, even if a later
                    // duplicate would otherwise make the set look complete.
                    *group = None;
                    output[*index].error = Some(
                        "同じメッセージ識別子に異なる内容があります。競合のため表示しません。"
                            .into(),
                    );
                    view.error = Some("メッセージ識別子の競合を検出しました。".into());
                } else {
                    logical.insert(id, (output.len(), Some(crypto::Assembly::new(post))));
                }
            }
            Err(error) => view.error = Some(error.to_string()),
        }
        output.push(view);
    }
    for (index, group) in logical.into_values() {
        let Some(group) = group else {
            continue;
        };
        let view = &mut output[index];
        (view.parts_received, view.parts_total) = group.progress();
        if view.parts_received < view.parts_total {
            view.needs_earlier_parts = group.needs_earlier_parts();
            continue;
        }
        match group.image_id(secrets) {
            Ok(Some(id)) => view.image_id = Some(id),
            Ok(None) => match group.finish(secrets) {
                Ok(message) => view.body = Some(message.plaintext),
                Err(error) => view.error = Some(error.to_string()),
            },
            Err(error) => view.error = Some(error.to_string()),
        }
    }
    output
}
#[tauri::command]
async fn get_snapshot(state: State<'_, Arc<Core>>) -> AppResult<Snapshot> {
    let snapshot = state.snapshot()?;
    if let Ok(engine) = state.engine().await {
        engine.mark_visible(&snapshot.visible_ids());
    }
    Ok(snapshot)
}
#[tauri::command]
async fn connect(
    app: AppHandle,
    state: State<'_, Arc<Core>>,
    token: Option<String>,
    channel_input: String,
    display_name: String,
) -> AppResult<Snapshot> {
    let result = state
        .inner()
        .connect(app.clone(), token, channel_input, display_name)
        .await;
    if let Err(error) = &result {
        // Preserve the typed connection classification set by validation, including network failure.
        if state
            .meta
            .lock()
            .is_ok_and(|m| m.connection.status == ConnectionState::Connecting)
        {
            state.status(ConnectionState::ConfigurationError, Some(error.clone()));
        }
        state.emit(&app);
    }
    result
}
#[tauri::command]
async fn disconnect(app: AppHandle, state: State<'_, Arc<Core>>) -> AppResult<Snapshot> {
    let _operation = state.operation.lock().await;
    state.stop().await;
    state.emit(&app);
    state.snapshot()
}
#[tauri::command]
async fn delete_token(app: AppHandle, state: State<'_, Arc<Core>>) -> AppResult<Snapshot> {
    let _operation = state.operation.lock().await;
    let mut candidate = state.secrets()?;
    candidate.bot_token = None;
    state.persist(candidate)?;
    state.stop().await;
    state.emit(&app);
    state.snapshot()
}
#[tauri::command]
async fn create_room(app: AppHandle, state: State<'_, Arc<Core>>) -> AppResult<Snapshot> {
    let _operation = state.operation.lock().await;
    let mut candidate = state.secrets()?;
    candidate.public_profile().map_err(|e| e.to_string())?;
    candidate.create_room().map_err(|e| e.to_string())?;
    state.persist(candidate)?;
    state.emit(&app);
    state.snapshot()
}
#[tauri::command]
async fn rotate_key(app: AppHandle, state: State<'_, Arc<Core>>) -> AppResult<Snapshot> {
    let _operation = state.operation.lock().await;
    let mut candidate = state.secrets()?;
    candidate.rotate_room_key().map_err(|e| e.to_string())?;
    state.persist(candidate)?;
    state.emit(&app);
    state.snapshot()
}
#[tauri::command]
fn export_profile(state: State<'_, Arc<Core>>) -> AppResult<String> {
    state.check()?;
    serde_json::to_string_pretty(
        &state
            .secrets()?
            .public_profile()
            .map_err(|e| e.to_string())?,
    )
    .map_err(|_| INTERNAL.into())
}
#[tauri::command]
async fn register_profile(
    app: AppHandle,
    state: State<'_, Arc<Core>>,
    profile_json: String,
    fingerprint: String,
) -> AppResult<Snapshot> {
    if profile_json.len() > 4096 {
        return Err("公開プロフィールが大きすぎます。".into());
    }
    let profile: PublicProfile = serde_json::from_str(&profile_json)
        .map_err(|_| "公開プロフィールの形式が不正です。".to_owned())?;
    let _operation = state.operation.lock().await;
    let mut candidate = state.secrets()?;
    candidate
        .trust_profile(profile, fingerprint.trim())
        .map_err(|e| e.to_string())?;
    state.persist(candidate)?;
    state.emit(&app);
    state.snapshot()
}
#[tauri::command]
async fn export_transfer(state: State<'_, Arc<Core>>, kind: String) -> AppResult<ExportResult> {
    state.check()?;
    if kind != "invite" && kind != "backup" {
        return Err("出力形式が不正です。".into());
    }
    let secrets = state.secrets()?;
    tokio::task::spawn_blocking(move || {
        let export = if kind == "invite" {
            transfer::export_invite(&secrets)
        } else {
            transfer::export_backup(&secrets)
        }
        .map_err(|e| e.to_string())?;
        let filename = format!("cipherchannel-{kind}.age");
        let path = rfd::FileDialog::new()
            .set_title("暗号化ファイルの保存")
            .add_filter("age暗号化ファイル", &["age"])
            .set_file_name(&filename)
            .save_file()
            .ok_or_else(|| "保存をキャンセルしました。".to_owned())?;
        let (bytes, passphrase) = export.into_parts();
        crate::secrets::atomic_write(&path, &bytes).map_err(|e| e.to_string())?;
        Ok(ExportResult {
            data_base64: String::new(),
            passphrase,
            filename,
            saved: true,
        })
    })
    .await
    .map_err(|_| INTERNAL.to_owned())?
}
#[tauri::command]
async fn preview_import(
    state: State<'_, Arc<Core>>,
    data_base64: String,
    passphrase: String,
) -> AppResult<ImportPreview> {
    state.check()?;
    if data_base64.len() > IMPORT_LIMIT.div_ceil(3) * 4 || passphrase.len() > 1024 {
        return Err("取り込むファイルまたは解除コードが大きすぎます。".into());
    }
    let bytes = STANDARD
        .decode(data_base64)
        .map_err(|_| "暗号化ファイルの形式が不正です。".to_owned())?;
    if bytes.len() > IMPORT_LIMIT {
        return Err("暗号化ファイルは1MiB以下にしてください。".into());
    }
    let passphrase = Zeroizing::new(passphrase);
    let revision = state.revision.load(Ordering::SeqCst);
    let staged = tokio::task::spawn_blocking(move || {
        transfer::inspect_transfer(&bytes, &passphrase).map_err(|e| e.to_string())
    })
    .await
    .map_err(|_| INTERNAL.to_owned())??;
    let preview_id = crypto::random_id().map_err(|e| e.to_string())?;
    let preview = match &staged {
        StagedTransfer::Invite(invite) => {
            let p = invite.preview();
            ImportPreview {
                preview_id: preview_id.clone(),
                kind: "invite".into(),
                room_id: p.room_id,
                channel_id: p.channel_id,
                profiles: p.profiles,
                active_key_id: p.key_id,
            }
        }
        StagedTransfer::Backup(secrets) => ImportPreview {
            preview_id: preview_id.clone(),
            kind: "backup".into(),
            room_id: secrets
                .room
                .as_ref()
                .map(|r| r.room_id.clone())
                .unwrap_or_default(),
            channel_id: secrets.channel_id.clone().unwrap_or_default(),
            profiles: secrets.trusted_profiles.values().cloned().collect(),
            active_key_id: secrets
                .room
                .as_ref()
                .map(|r| r.active_key_id.clone())
                .unwrap_or_default(),
        },
    };
    *state.staged.lock().map_err(|_| INTERNAL.to_owned())? = Some(Staged {
        id: preview_id,
        created: Instant::now(),
        revision,
        transfer: staged,
    });
    Ok(preview)
}
#[tauri::command]
async fn apply_import(
    app: AppHandle,
    state: State<'_, Arc<Core>>,
    preview_id: String,
    fingerprints: Vec<String>,
    activate_key: bool,
) -> AppResult<Snapshot> {
    let _operation = state.operation.lock().await;
    state.check()?;
    let candidate = {
        let staged = state.staged.lock().map_err(|_| INTERNAL.to_owned())?;
        let staged = staged
            .as_ref()
            .ok_or_else(|| "先にファイルを確認してください。".to_owned())?;
        if staged.id != preview_id
            || staged.created.elapsed() > Duration::from_secs(300)
            || staged.revision != state.revision.load(Ordering::SeqCst)
        {
            return Err("確認後に設定が変わったか、確認が期限切れです。ファイルをもう一度確認してください。".into());
        }
        match &staged.transfer {
            StagedTransfer::Invite(invite) => {
                let mut candidate = transfer::apply_invite(&state.secrets()?, invite, activate_key)
                    .map_err(|e| e.to_string())?;
                let profiles = invite.preview().profiles;
                let allowed = profiles
                    .iter()
                    .map(|p| p.fingerprint.clone())
                    .collect::<BTreeSet<_>>();
                if fingerprints.iter().any(|f| !allowed.contains(f)) {
                    return Err("確認する指紋が招待と一致しません。".into());
                }
                for profile in profiles {
                    if fingerprints.contains(&profile.fingerprint) {
                        let fingerprint = profile.fingerprint.clone();
                        candidate
                            .trust_profile(profile, &fingerprint)
                            .map_err(|e| e.to_string())?;
                    }
                }
                candidate
            }
            StagedTransfer::Backup(backup) => {
                let mut candidate = backup.clone();
                candidate.bot_token = None;
                candidate
            }
        }
    };
    state.persist(candidate)?;
    *state.staged.lock().map_err(|_| INTERNAL.to_owned())? = None;
    state.stop().await;
    state.display_limit.store(100, Ordering::SeqCst);
    state.emit(&app);
    state.snapshot()
}
#[tauri::command]
async fn load_older(app: AppHandle, state: State<'_, Arc<Core>>) -> AppResult<Snapshot> {
    let _operation = state.operation.lock().await;
    state.check()?;
    let engine = state.engine().await?;
    let secrets = state.secrets()?;
    let channel = secrets
        .channel_id
        .as_deref()
        .ok_or_else(|| "チャンネルを設定してください。".to_owned())?;
    let limit = state.display_limit.fetch_add(100, Ordering::SeqCst) + 100;
    // The display limit refers to chat messages, not to Discord posts.
    let mut snapshot = state.snapshot()?;
    if snapshot.messages.len() < limit && snapshot.has_more {
        state.fetch_earlier_page(&engine, channel).await?;
        snapshot = state.snapshot()?;
    }
    state.complete_boundary(&engine, &snapshot).await?;
    let ids = state.snapshot()?.visible_ids();
    engine.mark_visible(&ids);
    engine
        .reconcile_ids(&ids)
        .await
        .map_err(|e| e.to_string())?;
    state.emit(&app);
    state.snapshot()
}
fn pending_result(core: &Core, logical_id: String, error: Option<String>) -> AppResult<SendResult> {
    let secrets = core.secrets()?;
    let summary = core
        .cache
        .lock()
        .map_err(|_| INTERNAL.to_owned())?
        .summaries(
            secrets.channel_id.as_deref().unwrap_or(""),
            Some(&logical_id),
        )
        .map_err(|e| e.to_string())?
        .pop();
    // A failure before the atomic save leaves nothing to retry. Keep the
    // draft editable instead of binding it to a nonexistent operation.
    let Some(pending) = summary else {
        return Err(error.unwrap_or_else(|| INTERNAL.to_owned()));
    };
    let status = match pending.state {
        SendState::Sending | SendState::Queued => SendState::Unknown,
        other => other,
    };
    Ok(SendResult {
        logical_message_id: logical_id,
        status,
        error: if status == SendState::Sent {
            None
        } else {
            error
        },
    })
}
#[tauri::command]
async fn send_message(
    app: AppHandle,
    state: State<'_, Arc<Core>>,
    body: String,
    format: crypto::MessageFormat,
) -> AppResult<SendResult> {
    let _operation = state.operation.lock().await;
    state.check()?;
    let body = Zeroizing::new(body);
    if body.len() > crypto::MAX_BODY_BYTES {
        return Err(crypto::CryptoError::BodyTooLong.to_string());
    }
    if state
        .meta
        .lock()
        .map_err(|_| INTERNAL.to_owned())?
        .connection
        .status
        != ConnectionState::Connected
    {
        return Err("接続の完了を待ってから送信してください。下書きは保持されています。".into());
    }
    let engine = state.engine().await?;
    let secrets = state.secrets()?;
    let posts = crypto::prepare_posts(&secrets, &body, format).map_err(|e| e.to_string())?;
    drop(body);
    let logical_id = posts
        .first()
        .ok_or_else(|| INTERNAL.to_owned())?
        .logical_message_id
        .clone();
    let parts = PendingSend::from_posts(
        posts,
        secrets
            .channel_id
            .as_deref()
            .ok_or_else(|| INTERNAL.to_owned())?,
        secrets
            .bot_id
            .as_deref()
            .ok_or_else(|| INTERNAL.to_owned())?,
    )
    .map_err(|e| e.to_string())?;
    drop(secrets);
    let result = engine.send_batch(parts).await;
    finish_send(state.inner(), &app, engine, logical_id, result).await
}
async fn finish_send(
    state: &Arc<Core>,
    app: &AppHandle,
    engine: Arc<SyncEngine>,
    logical_id: String,
    result: Result<RawMessage, crate::discord::DiscordFailure>,
) -> AppResult<SendResult> {
    let response = pending_result(
        state,
        logical_id,
        result.as_ref().err().map(ToString::to_string),
    )?;
    if result
        .as_ref()
        .is_err_and(|e| matches!(e.kind, FailureKind::Network | FailureKind::RateLimited))
    {
        if let Some(session) = state.session.lock().await.as_ref() {
            state.start_sync(
                app.clone(),
                engine,
                state.generation.load(Ordering::SeqCst),
                &session.sync_task,
            );
        }
    }
    if let Err(error) = &result {
        if error.is_configuration() {
            state.status(ConnectionState::ConfigurationError, Some(error.to_string()));
        }
    }
    state.emit(app);
    Ok(response)
}

fn verify_retry(secrets: &Secrets, parts: &[PendingSend]) -> AppResult<()> {
    Cache::check_batch(parts).map_err(|err| err.to_string())?;
    let mut group: Option<crypto::Assembly> = None;
    for part in parts {
        if secrets.bot_id.as_ref() != Some(&part.sender_bot_id) {
            return Err("送信した本人のBotで接続してください。".into());
        }
        let post = crypto::verify_post(
            secrets,
            &part.ciphertext,
            &part.sender_bot_id,
            &part.channel_id,
        )
        .map_err(|e| e.to_string())?;
        if post.logical_id() != part.logical_message_id {
            return Err("保存された送信情報が一致しません。".into());
        }
        if let Some(blob) = &part.image {
            let packet = crypto::photo::open(secrets, &post, blob).map_err(|e| e.to_string())?;
            crate::media::split(&packet)?;
            return Ok(());
        }
        if let Some(assembly) = &mut group {
            assembly.insert(post).map_err(|e| e.to_string())?;
        } else {
            group = Some(crypto::Assembly::new(post));
        }
    }
    let complete = group
        .ok_or_else(|| INTERNAL.to_owned())?
        .finish(secrets)
        .map_err(|err| err.to_string())?;
    drop(Zeroizing::new(complete.plaintext));
    Ok(())
}
#[tauri::command]
async fn retry_send(
    app: AppHandle,
    state: State<'_, Arc<Core>>,
    logical_message_id: String,
) -> AppResult<SendResult> {
    let _operation = state.operation.lock().await;
    state.check()?;
    if state
        .meta
        .lock()
        .map_err(|_| INTERNAL.to_owned())?
        .connection
        .status
        != ConnectionState::Connected
    {
        return Err("再送する前にDiscordへ接続してください。".into());
    }
    let engine = state.engine().await?;
    let secrets = state.secrets()?;
    let parts = state
        .cache
        .lock()
        .map_err(|_| INTERNAL.to_owned())?
        .batch(
            secrets.channel_id.as_deref().unwrap_or(""),
            &logical_message_id,
        )
        .map_err(|e| e.to_string())?;
    if parts.is_empty() {
        return Err("送信要求が見つかりません。".into());
    }
    verify_retry(&secrets, &parts)?;
    drop(secrets);
    let result = engine.retry(&logical_message_id).await;
    finish_send(state.inner(), &app, engine, logical_message_id, result).await
}
pub fn run() {
    let app = tauri::Builder::default()
        .setup(|app| {
            let directory = app.path().app_data_dir()?;
            let core = Arc::new(Core::open(&directory).map_err(std::io::Error::other)?);
            app.manage(core.clone());
            let handle = app.handle().clone();
            tauri::async_runtime::spawn(async move {
                if core.check().is_err() {
                    return;
                }
                if let Ok(secrets) = core.secrets() {
                    if secrets.bot_token.is_some() {
                        if let Some(channel) = secrets.channel_id.clone() {
                            if let Err(error) = core
                                .connect(
                                    handle.clone(),
                                    None,
                                    channel,
                                    secrets.display_name.clone(),
                                )
                                .await
                            {
                                if core.meta.lock().is_ok_and(|m| {
                                    m.connection.status == ConnectionState::Connecting
                                }) {
                                    core.status(ConnectionState::ConfigurationError, Some(error));
                                }
                                core.emit(&handle);
                            }
                        }
                    }
                }
            });
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            get_snapshot,
            connect,
            disconnect,
            delete_token,
            create_room,
            rotate_key,
            export_profile,
            register_profile,
            export_transfer,
            preview_import,
            apply_import,
            load_older,
            send_message,
            images::prepare_image,
            images::send_image,
            images::load_image,
            images::save_image,
            retry_send
        ])
        .build(tauri::generate_context!())
        .expect("CipherChannelを起動できませんでした");
    app.run(|handle, event| {
        if let tauri::RunEvent::Exit = event {
            let core = handle.state::<Arc<Core>>().inner().clone();
            tauri::async_runtime::block_on(core.stop());
        }
    });
}
#[cfg(test)]
mod tests {
    use super::*;
    fn fixture() -> Secrets {
        let mut s = Secrets::new("テスト").unwrap();
        s.bot_id = Some("123456789012345678".into());
        s.channel_id = Some("234567890123456789".into());
        s.create_room().unwrap();
        s
    }
    fn row(s: &Secrets, id: &str, content: String) -> RawMessage {
        RawMessage {
            id: id.into(),
            channel_id: s.channel_id.clone().unwrap(),
            author_id: s.bot_id.clone().unwrap(),
            content,
            timestamp: "2026-10-22T00:00:00Z".into(),
            edited_timestamp: None,
            nonce: None,
        }
    }
    #[test]
    fn projection_deduplicates_logical_identity_and_hides_invalid_body() {
        let s = fixture();
        let encrypted = crypto::encrypt_message(&s, "日本語 🔐\n安全なテキスト").unwrap();
        let rows = vec![
            row(&s, "11", encrypted.content.clone()),
            row(&s, "10", encrypted.content),
            row(&s, "12", "CC1.invalid".into()),
        ];
        let messages = project_messages(&s, rows);
        assert_eq!(messages.len(), 2);
        assert_eq!(messages[0].id, "10");
        assert_eq!(
            messages[0].body.as_deref(),
            Some("日本語 🔐\n安全なテキスト")
        );
        assert!(messages[1].body.is_none());
        assert!(messages[1].error.is_some());
    }
    #[test]
    fn mixed_word_and_standard_history_is_automatically_verified() {
        use crate::crypto::MessageFormat::*;
        let s = fixture();
        let rows = [
            ("10", Standard, "従来"),
            ("11", Japanese, "ひらがな"),
            ("12", English, "英単語"),
        ]
        .into_iter()
        .map(|(id, format, body)| {
            row(
                &s,
                id,
                crypto::encrypt_message_as(&s, body, format)
                    .unwrap()
                    .content,
            )
        })
        .collect();
        let messages = project_messages(&s, rows);
        assert_eq!(
            messages
                .iter()
                .map(|m| m.body.as_deref())
                .collect::<Vec<_>>(),
            vec![Some("従来"), Some("ひらがな"), Some("英単語")]
        );
    }
    #[test]
    fn config_projection_does_not_return_secrets() {
        let s = fixture();
        let config = ConfigView {
            can_attach_files: Some(true),
            standard_post_bytes: crypto::standard_limit(&s),
            token_registered: true,
            bot_id: s.bot_id.clone(),
            bot_name: None,
            channel_id: s.channel_id.clone(),
            channel_name: None,
            room_id: s.room.as_ref().map(|r| r.room_id.clone()),
            active_key_id: s.room.as_ref().map(|r| r.active_key_id.clone()),
            display_name: s.display_name.clone(),
        };
        let encoded = serde_json::to_string(&config).unwrap();
        for forbidden in ["bot_token", "signing_secret", "public_key", "\"keys\""] {
            assert!(!encoded.contains(forbidden));
        }
    }
    #[test]
    fn corrupt_protected_store_is_not_overwritten() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("secrets.dpapi");
        std::fs::write(&path, b"broken existing store").unwrap();
        let core = Core::open(dir.path()).unwrap();
        assert!(core.check().is_err());
        assert!(core.persist(fixture()).is_err());
        assert_eq!(std::fs::read(path).unwrap(), b"broken existing store");
    }

    /// Builds a second valid CC1 envelope with the exact same logical identity.
    /// The production sender always generates fresh IDs, so this adversarial sender is test-only.
    fn different_signed_content_with_same_header(
        secrets: &Secrets,
        original: &str,
        plaintext: &str,
    ) -> String {
        use base64::engine::general_purpose::URL_SAFE_NO_PAD;
        use chacha20poly1305::{
            aead::{Aead, Payload},
            KeyInit, XChaCha20Poly1305, XNonce,
        };
        use ed25519_dalek::{Signer, SigningKey};

        let parts: Vec<_> = original.split('.').collect();
        let header = URL_SAFE_NO_PAD.decode(parts[1]).unwrap();
        let parsed: crypto::Header = serde_json::from_slice(&header).unwrap();
        let room = secrets.room.as_ref().unwrap();
        let key = room.keys.get(&parsed.key_id).unwrap();
        let nonce = crypto::random_bytes::<24>().unwrap();
        let ciphertext = XChaCha20Poly1305::new((&key.0).into())
            .encrypt(
                XNonce::from_slice(&nonce),
                Payload {
                    msg: plaintext.as_bytes(),
                    aad: &header,
                },
            )
            .unwrap();
        let mut signed = b"CipherChannel/CC1/message-signature\0".to_vec();
        for component in [header.as_slice(), nonce.as_slice(), ciphertext.as_slice()] {
            signed.extend_from_slice(&(component.len() as u32).to_be_bytes());
            signed.extend_from_slice(component);
        }
        let signature = SigningKey::from_bytes(&secrets.signing_secret).sign(&signed);
        format!(
            "CC1.{}.{}.{}.{}",
            URL_SAFE_NO_PAD.encode(header),
            URL_SAFE_NO_PAD.encode(nonce),
            URL_SAFE_NO_PAD.encode(ciphertext),
            URL_SAFE_NO_PAD.encode(signature.to_bytes())
        )
    }

    #[test]
    fn two_valid_signed_contents_with_one_logical_id_hide_both_bodies() {
        let secrets = fixture();
        let first = crypto::encrypt_message(&secrets, "最初の正しい署名本文").unwrap();
        let second = different_signed_content_with_same_header(
            &secrets,
            &first.content,
            "競合する別の正しい署名本文",
        );
        let bot = secrets.bot_id.as_deref().unwrap();
        let channel = secrets.channel_id.as_deref().unwrap();
        let first_verified =
            crypto::decrypt_message(&secrets, &first.content, bot, channel).unwrap();
        let second_verified = crypto::decrypt_message(&secrets, &second, bot, channel).unwrap();
        assert_ne!(first_verified.plaintext, second_verified.plaintext);
        assert_eq!(
            first_verified.header.logical_message_id,
            second_verified.header.logical_message_id
        );

        let messages = project_messages(
            &secrets,
            vec![
                row(&secrets, "11", second),
                row(&secrets, "10", first.content),
            ],
        );
        assert_eq!(messages.len(), 2);
        for message in &messages {
            assert!(message.body.is_none());
            assert!(message.error.as_deref().unwrap().contains("競合"));
            assert_eq!(
                message.logical_message_id.as_deref(),
                Some(first.logical_message_id.as_str())
            );
        }
    }

    #[test]
    fn retry_rechecks_owner_group_signatures_and_legacy_posts_on_disk() {
        use crate::crypto::MessageFormat::*;
        let s = fixture();
        let channel = s.channel_id.as_deref().unwrap();
        let bot = s.bot_id.as_deref().unwrap();
        assert_eq!(crypto::standard_limit(&s), Some(1118));
        for format in [Standard, Japanese, English] {
            for body in ["短文".to_owned(), "長文".repeat(210)] {
                let posts = crypto::prepare_posts(&s, &body, format).unwrap();
                let mut batch = PendingSend::from_posts(posts, channel, bot).unwrap();
                verify_retry(&s, &batch).unwrap();
                let mut wrong_bot = s.clone();
                wrong_bot.bot_id = Some("999".into());
                assert!(verify_retry(&wrong_bot, &batch).is_err());
                batch[0].logical_message_id = "other-id".into();
                assert!(verify_retry(&s, &batch).is_err());
            }
        }
        let posts = crypto::prepare_posts(&s, &"z".repeat(1400), Standard).unwrap();
        let mut batch = PendingSend::from_posts(posts, channel, bot).unwrap();
        let packet = &mut batch[1].ciphertext;
        let replacement = if &packet[50..51] == "a" { "b" } else { "a" };
        packet.replace_range(50..51, replacement);
        assert!(Cache::check_batch(&batch).is_ok());
        assert!(verify_retry(&s, &batch).unwrap_err().contains("署名"));
    }

    #[test]
    fn split_history_groups_mixed_formats_and_hides_the_body_when_a_part_changes() {
        let dir = tempfile::tempdir().unwrap();
        let core = Core::open(dir.path()).unwrap();
        let s = fixture();
        let channel = s.channel_id.as_deref().unwrap();
        *core.secrets.lock().unwrap() = s.clone();
        let text = "SPLIT_PRIVATE_MARKER\n⛄🍀".repeat(120);
        let parts = crypto::prepare_posts(&s, &text, crypto::MessageFormat::Standard).unwrap();
        let older =
            crypto::encrypt_message_as(&s, "短い投稿", crypto::MessageFormat::Japanese).unwrap();
        let rows: Vec<_> = parts
            .iter()
            .enumerate()
            .map(|(i, p)| row(&s, &(10 + i).to_string(), p.content.clone()))
            .collect();
        {
            let mut cache = core.cache.lock().unwrap();
            cache
                .put_gateway(channel, &row(&s, "4", older.content))
                .unwrap();
            for item in rows.iter().rev().skip(1) {
                cache.put_gateway(channel, item).unwrap();
            }
            cache
                .put_gateway(channel, &row(&s, "31", parts[0].content.clone()))
                .unwrap();
        }
        let missing = core.snapshot().unwrap();
        assert_eq!(missing.messages.len(), 2);
        assert_eq!(missing.messages[0].body.as_deref(), Some("短い投稿"));
        assert_eq!(missing.messages[1].parts_received, parts.len() - 1);
        assert!(missing.messages[1].body.is_none());
        assert!(!serde_json::to_string(&missing)
            .unwrap()
            .contains("SPLIT_PRIVATE_MARKER"));
        core.cache
            .lock()
            .unwrap()
            .put_gateway(channel, rows.last().unwrap())
            .unwrap();
        let complete = core.snapshot().unwrap();
        assert_eq!(complete.messages.len(), 2);
        assert_eq!(complete.messages[1].body.as_deref(), Some(text.as_str()));
        assert_eq!(complete.visible_ids().len(), rows.len() + 2);
        assert!(complete.visible_ids().contains(&"11".to_owned()));
        assert!(complete.visible_ids().contains(&"31".to_owned()));
        assert!(!serde_json::to_string(&complete)
            .unwrap()
            .contains("source_ids"));
        // Removing a duplicate is harmless. Removing one different index
        // must evict the complete body on the very next snapshot.
        core.cache.lock().unwrap().delete(channel, "31").unwrap();
        assert_eq!(
            core.snapshot().unwrap().messages[1].body.as_deref(),
            Some(text.as_str())
        );
        core.cache.lock().unwrap().delete(channel, "11").unwrap();
        let removed = core.snapshot().unwrap();
        assert!(removed.messages[1].body.is_none());
        assert!(!serde_json::to_string(&removed)
            .unwrap()
            .contains("SPLIT_PRIVATE_MARKER"));
        let mut tampered = rows.clone();
        tampered[1].content.replace_range(
            6..7,
            if &rows[1].content[6..7] == "a" {
                "b"
            } else {
                "a"
            },
        );
        let projected = project_messages(&s, tampered);
        assert!(projected.iter().all(|m| m.body.is_none()));
        assert!(projected.iter().any(|m| m.error.is_some()));
    }

    struct HistoryOnly(Vec<RawMessage>);
    #[async_trait::async_trait]
    impl crate::discord::DiscordTransport for HistoryOnly {
        async fn history(
            &self,
            _: &str,
            before: Option<&str>,
            limit: u8,
        ) -> Result<Vec<RawMessage>, crate::discord::DiscordFailure> {
            Ok(self
                .0
                .iter()
                .rev()
                .filter(|m| before.is_none_or(|b| snowflake_cmp(&m.id, b).is_lt()))
                .take(usize::from(limit))
                .cloned()
                .collect())
        }
        async fn message(
            &self,
            _: &str,
            id: &str,
        ) -> Result<Option<RawMessage>, crate::discord::DiscordFailure> {
            Ok(self.0.iter().find(|m| m.id == id).cloned())
        }
        async fn send(
            &self,
            _: &str,
            _: &str,
            _: &str,
        ) -> Result<RawMessage, crate::discord::DiscordFailure> {
            panic!("history must never trigger a send")
        }
    }

    #[tokio::test]
    async fn verified_message_crossing_a_rest_page_is_reunited_and_all_parts_reconciled() {
        let dir = tempfile::tempdir().unwrap();
        let core = Core::open(dir.path()).unwrap();
        let s = fixture();
        let channel = s.channel_id.clone().unwrap();
        *core.secrets.lock().unwrap() = s.clone();
        let text = "🍊".repeat(130);
        let posts = crypto::prepare_posts(&s, &text, crypto::MessageFormat::Japanese).unwrap();
        assert_eq!(posts.len(), 2);
        let mut history = vec![
            row(&s, "1", posts[0].content.clone()),
            row(&s, "2", posts[1].content.clone()),
        ];
        history.extend((3..=101).map(|id| row(&s, &id.to_string(), "ordinary".into())));
        let engine = SyncEngine::new(
            channel.clone(),
            Arc::new(HistoryOnly(history)),
            core.cache.clone(),
        );
        engine.synchronize().await.unwrap();
        let snapshot = core.snapshot().unwrap();
        assert_eq!(snapshot.visible_ids(), ["2"]);
        assert!(snapshot.messages[0].needs_earlier_parts);
        assert!(snapshot.messages[0].body.is_none());
        core.complete_boundary(&engine, &snapshot).await.unwrap();
        let joined = core.snapshot().unwrap();
        assert_eq!(joined.messages.len(), 1);
        assert_eq!(joined.messages[0].body.as_deref(), Some(text.as_str()));
        assert_eq!(joined.visible_ids(), ["1", "2"]);
        // A reconnect that finds the second post deleted must hide the first too.
        let left = vec![row(&s, "1", posts[0].content.clone())];
        let reconnect = SyncEngine::new(channel, Arc::new(HistoryOnly(left)), core.cache.clone());
        reconnect.mark_visible(&joined.visible_ids());
        reconnect.synchronize().await.unwrap();
        assert!(core.snapshot().unwrap().messages[0].body.is_none());
    }

    #[test]
    fn deletion_snapshot_has_newer_revision_and_no_previous_body() {
        let directory = tempfile::tempdir().unwrap();
        let core = Core::open(directory.path()).unwrap();
        let secrets = fixture();
        let encrypted = crypto::encrypt_message(&secrets, "SNAPSHOT_DELETED_BODY_MARKER").unwrap();
        let channel = secrets.channel_id.clone().unwrap();
        let message = row(&secrets, "10", encrypted.content);
        *core.secrets.lock().unwrap() = secrets;
        core.cache
            .lock()
            .unwrap()
            .put_gateway(&channel, &message)
            .unwrap();

        let before = core.snapshot().unwrap();
        assert_eq!(before.messages.len(), 1);
        assert_eq!(
            before.messages[0].body.as_deref(),
            Some("SNAPSHOT_DELETED_BODY_MARKER")
        );
        core.cache.lock().unwrap().delete(&channel, "10").unwrap();
        assert!(core
            .cache
            .lock()
            .unwrap()
            .get(&channel, "10")
            .unwrap()
            .is_none());

        let after = core.snapshot().unwrap();
        let before_revision: u64 = before.view_revision.parse().unwrap();
        let after_revision: u64 = after.view_revision.parse().unwrap();
        assert!(after_revision > before_revision);
        assert!(after.messages.is_empty());
        assert!(!serde_json::to_string(&after)
            .unwrap()
            .contains("SNAPSHOT_DELETED_BODY_MARKER"));
        let next = core.snapshot().unwrap();
        assert!(next.view_revision.parse::<u64>().unwrap() > after_revision);
        assert!(next.messages.is_empty());
    }
}
