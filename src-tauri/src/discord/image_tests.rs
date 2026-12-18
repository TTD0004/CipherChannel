use super::*;

#[test]
fn file_only_multipart_has_no_source_name_caption_or_mentions() {
    let (msg, mut blob) =
        photo::prepare(&crate::crypto::fixture(), b"\0\x07CAPTION\x89PNG").unwrap();
    let post = image_builder(&msg.content, &msg.discord_request_nonce, blob.clone()).unwrap();
    let body = serde_json::to_value(&post).unwrap();
    assert!(body["content"].is_null());
    assert_eq!(body["nonce"], msg.discord_request_nonce);
    assert_eq!(body["enforce_nonce"], true);
    assert_eq!(body["allowed_mentions"]["parse"], serde_json::json!([]));
    assert_eq!(body["attachments"].as_array().unwrap().len(), 1);
    assert_eq!(body["attachments"][0]["filename"], "cipher.bin");
    assert_eq!(body["attachments"][0]["description"], msg.content);
    assert!(!body.to_string().contains("CAPTION"));
    blob[0] ^= 1;
    assert!(image_builder(&msg.content, &msg.discord_request_nonce, blob).is_err());
    assert!(image_builder("plain", "ok", vec![1; 10]).is_err());
    assert!(image_builder(
        &msg.content,
        "too long request nonce exceeding maximum",
        vec![]
    )
    .is_err());
    assert!(!DiscordFailure::new(FailureKind::MissingAttachFiles).is_configuration());
}

#[test]
fn ordinary_attachments_and_copied_text_are_never_treated_as_images() {
    let (msg, blob) = photo::prepare(&crate::crypto::fixture(), b"\0\0Picture").unwrap();
    let mut message = Message::default();
    message.id = MessageId::new(5);
    message.channel_id = ChannelId::new(7);
    message.author.id = UserId::new(8);
    message.attachments.push(serde_json::from_value(serde_json::json!({
        "id":"1337","filename":"cipher.bin","description":msg.content,
        "size":blob.len(), "url":"https://cdn.discordapp.com/attachments/7/1337/cipher.bin?hm=SECRET_ADDRESS",
        "proxy_url":"https://example.invalid/not-an-image"
    })).unwrap());
    let row = raw(message.clone());
    assert_eq!(row.content, msg.content);
    assert!(!serde_json::to_string(&row)
        .unwrap()
        .contains("SECRET_ADDRESS"));
    assert!(checked_attachment(&message, &row).is_ok());
    for change in 0..7 {
        let mut other = message.clone();
        match change {
            0 => other.id = MessageId::new(51),
            1 => other.channel_id = ChannelId::new(71),
            2 => other.author.id = UserId::new(81),
            3 => other.attachments[0].description = None,
            4 => other.attachments[0].filename = "public.png".into(),
            5 => other.attachments[0].size += 1,
            _ => other.attachments.push(message.attachments[0].clone()),
        }
        assert!(checked_attachment(&other, &row).is_err());
        if change >= 3 {
            assert!(!valid_ciphertext(&raw(other).content));
        }
    }
    message.attachments.clear();
    message.content.clone_from(&msg.content);
    assert!(!valid_ciphertext(&raw(message).content));
}

#[test]
fn only_the_exact_https_discord_cdn_attachment_is_allowed() {
    let good = "https://cdn.discordapp.com/attachments/7/1337/cipher.bin?ex=123&is=456&hm=abcd";
    assert_eq!(cdn_url(good, "7", "1337").unwrap().as_str(), good);
    for bad in [
        good.replace("https:", "http:"),
        good.replace(".com/", ".com.test/"),
        good.replace(".com/", ".com:8080/"),
        good.replace("cdn.", "secret@cdn."),
        good.replace("/7/", "/8/"),
        good.replace("/1337/", "/123/"),
        good.replace("/7/", "/7/../7/"),
        good.replace("cipher.bin", "other.png"),
        good.replace("/7/", "/%37/"),
        good.replace(".com/", ".com@evil.example/"),
        format!("{good}#fragment"),
        format!("{good}\r\nX-Inject: yes"),
        "file:///image".to_string(),
    ] {
        assert!(cdn_url(&bad, "7", "1337").is_err());
    }
}

