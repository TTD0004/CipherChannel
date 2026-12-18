//! IPC for images accepts pasted/dropped bytes or a currently visible, signed
//! message reference. Neither paths nor URLs are accepted from the renderer.
use super::*;
use crate::{crypto::photo, discord::DiscordFailure, media};
use tauri::ipc::{InvokeBody, Request, Response};

const GONE: &str = "画像が削除または変更されました。";
const FAILED: &str = "画像を処理できませんでした。";

#[cfg(test)]
mod tests;

fn request_bytes(request: &Request<'_>, max: usize) -> AppResult<Zeroizing<Vec<u8>>> {
    match request.body() {
        InvokeBody::Raw(bytes) if !bytes.is_empty() && bytes.len() <= max => {
            Ok(Zeroizing::new(bytes.clone()))
        }
        _ => Err("画像は1枚8 MiBまでです。".into()),
    }
}

#[tauri::command]
pub(super) async fn prepare_image(
    state: State<'_, Arc<Core>>,
    request: Request<'_>,
) -> AppResult<Response> {
    state.check()?;
    let bytes = request_bytes(&request, photo::MAX_IMAGE)?;
    let _guard = state.image_gate.lock().await;
    let thumbnail = tokio::task::spawn_blocking(move || media::decode(&bytes)?.thumbnail())
        .await
        .map_err(|_| FAILED.to_owned())??;
    Ok(Response::new(thumbnail))
}

fn prepare_send(secrets: &Secrets, packet: &[u8]) -> AppResult<PendingSend> {
    let (_, bytes) = media::split(packet)?;
    // Validate again at the actual send boundary, independently of the preview.
    drop(media::decode(bytes)?);
    let (message, blob) = photo::prepare(secrets, packet).map_err(|e| e.to_string())?;
    let mut pending = PendingSend::new(
        message.logical_message_id,
        secrets.channel_id.clone().ok_or(INTERNAL)?,
        secrets.bot_id.clone().ok_or(INTERNAL)?,
        message.content,
        message.discord_request_nonce,
    );
    pending.image = Some(blob);
    Ok(pending)
}

#[tauri::command]
pub(super) async fn send_image(
    app: AppHandle,
    state: State<'_, Arc<Core>>,
    request: Request<'_>,
) -> AppResult<SendResult> {
    let _operation = state.operation.lock().await;
    state.check()?;
    {
        let meta = state.meta.lock().map_err(|_| INTERNAL.to_owned())?;
        if meta.connection.status != ConnectionState::Connected {
            return Err("接続後に送信してください。下書きと画像は保持されています。".into());
        }
        if meta.can_attach_files != Some(true) {
            return Err(DiscordFailure::new(FailureKind::MissingAttachFiles).to_string());
        }
    }
    let engine = state.engine().await?;
    let packet = request_bytes(&request, photo::MAX_PACKET)?;
    let secrets = state.secrets()?;
    let pending = {
        let _guard = state.image_gate.lock().await;
        tokio::task::spawn_blocking(move || prepare_send(&secrets, &packet))
            .await
            .map_err(|_| FAILED.to_owned())??
    };
    let logical_id = pending.logical_message_id.clone();
    let result = engine.send(pending).await;
    finish_send(state.inner(), &app, engine, logical_id, result).await
}

// The same lazy read serves the inline preview, the full-size viewer and
// explicit export. The file must still belong to the same view on completion.
struct Opened {
    kind: media::Kind,
    packet: Zeroizing<Vec<u8>>,
}

impl Opened {
    fn response(self) -> Response {
        let mut data = Vec::with_capacity(self.packet.len() + 1);
        data.push(self.kind as u8);
        data.extend_from_slice(&self.packet);
        Response::new(data)
    }
}

fn decode_file(
    secrets: &Secrets,
    post: &crypto::VerifiedPost,
    blob: &[u8],
    full: bool,
) -> AppResult<Opened> {
    let packet = photo::open(secrets, post, blob).map_err(|e| e.to_string())?;
    let (caption, file) = media::split(&packet)?;
    let pixels = media::decode(file)?;
    if full {
        return Ok(Opened {
            kind: pixels.kind,
            packet,
        });
    }
    let mut preview = Zeroizing::new(packet[..2 + caption.len()].to_vec());
    preview.extend_from_slice(&pixels.thumbnail()?);
    Ok(Opened {
        kind: media::Kind::Png,
        packet: preview,
    })
}

