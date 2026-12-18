use super::*;
use crate::crypto::{decode_canonical, decrypt_message, fixture, verify_post, MAX_BODY_BYTES};
use crate::discord::validate_outgoing;
use std::collections::BTreeSet;
use MessageFormat::*;

const FORMATS: [MessageFormat; 3] = [Standard, Japanese, English];

fn receive(s: &Secrets, content: &str) -> Result<VerifiedPost, CryptoError> {
    verify_post(
        s,
        content,
        s.bot_id.as_deref().unwrap(),
        s.channel_id.as_deref().unwrap(),
    )
}

#[test]
fn every_format_splits_at_the_true_single_post_boundary() {
    let mut s = fixture();
    for (bot, channel) in [
        ("1", "2"),
        ("123456789012345678", "234567890123456789"),
        ("18446744073709551615", "18446744073709551614"),
    ] {
        s.bot_id = Some(bot.into());
        s.channel_id = Some(channel.into());
        s.room.as_mut().unwrap().channel_id = channel.into();
        for (format, limit) in [
            (Standard, standard_limit(&s).unwrap()),
            (Japanese, 463),
            (English, 295),
        ] {
            let text = "a".repeat(limit);
            let single = prepare_posts(&s, &text, format).unwrap();
            assert_eq!(single.len(), 1);
            let old = decrypt_message(&s, &single[0].content, bot, channel).unwrap();
            assert!(old.header.protocol_version < 3);
            assert_eq!(old.plaintext, text);
            let text = text + "x";
            assert!(matches!(
                encrypt_message_as(&s, &text, format),
                Err(CryptoError::TooLong)
            ));
            let posts = prepare_posts(&s, &text, format).unwrap();
            assert_eq!(posts.len(), 2);
            assert!(matches!(
                decrypt_message(&s, &posts[0].content, bot, channel),
                Err(CryptoError::Incomplete)
            ));
            let mut assembly = Assembly::new(receive(&s, &posts[1].content).unwrap());
            assembly
                .insert(receive(&s, &posts[0].content).unwrap())
                .unwrap();
            assert_eq!(assembly.finish(&s).unwrap().plaintext, text);
        }
    }
}

#[test]
fn mixed_unicode_round_trips_in_reverse_order_and_duplicates_do_not_count() {
    let sender = fixture();
    let profile = sender.public_profile().unwrap();
    let channel = sender.channel_id.as_deref().unwrap();
    let mut receiver = fixture();
    receiver.bot_id = Some("345678901234567890".into());
    receiver.room = sender.room.clone();
    let text = "  日本語🍇\n🧑‍💻 café e\u{301}　 \n".repeat(93);
    for format in FORMATS {
        let posts = prepare_posts(&sender, &text, format).unwrap();
        assert!(posts.len() > 2);
        let read = |reader: &Secrets, index: usize| {
            verify_post(reader, &posts[index].content, &profile.bot_id, channel)
        };
        receiver.trusted_profiles.clear();
        assert!(matches!(read(&receiver, 0), Err(CryptoError::Untrusted)));
        receiver
            .trust_profile(profile.clone(), &profile.fingerprint)
            .unwrap();
        receiver.rotate_room_key().unwrap();
        let mut assembly = Assembly::new(read(&receiver, 0).unwrap());
        for index in (0..posts.len()).rev() {
            let post = &posts[index];
            let prefix = match format {
                Standard => "CC3.",
                Japanese => "ことのは ",
                English => "cipher words ",
            };
            assert!(post.content.starts_with(prefix));
            assert!(!post.content.contains("日本語"));
            validate_outgoing(&post.content, &post.discord_request_nonce).unwrap();
            assembly.insert(read(&receiver, index).unwrap()).unwrap();
            assembly.insert(read(&receiver, index).unwrap()).unwrap();
        }
        assert_eq!(assembly.progress(), (posts.len(), posts.len()));
        let complete = assembly.finish(&receiver).unwrap();
        assert_eq!(complete.plaintext, text);
        assert_eq!(
            complete.header.logical_message_id,
            posts[0].logical_message_id
        );
    }
}