// Exercise the actual Serenity multipart encoder and response parser with a
// one-request loopback endpoint. No credentials, Discord or DNS are needed.
#[tokio::test]
async fn serenity_uploads_the_exact_encrypted_file_and_receives_the_manifest() {
    use serenity::http::HttpBuilder;
    use std::time::Duration;
    use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
    use tokio::net::TcpListener;

    let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let deadline = Duration::from_secs(10);
    let token = "LOCAL-TEST-ONLY";
    let mut transport = SerenityTransport::new(token).unwrap();
    transport.http = Arc::new(
        HttpBuilder::new(token)
            .client(
                reqwest::Client::builder()
                    .no_proxy()
                    .timeout(deadline)
                    .build()
                    .unwrap(),
            )
            .proxy(format!("http://{}", listener.local_addr().unwrap()))
            .ratelimiter_disabled(true) // the fixture serves exactly one request
            .build(),
    );
    let s = crate::crypto::fixture();
    let channel = s.channel_id.as_deref().unwrap();
    let (msg, blob) = photo::prepare(&s, b"\0\x0ePRIVATE-TEXT!!\x89PNG\r\n\x1a\n").unwrap();
    let nonce = &msg.discord_request_nonce;
    let manifest = &msg.content;
    let denied = transport
        .send_image(channel, manifest, nonce, blob.clone())
        .await;
    assert!(matches!(denied, Err(e) if e.kind == FailureKind::MissingAttachFiles));
    transport.can_attach_files.store(true, Ordering::SeqCst);
    let server = async {
        let (stream, _) = listener.accept().await.unwrap();
        let mut reader = BufReader::new(stream);
        let mut line = String::new();
        reader.read_line(&mut line).await.unwrap();
        assert!(
            line.starts_with("POST ") && line.contains(&format!("/channels/{channel}/messages "))
        );
        let mut length = None;
        let mut multipart = false;
        loop {
            line.clear();
            assert!(reader.read_line(&mut line).await.unwrap() > 0);
            if line == "\r\n" {
                break;
            }
            let lower = line.to_ascii_lowercase();
            if let Some(n) = lower.strip_prefix("content-length:") {
                length = n.trim().parse::<usize>().ok();
            }
            multipart |= lower.starts_with("content-type: multipart/form-data; boundary=");
        }
        assert!(multipart);
        let n = length.filter(|n| *n < 8192).unwrap();
        let mut body = vec![0; n];
        reader.read_exact(&mut body).await.unwrap();
        let has = |data: &[u8]| body.windows(data.len()).any(|w| w == data);
        assert!(has(b"name=\"files[0]\"; filename=\"cipher.bin\""));
        assert!(has(b"name=\"payload_json\""));
        assert!(has(&blob) && has(manifest.as_bytes()) && has(nonce.as_bytes()));
        assert!(!has(b"PRIVATE-TEXT!!") && !has(b"\x89PNG\r\n\x1a\n"));
        let mut reply = Message::default();
        reply.id = MessageId::new(121);
        reply.channel_id = ChannelId::new(channel.parse().unwrap());
        reply.author.id = UserId::new(s.bot_id.as_deref().unwrap().parse().unwrap());
        reply.attachments.push(
            serde_json::from_value(serde_json::json!({
                "id":"314","filename":"cipher.bin","size":blob.len(),"description":manifest,
                "url":"https://example.invalid/cipher.bin","proxy_url":"https://example.invalid/"
            }))
            .unwrap(),
        );
        let data = serde_json::to_vec(&reply).unwrap();
        let header = format!("HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",data.len());
        reader.get_mut().write_all(header.as_bytes()).await.unwrap();
        reader.get_mut().write_all(&data).await.unwrap();
    };
    let client = transport.send_image(channel, manifest, nonce, blob.clone());
    let ((), result) = tokio::time::timeout(deadline, async { tokio::join!(server, client) })
        .await
        .unwrap();
    let result = result.unwrap();
    assert_eq!(result.id, "121");
    assert_eq!(result.content, *manifest);
    assert_eq!(result.author_id, s.bot_id.as_deref().unwrap());
}
