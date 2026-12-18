use super::*;

fn verify(s: &Secrets, manifest: &str) -> Result<VerifiedPost, CryptoError> {
    verify_post(
        s,
        manifest,
        s.bot_id.as_deref().unwrap(),
        s.channel_id.as_deref().unwrap(),
    )
}

#[test]
fn image_manifest_hides_payload_and_binds_a_distinct_nonce_and_exact_blob() {
    let s = fixture();
    let plain = b"\0\x07CAPTION\x89PNG\r\n\x1a\nNOT-A-REAL-PICTURE";
    let (msg, blob) = prepare(&s, plain).unwrap();
    let (second, other) = prepare(&s, plain).unwrap();
    assert_ne!(blob, other);
    assert_ne!(msg.discord_request_nonce, second.discord_request_nonce);
    assert_ne!(msg.logical_message_id, second.logical_message_id);
    assert_eq!(msg.content.len(), 300);
    assert!(!msg.content.contains("CAPTION"));
    assert_eq!(file_size(&msg.content), Some(plain.len() + 16));
    assert!(matches_blob(&msg.content, &blob));
    assert!(!matches_blob(&msg.content, &other));
    let post = verify(&s, &msg.content).unwrap();
    assert_eq!(post.logical_id(), msg.logical_message_id);
    assert_eq!(open(&s, &post, &blob).unwrap().as_slice(), plain);
    assert_ne!(
        identifier(&s, &post).unwrap(),
        identifier(&s, &verify(&s, &second.content).unwrap()).unwrap()
    );
    assert!(matches!(
        Assembly::new(post).finish(&s),
        Err(CryptoError::Attachment)
    ));
}

#[test]
fn tampering_truncation_unknown_versions_and_splicing_fail_closed() {
    let s = fixture();
    let (msg, blob) = prepare(&s, b"\0\0private").unwrap();
    let base = decode_canonical(&msg.content[PREFIX.len()..]).unwrap();
    let post = verify(&s, &msg.content).unwrap();
    for i in [
        0,
        1,
        2,
        35,
        77,
        words::HEADER_LEN,
        NONCE_END,
        NONCE_END + 8,
        DESCRIPTOR_END,
        MANIFEST - 1,
    ] {
        let mut changed = base.clone();
        changed[i] ^= 1;
        assert!(
            verify(&s, &format!("{PREFIX}{}", URL_SAFE_NO_PAD.encode(changed))).is_err(),
            "{i}"
        );
    }
    for i in [0, 2, blob.len() - 1] {
        let mut modified = blob.clone();
        modified[i] ^= 1;
        assert!(matches!(
            open(&s, &post, &modified),
            Err(CryptoError::Authentication)
        ));
    }
    assert!(open(&s, &post, &blob[..blob.len() - 1]).is_err());
    for n in 0..msg.content.len() {
        assert!(unpack(&msg.content[..n]).is_err());
    }
    assert!(unpack(&(msg.content + "=")).is_err());
    assert!(file_size(&format!("{PREFIX}{}", "A".repeat(296))).is_none());
}

#[test]
fn another_bot_requires_trust_and_room_key_even_with_the_right_file() {
    let s = fixture();
    let (msg, blob) = prepare(&s, b"\0\0picture").unwrap();
    let mut receiver = Secrets::new("受信者").unwrap();
    receiver.bot_id = Some("999".into());
    receiver.channel_id.clone_from(&s.channel_id);
    receiver.room.clone_from(&s.room);
    let author = s.bot_id.as_deref().unwrap();
    let channel = s.channel_id.as_deref().unwrap();
    let receive = |r: &Secrets| verify_post(r, &msg.content, author, channel);
    assert!(matches!(receive(&receiver), Err(CryptoError::Untrusted)));
    receiver
        .trusted_profiles
        .insert(author.into(), s.public_profile().unwrap());
    assert!(matches!(
        verify_post(&receiver, &msg.content, "999", channel),
        Err(CryptoError::WrongAuthor)
    ));
    assert!(matches!(
        verify_post(&receiver, &msg.content, author, "111"),
        Err(CryptoError::WrongRoom)
    ));
    let post = receive(&receiver).unwrap();
    receiver.rotate_room_key().unwrap();
    assert_eq!(
        open(&receiver, &post, &blob).unwrap().as_slice(),
        b"\0\0picture"
    );
    let key = s.room.as_ref().unwrap().active_key_id.clone();
    receiver
        .room
        .as_mut()
        .unwrap()
        .keys
        .get_mut(&key)
        .unwrap()
        .0[0] ^= 1;
    assert!(matches!(
        open(&receiver, &post, &blob),
        Err(CryptoError::Authentication)
    ));
    receiver.room.as_mut().unwrap().keys.remove(&key);
    assert!(matches!(
        identifier(&receiver, &post),
        Err(CryptoError::UnknownKey)
    ));
    assert!(matches!(
        open(&receiver, &post, &blob),
        Err(CryptoError::UnknownKey)
    ));
}

#[test]
fn maximum_binary_packet_is_bounded() {
    let s = fixture();
    let mut data = vec![42; MAX_PACKET];
    let (msg, blob) = prepare(&s, &data).unwrap();
    assert_eq!(file_size(&msg.content), Some(MAX_BLOB));
    assert_eq!(
        &*open(&s, &verify(&s, &msg.content).unwrap(), &blob).unwrap(),
        &data
    );
    data.push(42);
    assert!(prepare(&s, &data).is_err());
    assert!(prepare(&s, b"\0\0").is_err());
}
