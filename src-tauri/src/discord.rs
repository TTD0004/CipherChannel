//! Discord is a transport only. No plaintext, arbitrary URLs or user sessions enter this module.
use crate::crypto::photo;
use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use serenity::{
    all::*,
    gateway::{ConnectionStage, GatewayError},
    http::Http,
};
use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc,
};
use tokio::{sync::mpsc, task::JoinHandle};

#[derive(Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct RawMessage {
    pub id: String,
    pub channel_id: String,
    pub author_id: String,
    pub content: String,
    pub timestamp: String,
    pub edited_timestamp: Option<String>,
    pub nonce: Option<String>,
}
#[derive(Clone)]
pub struct MessagePatch {
    pub id: String,
    pub channel_id: String,
    pub content: Option<String>,
    /// None = omitted. Some("") = removed or no longer a valid CC4 file.
    pub image_manifest: Option<String>,
    pub edited_timestamp: Option<String>,
}
#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ConnectionState {
    Connecting,
    Connected,
    Reconnecting,
    Disconnected,
    ConfigurationError,
}
#[derive(Clone)]
pub enum DiscordEvent {
    Create(RawMessage),
    Update(MessagePatch),
    Delete {
        channel_id: String,
        id: String,
    },
    DeleteBulk {
        channel_id: String,
        ids: Vec<String>,
    },
    Ready,
    State(ConnectionState),
    Error(DiscordFailure),
}
#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum FailureKind {
    InvalidToken,
    AccessDenied,
    MissingPermissions,
    MissingAttachFiles,
    InvalidImage,
    ImageNetwork,
    Intent,
    Network,
    RateLimited,
    InvalidInput,
    NotFound,
    Storage,
    StalePending,
    Fatal,
}
#[derive(Clone, Debug, Serialize, Deserialize, thiserror::Error)]
#[error("{message}")]
pub struct DiscordFailure {
    pub kind: FailureKind,
    pub message: String,
}
impl DiscordFailure {
    pub fn new(kind: FailureKind) -> Self {
        let message = match kind {
            FailureKind::InvalidToken => "Botトークンが無効です。設定から登録し直してください。",
            FailureKind::AccessDenied => {
                "このチャンネルにアクセスできません。Botの参加状況と権限を確認してください。"
            }
            FailureKind::MissingPermissions => {
                "このチャンネルでBotに「チャンネルを表示」「メッセージを送る」「メッセージ履歴を読む」を許可して再接続してください。"
            }
            FailureKind::MissingAttachFiles => {
                "画像の送信にはBotの「ファイルを添付」権限が必要です。設定後に再接続してください。"
            }
            FailureKind::InvalidImage => "暗号化画像の添付情報またはファイルが一致しません。",
            FailureKind::ImageNetwork => {
                "画像を取得できません。接続を確認して再読み込みしてください。"
            }
            FailureKind::Intent => {
                "Discord開発者ポータルの「Bot」でメッセージコンテンツの読み取り（Message Content Intent）をオンにし、「変更を保存」を押して再接続してください。"
            }
            FailureKind::Network => {
                "Discordとの通信が切断されました。送信結果は履歴で確認してください。"
            }
            FailureKind::RateLimited => {
                "Discordのレート制限中です。しばらく待ってから操作してください。"
            }
            FailureKind::InvalidInput => "チャンネルID、投稿サイズまたは要求識別子が不正です。",
            FailureKind::NotFound => "対象のメッセージが見つかりません。",
            FailureKind::Storage => "暗号文キャッシュを読み書きできません。",
            FailureKind::StalePending => {
                "結果不明の送信は再送可能時間を過ぎました。履歴を確認してください。"
            }
            FailureKind::Fatal => "接続を停止しました。設定を確認してから再接続してください。",
        };
        Self {
            kind,
            message: message.into(),
        }
    }
    pub fn is_configuration(&self) -> bool {
        matches!(
            self.kind,
            FailureKind::InvalidToken
                | FailureKind::AccessDenied
                | FailureKind::MissingPermissions
                | FailureKind::Intent
                | FailureKind::Fatal
        )
    }
}
// Never expose serenity errors: their diagnostic bodies may contain request material.
pub fn classify_error(error: &serenity::Error) -> DiscordFailure {
    let kind = match error {
        serenity::Error::Http(serenity::http::HttpError::UnsuccessfulRequest(response))
            if response.error.code == 50013 =>
        {
            FailureKind::MissingPermissions
        }
        serenity::Error::Http(serenity::http::HttpError::InvalidHeader(_)) => {
            FailureKind::InvalidToken
        }
        serenity::Error::Model(ModelError::InvalidPermissions { .. }) => {
            FailureKind::MissingPermissions
        }
        serenity::Error::Client(_) => FailureKind::Fatal,
        serenity::Error::Http(e) => match e.status_code().map(|s| s.as_u16()) {
            Some(401) => FailureKind::InvalidToken,
            Some(403) => FailureKind::AccessDenied,
            Some(404) => FailureKind::NotFound,
            Some(429) => FailureKind::RateLimited,
            Some(400..=499) => FailureKind::InvalidInput,
            _ => FailureKind::Network,
        },
        serenity::Error::Gateway(
            GatewayError::InvalidAuthentication | GatewayError::NoAuthentication,
        ) => FailureKind::InvalidToken,
        serenity::Error::Gateway(
            GatewayError::DisallowedGatewayIntents | GatewayError::InvalidGatewayIntents,
        ) => FailureKind::Intent,
        serenity::Error::Gateway(GatewayError::InvalidShardData) => FailureKind::Fatal,
        _ => FailureKind::Network,
    };
    DiscordFailure::new(kind)
}
pub fn parse_id(input: &str) -> Result<u64, DiscordFailure> {
    if input.is_empty()
        || input.len() > 20
        || input.starts_with('0')
        || !input.bytes().all(|c| c.is_ascii_digit())
    {
        return Err(DiscordFailure::new(FailureKind::InvalidInput));
    }
    input
        .parse::<u64>()
        .ok()
        .filter(|n| *n > 0)
        .ok_or_else(|| DiscordFailure::new(FailureKind::InvalidInput))
}
pub fn parse_channel(input: &str) -> Result<String, DiscordFailure> {
    let input = input.trim();
    if let Ok(id) = parse_id(input) {
        return Ok(id.to_string());
    }
    let invalid = || DiscordFailure::new(FailureKind::InvalidInput);
    let url = url::Url::parse(input).map_err(|_| invalid())?;
    if url.scheme() != "https"
        || !matches!(
            url.host_str(),
            Some("discord.com" | "www.discord.com" | "ptb.discord.com" | "canary.discord.com")
        )
        || !url.username().is_empty()
        || url.password().is_some()
        || url.port().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
    {
        return Err(invalid());
    }
    let parts: Vec<_> = url.path().trim_end_matches('/').split('/').collect();
    if parts.len() != 4 || parts[1] != "channels" {
        return Err(invalid());
    }
    parse_id(parts[2])?;
    Ok(parse_id(parts[3])?.to_string())
}
pub fn valid_ciphertext(content: &str) -> bool {
    if content.starts_with("CC1.") {
        (5..=crate::crypto::MAX_CONTENT).contains(&content.len()) && content.is_ascii()
    } else {
        crate::crypto::is_binary_envelope(content)
    }
}
pub fn validate_outgoing(content: &str, nonce: &str) -> Result<(), DiscordFailure> {
    if !valid_ciphertext(content)
        || nonce.is_empty()
        || nonce.len() > 25
        || !nonce
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
    {
        return Err(DiscordFailure::new(FailureKind::InvalidInput));
    }
    Ok(())
}
#[async_trait]
pub trait DiscordTransport: Send + Sync {
    async fn history(
        &self,
        channel_id: &str,
        before: Option<&str>,
        limit: u8,
    ) -> Result<Vec<RawMessage>, DiscordFailure>;
    async fn message(
        &self,
        channel_id: &str,
        id: &str,
    ) -> Result<Option<RawMessage>, DiscordFailure>;
    async fn send(
        &self,
        channel_id: &str,
        ciphertext: &str,
        nonce: &str,
    ) -> Result<RawMessage, DiscordFailure>;
    async fn send_image(
        &self,
        _channel: &str,
        _manifest: &str,
        _nonce: &str,
        _blob: Vec<u8>,
    ) -> Result<RawMessage, DiscordFailure> {
        Err(DiscordFailure::new(FailureKind::InvalidImage))
    }
    async fn download_image(&self, _message: &RawMessage) -> Result<Vec<u8>, DiscordFailure> {
        Err(DiscordFailure::new(FailureKind::ImageNetwork))
    }
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ChannelInfo {
    pub can_attach_files: bool,
    pub channel_id: String,
    pub guild_id: String,
    pub channel_name: String,
    pub bot_id: String,
    pub bot_name: String,
}

pub struct SerenityTransport {
    http: Arc<Http>,
    cdn: reqwest::Client,
    can_attach_files: AtomicBool,
    token: zeroize::Zeroizing<String>,
    gateway_running: Arc<AtomicBool>,
}
impl SerenityTransport {
    pub fn new(token: &str) -> Result<Self, DiscordFailure> {
        let token = token.trim();
        if token.is_empty()
            || token.len() > 256
            || !token
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
            || token.starts_with("Bearer")
        {
            return Err(DiscordFailure::new(FailureKind::InvalidToken));
        }
        // Http::new always formats Bot authorization. No URL comes from user input.
        Ok(Self {
            http: Arc::new(Http::new(token)),
            cdn: reqwest::Client::builder()
                .https_only(true)
                .redirect(reqwest::redirect::Policy::none())
                .connect_timeout(std::time::Duration::from_secs(8))
                .timeout(std::time::Duration::from_secs(30))
                .build()
                .map_err(|_| DiscordFailure::new(FailureKind::Network))?,
            can_attach_files: AtomicBool::new(false),
            token: zeroize::Zeroizing::new(token.into()),
            gateway_running: Arc::new(AtomicBool::new(false)),
        })
    }
    pub async fn validate_channel(&self, input: &str) -> Result<ChannelInfo, DiscordFailure> {
        let channel_id = parse_channel(input)?;
        let bot = self
            .http
            .get_current_user()
            .await
            .map_err(|e| classify_error(&e))?;
        if !bot.bot {
            return Err(DiscordFailure::new(FailureKind::InvalidToken));
        }
        let channel = ChannelId::new(parse_id(&channel_id)?)
            .to_channel(&self.http)
            .await
            .map_err(|e| classify_error(&e))?;
        let Channel::Guild(channel) = channel else {
            return Err(DiscordFailure::new(FailureKind::InvalidInput));
        };
        if channel.kind != ChannelType::Text {
            return Err(DiscordFailure::new(FailureKind::InvalidInput));
        }
        let guild = channel
            .guild_id
            .to_partial_guild(&self.http)
            .await
            .map_err(|e| classify_error(&e))?;
        let member = channel
            .guild_id
            .member(&self.http, bot.id)
            .await
            .map_err(|e| classify_error(&e))?;
        let required = Permissions::VIEW_CHANNEL
            | Permissions::READ_MESSAGE_HISTORY
            | Permissions::SEND_MESSAGES;
        let permissions = guild.user_permissions_in(&channel, &member);
        if !permissions.contains(required) {
            return Err(DiscordFailure::new(FailureKind::MissingPermissions));
        }
        // A read probes REST access. Empty history is NOT evidence of a missing intent.
        self.history(&channel_id, None, 1).await?;
        let can_attach_files = permissions.contains(Permissions::ATTACH_FILES);
        self.can_attach_files
            .store(can_attach_files, Ordering::SeqCst);
        Ok(ChannelInfo {
            can_attach_files,
            channel_id,
            guild_id: channel.guild_id.to_string(),
            channel_name: channel.name,
            bot_id: bot.id.to_string(),
            bot_name: bot.name.clone(),
        })
    }
    pub async fn start_gateway(
        &self,
        channel_id: String,
        tx: mpsc::UnboundedSender<DiscordEvent>,
    ) -> Result<GatewayHandle, DiscordFailure> {
        let channel = ChannelId::new(parse_id(&channel_id)?);
        if self.gateway_running.swap(true, Ordering::AcqRel) {
            return Err(DiscordFailure::new(FailureKind::Fatal));
        }
        let intents = GatewayIntents::GUILDS
            | GatewayIntents::GUILD_MESSAGES
            | GatewayIntents::MESSAGE_CONTENT;
        let mut client = match Client::builder(self.token.as_str(), intents)
            .event_handler(Handler {
                channel,
                tx: tx.clone(),
            })
            .await
        {
            Ok(client) => client,
            Err(error) => {
                self.gateway_running.store(false, Ordering::Release);
                return Err(classify_error(&error));
            }
        };
        let manager = client.shard_manager.clone();
        let running = self.gateway_running.clone();
        let task = tokio::spawn(async move {
            let _ = tx.send(DiscordEvent::State(ConnectionState::Connecting));
            if let Err(error) = client.start().await {
                let error = classify_error(&error);
                let _ = tx.send(DiscordEvent::State(if error.is_configuration() {
                    ConnectionState::ConfigurationError
                } else {
                    ConnectionState::Disconnected
                }));
                let _ = tx.send(DiscordEvent::Error(error));
            }
            running.store(false, Ordering::Release);
        });
        Ok(GatewayHandle {
            manager,
            task: Some(task),
            running: self.gateway_running.clone(),
        })
    }
}
pub struct GatewayHandle {
    manager: Arc<serenity::gateway::ShardManager>,
    task: Option<JoinHandle<()>>,
    running: Arc<AtomicBool>,
}
impl GatewayHandle {
    pub async fn shutdown(mut self) {
        self.manager.shutdown_all().await;
        if let Some(mut task) = self.task.take() {
            if tokio::time::timeout(std::time::Duration::from_secs(5), &mut task)
                .await
                .is_err()
            {
                task.abort();
            }
        }
        self.running.store(false, Ordering::Release);
    }
}
impl Drop for GatewayHandle {
    fn drop(&mut self) {
        if let Some(task) = self.task.take() {
            let manager = self.manager.clone();
            let running = self.running.clone();
            if let Ok(runtime) = tokio::runtime::Handle::try_current() {
                runtime.spawn(async move {
                    manager.shutdown_all().await;
                    task.abort();
                    running.store(false, Ordering::Release);
                });
            } else {
                task.abort();
                self.running.store(false, Ordering::Release);
            }
        }
    }
}
fn attachment_manifest(attachments: &[Attachment]) -> Option<&str> {
    let [file] = attachments else { return None };
    let manifest = file.description.as_deref()?;
    (file.filename == photo::FILENAME && photo::file_size(manifest)? == file.size as usize)
        .then_some(manifest)
}

fn message_text(content: String) -> String {
    // An ordinary text post containing a copied CC4 descriptor is not a file.
    if content.starts_with(photo::PREFIX) {
        ".".to_owned()
    } else {
        content
    }
}

fn raw(message: Message) -> RawMessage {
    let nonce = message
        .nonce
        .as_ref()
        .and_then(|n| serde_json::to_value(n).ok())
        .and_then(|v| match v {
            serde_json::Value::String(s) => Some(s),
            serde_json::Value::Number(n) => Some(n.to_string()),
            _ => None,
        });
    RawMessage {
        id: message.id.to_string(),
        channel_id: message.channel_id.to_string(),
        author_id: message.author.id.to_string(),
        content: if message.content.is_empty() {
            attachment_manifest(&message.attachments)
                .unwrap_or_default()
                .to_owned()
        } else {
            message_text(message.content)
        },
        timestamp: message.timestamp.to_string(),
        edited_timestamp: message.edited_timestamp.map(|t| t.to_string()),
        nonce,
    }
}

fn post_builder(nonce: &str) -> CreateMessage {
    CreateMessage::new()
        .nonce(Nonce::String(nonce.into()))
        .enforce_nonce(true)
        .allowed_mentions(
            CreateAllowedMentions::new()
                .everyone(false)
                .all_users(false)
                .all_roles(false)
                .replied_user(false),
        )
}

fn image_builder(
    manifest: &str,
    nonce: &str,
    blob: Vec<u8>,
) -> Result<CreateMessage, DiscordFailure> {
    validate_outgoing(manifest, nonce)?;
    if !photo::matches_blob(manifest, &blob) {
        return Err(DiscordFailure::new(FailureKind::InvalidImage));
    }
    Ok(post_builder(nonce)
        .add_file(CreateAttachment::bytes(blob, photo::FILENAME).description(manifest)))
}

fn cdn_url(raw: &str, channel: &str, attachment: &str) -> Result<url::Url, DiscordFailure> {
    let invalid = || DiscordFailure::new(FailureKind::InvalidImage);
    let expected = format!(
        "/attachments/{}/{}/{}",
        parse_id(channel)?,
        parse_id(attachment)?,
        photo::FILENAME
    );
    if raw.len() > 2048 || !raw.is_ascii() || raw.bytes().any(|b| b.is_ascii_control() || b == b' ')
    {
        return Err(invalid());
    }
    let url = url::Url::parse(raw).map_err(|_| invalid())?;
    if url.scheme() != "https"
        || url.host_str() != Some("cdn.discordapp.com")
        || url.port().is_some()
        || !url.username().is_empty()
        || url.password().is_some()
        || url.fragment().is_some()
        || url.path() != expected
        || raw.split('?').next() != Some(format!("https://cdn.discordapp.com{expected}").as_str())
    {
        return Err(invalid());
    }
    Ok(url)
}

fn checked_attachment<'a>(
    message: &'a Message,
    row: &RawMessage,
) -> Result<&'a Attachment, DiscordFailure> {
    if message.id.to_string() != row.id
        || message.channel_id.to_string() != row.channel_id
        || message.author.id.to_string() != row.author_id
        || !message.content.is_empty()
        || attachment_manifest(&message.attachments) != Some(&row.content)
    {
        return Err(DiscordFailure::new(FailureKind::InvalidImage));
    }
    Ok(&message.attachments[0])
}
#[async_trait]
impl DiscordTransport for SerenityTransport {
    async fn history(
        &self,
        channel_id: &str,
        before: Option<&str>,
        limit: u8,
    ) -> Result<Vec<RawMessage>, DiscordFailure> {
        let mut query = GetMessages::new().limit(limit.clamp(1, 100));
        if let Some(before) = before {
            query = query.before(MessageId::new(parse_id(before)?));
        }
        ChannelId::new(parse_id(channel_id)?)
            .messages(&self.http, query)
            .await
            .map(|messages| messages.into_iter().map(raw).collect())
            .map_err(|e| classify_error(&e))
    }
    async fn message(
        &self,
        channel_id: &str,
        id: &str,
    ) -> Result<Option<RawMessage>, DiscordFailure> {
        match ChannelId::new(parse_id(channel_id)?)
            .message(&self.http, MessageId::new(parse_id(id)?))
            .await
        {
            Ok(message) => Ok(Some(raw(message))),
            Err(error) => {
                let failure = classify_error(&error);
                if failure.kind == FailureKind::NotFound {
                    Ok(None)
                } else {
                    Err(failure)
                }
            }
        }
    }
    async fn send(
        &self,
        channel_id: &str,
        ciphertext: &str,
        nonce: &str,
    ) -> Result<RawMessage, DiscordFailure> {
        validate_outgoing(ciphertext, nonce)?;
        if ciphertext.starts_with(photo::PREFIX) {
            return Err(DiscordFailure::new(FailureKind::InvalidImage));
        }
        let builder = post_builder(nonce).content(ciphertext);
        ChannelId::new(parse_id(channel_id)?)
            .send_message(&self.http, builder)
            .await
            .map(raw)
            .map_err(|e| classify_error(&e))
    }