impl Core {
    fn image_row(&self, channel: &str, id: &str, image_id: &str) -> AppResult<RawMessage> {
        if self
            .image_views
            .lock()
            .map_err(|_| INTERNAL.to_owned())?
            .get(id)
            .map(String::as_str)
            != Some(image_id)
        {
            return Err(GONE.into());
        }
        self.cache
            .lock()
            .map_err(|_| INTERNAL.to_owned())?
            .get(channel, id)
            .map_err(|e| e.to_string())?
            .ok_or_else(|| GONE.to_owned())
    }
    async fn read_image(
        &self,
        id: &str,
        image_id: &str,
        full: bool,
        engine: Option<&SyncEngine>,
    ) -> AppResult<Opened> {
        self.check()?;
        let _slot = self
            .image_downloads
            .acquire()
            .await
            .map_err(|_| INTERNAL.to_owned())?;
        let revision = self.revision.load(Ordering::SeqCst);
        let generation = self.generation.load(Ordering::SeqCst);
        let secrets = self.secrets()?;
        let channel = secrets.channel_id.clone().ok_or(GONE)?;
        let row = self.image_row(&channel, id, image_id)?;
        let post = crypto::verify_post(&secrets, &row.content, &row.author_id, &channel)
            .map_err(|e| e.to_string())?;
        if photo::identifier(&secrets, &post)
            .map_err(|e| e.to_string())?
            .as_deref()
            != Some(image_id)
        {
            return Err(GONE.into());
        }
        let cached = self
            .cache
            .lock()
            .map_err(|_| INTERNAL.to_owned())?
            .image(&row.content)
            .map_err(|e| e.to_string())?
            .filter(|blob| photo::matches_blob(&row.content, blob));
        let downloaded = cached.is_none();
        let blob = match cached {
            Some(blob) => blob,
            None => {
                let engine = engine.ok_or("画像を取得するにはDiscordに接続してください。")?;
                engine
                    .download_image(&row)
                    .await
                    .map_err(|e| e.to_string())?
            }
        };
        let _guard = self.image_gate.lock().await;
        let (opened, blob) =
            tokio::task::spawn_blocking(move || (decode_file(&secrets, &post, &blob, full), blob))
                .await
                .map_err(|_| FAILED.to_owned())?;
        let opened = opened?;
        if self.revision.load(Ordering::SeqCst) != revision
            || self.generation.load(Ordering::SeqCst) != generation
            || self.image_row(&channel, id, image_id)?.content != row.content
        {
            return Err(GONE.into());
        }
        if downloaded {
            self.cache
                .lock()
                .map_err(|_| INTERNAL.to_owned())?
                .store_image(&row, &blob)
                .map_err(|e| e.to_string())?;
        }
        Ok(opened)
    }
}

#[tauri::command]
pub(super) async fn load_image(
    state: State<'_, Arc<Core>>,
    message_id: String,
    image_id: String,
    full: bool,
) -> AppResult<Response> {
    let engine = state.engine().await.ok();
    state
        .read_image(&message_id, &image_id, full, engine.as_deref())
        .await
        .map(Opened::response)
}

/// Only a path returned by the native Save As dialog reaches this function.
fn write_original(path: &Path, image: &Opened) -> AppResult<()> {
    use std::io::Write;
    // The Windows drive prefix is outside file_name. Reject NTFS alternate
    // streams even if a filename was typed into the native dialog manually.
    if path
        .file_name()
        .is_none_or(|s| s.to_string_lossy().contains(':'))
    {
        return Err("別のファイル名を指定してください。".into());
    }
    let ext = path
        .extension()
        .and_then(|s| s.to_str())
        .unwrap_or_default();
    if !ext.eq_ignore_ascii_case(image.kind.extension())
        && !(image.kind == media::Kind::Jpeg && ext.eq_ignore_ascii_case("jpeg"))
    {
        return Err("保存する画像の拡張子を変更しないでください。".into());
    }
    let (_, original) = media::split(&image.packet)?;
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(path)
        .map_err(|_| "新しいファイル名で保存してください。")?;
    file.write_all(original)
        .and_then(|_| file.sync_all())
        .map_err(|_| "画像の保存に失敗しました。保存先と空き容量を確認してください。".to_owned())
}

#[tauri::command]
pub(super) async fn save_image(
    state: State<'_, Arc<Core>>,
    message_id: String,
    image_id: String,
) -> AppResult<bool> {
    let engine = state.engine().await.ok();
    let opened = state
        .read_image(&message_id, &image_id, true, engine.as_deref())
        .await?;
    let ext = opened.kind.extension();
    let filename = format!("CipherChannel-{message_id}.{ext}");
    let Some(path) = tokio::task::spawn_blocking(move || {
        rfd::FileDialog::new()
            .set_title("画像を暗号化せずに保存")
            .add_filter("画像", &[ext])
            .set_file_name(&filename)
            .save_file()
    })
    .await
    .map_err(|_| FAILED.to_owned())?
    else {
        return Ok(false);
    };
    // Closing/removing an attachment while the system dialog was open
    // invalidates its capability. No renderer-selected path can be passed in.
    let secrets = state.secrets()?;
    let channel = secrets.channel_id.as_deref().ok_or(GONE)?;
    let row = state.image_row(channel, &message_id, &image_id)?;
    let post = crypto::verify_post(&secrets, &row.content, &row.author_id, channel)
        .map_err(|e| e.to_string())?;
    if photo::identifier(&secrets, &post)
        .map_err(|e| e.to_string())?
        .as_deref()
        != Some(&image_id)
    {
        return Err(GONE.into());
    }
    tokio::task::spawn_blocking(move || write_original(&path, &opened))
        .await
        .map_err(|_| FAILED.to_owned())??;
    Ok(true)
}