#[test]
fn full_capacity_and_maximum_body_are_bounded_before_transport() {
    let s = fixture();
    for (format, expected) in [(Standard, 13), (Japanese, 35), (English, 54)] {
        let exact = capacity(format) * 2 - TAG;
        let full = prepare_posts(&s, &"a".repeat(exact), format).unwrap();
        assert_eq!(full.len(), 2);
        for post in &full {
            assert_eq!(
                post.content.encode_utf16().count(),
                if format == Japanese { 1999 } else { 2000 }
            );
        }
        assert_eq!(
            prepare_posts(&s, &"a".repeat(exact + 1), format)
                .unwrap()
                .len(),
            3
        );
        let text = "🌊".repeat(MAX_BODY_BYTES / 4);
        let posts = prepare_posts(&s, &text, format).unwrap();
        assert_eq!(posts.len(), expected);
        let mut nonces = BTreeSet::new();
        let mut group = Assembly::new(receive(&s, &posts[0].content).unwrap());
        for post in &posts {
            assert!(nonces.insert(&post.discord_request_nonce));
            assert_eq!(post.logical_message_id, posts[0].logical_message_id);
            validate_outgoing(&post.content, &post.discord_request_nonce).unwrap();
            group.insert(receive(&s, &post.content).unwrap()).unwrap();
        }
        assert_eq!(group.finish(&s).unwrap().plaintext, text);
        assert!(matches!(
            prepare_posts(&s, &(text + "x"), format),
            Err(CryptoError::BodyTooLong)
        ));
        assert!(matches!(
            prepare_posts(&s, &" \n".repeat(2000), format),
            Err(CryptoError::Empty)
        ));
    }
}

#[test]
fn index_count_nonce_signature_and_body_are_authenticated() {
    let s = fixture();
    let posts = prepare_posts(&s, &"a".repeat(3000), Standard).unwrap();
    let bytes = decode_canonical(&posts[0].content[4..]).unwrap();
    let modify = |at: usize, value: u8| {
        let mut changed = bytes.clone();
        changed[at] = value;
        format!("CC3.{}", URL_SAFE_NO_PAD.encode(changed))
    };
    for index in [
        0,
        NONCE,
        NONCE + 1,
        bytes.len() - HEADER - SIGNATURE,
        bytes.len() - HEADER,
        bytes.len() - 1,
    ] {
        let changed = modify(index, bytes[index] ^ 1);
        assert!(matches!(receive(&s, &changed), Err(CryptoError::Signature)));
    }
    for invalid in [
        modify(NONCE, 3),
        modify(bytes.len() - HEADER, 1),
        modify(bytes.len() - HEADER, 255),
        modify(bytes.len() - HEADER + 1, 2),
        modify(bytes.len() - HEADER + 2, 1),
        "CC3.".into(),
    ] {
        assert!(receive(&s, &invalid).is_err());
        assert!(validate_outgoing(&invalid, "nonce").is_err());
    }
    assert!(matches!(
        verify_post(&s, &posts[0].content, "1", s.channel_id.as_deref().unwrap()),
        Err(CryptoError::WrongAuthor)
    ));
    assert!(matches!(
        verify_post(&s, &posts[0].content, s.bot_id.as_deref().unwrap(), "2"),
        Err(CryptoError::WrongRoom)
    ));
}

#[test]
fn incomplete_conflicting_and_spliced_messages_cannot_be_displayed() {
    let s = fixture();
    let posts = prepare_posts(&s, &"x".repeat(1500), English).unwrap();
    let other = prepare_posts(&s, &"y".repeat(1500), English).unwrap();
    let mut group = Assembly::new(receive(&s, &posts[0].content).unwrap());
    assert!(matches!(
        group.insert(receive(&s, &other[1].content).unwrap()),
        Err(CryptoError::Conflict)
    ));
    assert!(matches!(group.finish(&s), Err(CryptoError::Incomplete)));
    // Even with a valid signature from the original signer the complete AEAD
    // must authenticate after all pieces have been put back in order.
    let mut group = Assembly::new(receive(&s, &posts[0].content).unwrap());
    for (i, post) in posts.iter().enumerate().skip(1) {
        let mut env = receive(&s, &post.content).unwrap().envelope;
        if i == 1 {
            env.ciphertext[1] ^= 1;
        }
        let sig = SigningKey::from_bytes(&s.signing_secret)
            .sign(&frame_signature(
                DOMAIN,
                &env.header_bytes,
                &env.nonce,
                &env.ciphertext,
            ))
            .to_bytes();
        let signed = words::encode(
            English,
            &env.header_bytes,
            env.nonce.as_slice().try_into().unwrap(),
            &env.ciphertext,
            &sig,
        )
        .unwrap();
        group.insert(receive(&s, &signed).unwrap()).unwrap();
    }
    assert!(matches!(group.finish(&s), Err(CryptoError::Authentication)));
}