    async fn send_image(
        &self,
        channel: &str,
        manifest: &str,
        nonce: &str,
        blob: Vec<u8>,
    ) -> Result<RawMessage, DiscordFailure> {
        if !self.can_attach_files.load(Ordering::SeqCst) {
            return Err(DiscordFailure::new(FailureKind::MissingAttachFiles));
        }
        let builder = image_builder(manifest, nonce, blob)?;
        ChannelId::new(parse_id(channel)?)
            .send_message(&self.http, builder)
            .await
            .map(raw)
            .map_err(|err| {
                let failure = classify_error(&err);
                if matches!(
                    failure.kind,
                    FailureKind::MissingPermissions | FailureKind::AccessDenied
                ) {
                    DiscordFailure::new(FailureKind::MissingAttachFiles)
                } else {
                    failure
                }
            })
    }

    async fn download_image(&self, row: &RawMessage) -> Result<Vec<u8>, DiscordFailure> {
        // A fresh authenticated REST lookup supplies an unexpired signed URL.
        // Fetch the file with a separate client that never receives the Bot token.
        let message = ChannelId::new(parse_id(&row.channel_id)?)
            .message(&self.http, MessageId::new(parse_id(&row.id)?))
            .await
            .map_err(|err| classify_error(&err))?;
        let file = checked_attachment(&message, row)?;
        let url = cdn_url(&file.url, &row.channel_id, &file.id.to_string())?;
        let size = file.size as usize;
        let network = || DiscordFailure::new(FailureKind::ImageNetwork);
        let invalid = || DiscordFailure::new(FailureKind::InvalidImage);
        let mut response = self.cdn.get(url).send().await.map_err(|_| network())?;
        if response.status() != reqwest::StatusCode::OK {
            return Err(network());
        }
        if response.content_length().is_some_and(|n| n != size as u64) {
            return Err(invalid());
        }
        let mut bytes = Vec::with_capacity(size);
        while let Some(chunk) = response.chunk().await.map_err(|_| network())? {
            if chunk.len() > size - bytes.len() {
                return Err(invalid());
            }
            bytes.extend_from_slice(&chunk);
        }
        if !photo::matches_blob(&row.content, &bytes) {
            return Err(invalid());
        }
        Ok(bytes)
    }
}
struct Handler {
    channel: ChannelId,
    tx: mpsc::UnboundedSender<DiscordEvent>,
}
#[serenity::async_trait]
impl EventHandler for Handler {
    async fn message(&self, _: Context, message: Message) {
        if message.channel_id == self.channel {
            let _ = self.tx.send(DiscordEvent::Create(raw(message)));
        }
    }
    async fn message_update(
        &self,
        _: Context,
        _: Option<Message>,
        _: Option<Message>,
        event: MessageUpdateEvent,
    ) {
        if event.channel_id == self.channel {
            let _ = self.tx.send(DiscordEvent::Update(MessagePatch {
                id: event.id.to_string(),
                channel_id: event.channel_id.to_string(),
                content: event.content.map(message_text),
                image_manifest: event
                    .attachments
                    .as_deref()
                    .map(|files| attachment_manifest(files).unwrap_or_default().to_owned()),
                edited_timestamp: event.edited_timestamp.map(|t| t.to_string()),
            }));
        }
    }
    async fn message_delete(
        &self,
        _: Context,
        channel: ChannelId,
        id: MessageId,
        _: Option<GuildId>,
    ) {
        if channel == self.channel {
            let _ = self.tx.send(DiscordEvent::Delete {
                channel_id: channel.to_string(),
                id: id.to_string(),
            });
        }
    }
    async fn message_delete_bulk(
        &self,
        _: Context,
        channel: ChannelId,
        ids: Vec<MessageId>,
        _: Option<GuildId>,
    ) {
        if channel == self.channel {
            let _ = self.tx.send(DiscordEvent::DeleteBulk {
                channel_id: channel.to_string(),
                ids: ids.into_iter().map(|id| id.to_string()).collect(),
            });
        }
    }
    async fn ready(&self, _: Context, _: Ready) {
        let _ = self.tx.send(DiscordEvent::Ready);
    }
    async fn resume(&self, _: Context, _: ResumedEvent) {
        let _ = self.tx.send(DiscordEvent::Ready);
    }
    async fn shard_stage_update(&self, _: Context, event: ShardStageUpdateEvent) {
        let state = match event.new {
            ConnectionStage::Connected => ConnectionState::Connected,
            ConnectionStage::Disconnected | ConnectionStage::Resuming => {
                ConnectionState::Reconnecting
            }
            _ => ConnectionState::Connecting,
        };
        let _ = self.tx.send(DiscordEvent::State(state));
    }
}

#[cfg(test)]
mod image_tests;
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn channel_urls_are_identifiers_never_request_destinations() {
        assert_eq!(
            parse_channel("https://discord.com/channels/123/456").unwrap(),
            "456"
        );
        assert_eq!(
            parse_channel("18446744073709551615").unwrap(),
            "18446744073709551615"
        );
        for input in [
            "https://discord.com.evil.example/channels/123/456",
            "http://discord.com/channels/123/456",
            "https://user@discord.com/channels/123/456",
            "https://discord.com/channels/@me/456",
            "https://discord.com/channels/123/456/789",
            "https://discord.com/channels/123/456?token=x",
            "18446744073709551616",
            "0",
        ] {
            assert!(parse_channel(input).is_err());
        }
    }
    #[test]
    fn never_send_plaintext_or_oversize_and_nonce_is_bounded() {
        assert!(validate_outgoing(&format!("CC1.{}", "a".repeat(1996)), "fixed_nonce").is_ok());
        assert!(validate_outgoing(&format!("CC1.{}", "a".repeat(1997)), "fixed_nonce").is_err());
        assert!(validate_outgoing("秘密の本文", "fixed_nonce").is_err());
        assert!(validate_outgoing("CC1.test", &"a".repeat(26)).is_err());
    }
    #[test]
    fn connection_errors_use_the_japanese_portal_labels() {
        let required = DiscordFailure::new(FailureKind::MissingPermissions).message;
        for label in [
            "「チャンネルを表示」",
            "「メッセージを送る」",
            "「メッセージ履歴を読む」",
        ] {
            assert!(required.contains(label));
        }
        assert!(!required.contains("ファイルを添付"));
        let image = DiscordFailure::new(FailureKind::MissingAttachFiles).message;
        assert!(image.contains("「ファイルを添付」"));
        let intent = DiscordFailure::new(FailureKind::Intent).message;
        assert!(intent.contains("メッセージコンテンツ"));
        assert!(intent.contains("「変更を保存」"));
    }
    #[test]
    fn authentication_and_intent_failures_are_fatal_and_sanitized() {
        assert_eq!(
            classify_error(&serenity::Error::Gateway(
                GatewayError::InvalidAuthentication
            ))
            .kind,
            FailureKind::InvalidToken
        );
        assert_eq!(
            classify_error(&serenity::Error::Gateway(
                GatewayError::DisallowedGatewayIntents
            ))
            .kind,
            FailureKind::Intent
        );
        let safe = classify_error(&serenity::Error::Other(
            "SECRET_MARKER Authorization: Bot secret",
        ));
        assert!(!safe.to_string().contains("SECRET_MARKER"));
        assert!(SerenityTransport::new("Bearer session").is_err());
        assert!(SerenityTransport::new("bad\r\nAuthorization").is_err());
    }
    #[test]
    fn allowed_mentions_and_nonce_are_serialized_explicitly() {
        let body = serde_json::to_value(
            CreateMessage::new()
                .content("CC1.test")
                .nonce(Nonce::String("fixed".into()))
                .enforce_nonce(true)
                .allowed_mentions(
                    CreateAllowedMentions::new()
                        .everyone(false)
                        .all_users(false)
                        .all_roles(false),
                ),
        )
        .unwrap();
        assert_eq!(body["enforce_nonce"], true);
        assert_eq!(body["nonce"], "fixed");
        assert_eq!(body["allowed_mentions"]["parse"], serde_json::json!([]));
    }
}
