use super::*;
use crate::crypto::{decrypt_message, encrypt_message_as, fixture};
use crate::discord::validate_outgoing;
use sha2::{Digest, Sha256};

#[test]
fn dictionaries_are_stable_sorted_unique_and_fixed_width() {
    for dict in &DICTIONARIES {
        let (width, expected) = match dict.format {
            MessageFormat::Japanese => (
                2,
                "4dce226f1f50760a118be75cf1208831cf4813406261bd398a3a808d77502ab7",
            ),
            MessageFormat::English => (
                3,
                "d7c6b24a3b49dc2ff6ad2fcacce46a76371fcaae5a62dbdd71e1e3e52a7165e3",
            ),
            _ => unreachable!(),
        };
        assert!(dict.words.windows(2).all(|pair| pair[0] < pair[1]));
        assert!(dict.words.iter().all(|word| word.chars().count() == width
            && word.chars().all(|c| if width == 2 {
                ('ぁ'..='ん').contains(&c)
            } else {
                c.is_ascii_lowercase()
            })));
        assert_eq!(
            format!("{:x}", Sha256::digest(dict.words.join(" "))),
            expected
        );
    }
}

#[test]
fn both_languages_round_trip_between_trusted_bots_after_key_rotation() {
    let sender = fixture();
    let profile = sender.public_profile().unwrap();
    let channel = sender.channel_id.as_deref().unwrap();
    let text = "こんにちは 🌙\n2行目 <@123> & @everyone";
    for dict in &DICTIONARIES {
        let mut reader = fixture();
        reader.bot_id = Some("345678901234567890".into());
        reader.room = sender.room.clone();
        let first = encrypt_message_as(&sender, text, dict.format).unwrap();
        let second = encrypt_message_as(&sender, text, dict.format).unwrap();
        assert!(first.content.starts_with(dict.prefix));
        assert!(!first.content.contains('@'));
        assert!(!first.content.contains("CC1."));
        assert_ne!(
            decode(&first.content).unwrap().nonce,
            decode(&second.content).unwrap().nonce
        );
        assert_ne!(first.logical_message_id, second.logical_message_id);
        let read = |reader: &crate::secrets::Secrets| {
            decrypt_message(reader, &first.content, &profile.bot_id, channel)
        };
        assert!(matches!(read(&reader), Err(CryptoError::Untrusted)));
        reader
            .trust_profile(profile.clone(), &profile.fingerprint)
            .unwrap();
        reader.rotate_room_key().unwrap();
        let result = read(&reader).unwrap();
        assert_eq!(result.plaintext, text);
        assert_eq!(result.header.protocol_version, 2);
        assert_eq!(result.header.logical_message_id, first.logical_message_id);
        assert!(matches!(
            decrypt_message(&reader, &first.content, "123", channel),
            Err(CryptoError::WrongAuthor)
        ));
        assert!(matches!(
            decrypt_message(&reader, &first.content, &profile.bot_id, "234"),
            Err(CryptoError::WrongRoom)
        ));
    }
}

#[test]
fn limits_count_the_exact_discord_content_including_markers() {
    let s = fixture();
    for (format, limit, max_chars, words, chars) in [
        (MessageFormat::Japanese, 463, 1999, 218, 655),
        (MessageFormat::English, 295, 2000, 219, 880),
    ] {
        let sample = encrypt_message_as(&s, "こんにちは", format).unwrap();
        assert_eq!(sample.content.split(' ').count(), words);
        assert_eq!(sample.content.chars().count(), chars);
        let max_text = "字".repeat(limit / 3) + "a";
        assert_eq!(max_text.len(), limit);
        let max = encrypt_message_as(&s, &max_text, format).unwrap();
        assert_eq!(max.content.chars().count(), max_chars);
        assert_eq!(max.content.encode_utf16().count(), max_chars);
        validate_outgoing(&max.content, &max.discord_request_nonce).unwrap();
        assert!(matches!(
            encrypt_message_as(&s, &(max_text + "a"), format),
            Err(CryptoError::TooLong)
        ));
        assert!(matches!(
            encrypt_message_as(&s, " \n", format),
            Err(CryptoError::Empty)
        ));
    }
}

#[test]
fn a_single_valid_word_change_never_reveals_plaintext() {
    let s = fixture();
    let author = s.bot_id.as_deref().unwrap();
    let channel = s.channel_id.as_deref().unwrap();
    for dict in &DICTIONARIES {
        let text = "test";
        let original = encrypt_message_as(&s, text, dict.format).unwrap();
        let payload: Vec<_> = original
            .content
            .strip_prefix(dict.prefix)
            .unwrap()
            .split(' ')
            .collect();
        // Nonce, ciphertext, tag, signature and logical message ID.
        for index in [
            0,
            NONCE_LEN,
            NONCE_LEN + text.len(),
            NONCE_LEN + text.len() + TAG_LEN,
            payload.len() - 1,
        ] {
            let mut altered = payload.clone();
            altered[index] = if payload[index] == dict.words[0] {
                dict.words[1]
            } else {
                dict.words[0]
            };
            let content = format!("{}{}", dict.prefix, altered.join(" "));
            assert!(matches!(
                decrypt_message(&s, &content, author, channel),
                Err(CryptoError::Signature)
            ));
        }
    }
}

#[test]
fn a_dictionary_switch_requires_a_new_authenticated_packet() {
    let s = fixture();
    let packet = encrypt_message_as(&s, "test", MessageFormat::Japanese).unwrap();
    let decoded = decode(&packet.content).unwrap();
    let convert = |header: &[u8]| {
        encode(
            MessageFormat::English,
            header,
            decoded.nonce.as_slice().try_into().unwrap(),
            &decoded.ciphertext,
            decoded.signature.as_slice().try_into().unwrap(),
        )
        .unwrap()
    };
    let mut header = decoded.header_bytes.clone();
    assert!(matches!(
        decode(&convert(&header)),
        Err(CryptoError::Format)
    ));
    header[1] = 2;
    assert!(matches!(
        decrypt_message(
            &s,
            &convert(&header),
            s.bot_id.as_deref().unwrap(),
            s.channel_id.as_deref().unwrap()
        ),
        Err(CryptoError::Signature)
    ));
    header[0] = 1;
    assert!(matches!(
        decode(&convert(&header)),
        Err(CryptoError::Version)
    ));
}

#[test]
fn malformed_word_lists_are_rejected_before_posting_or_caching() {
    let s = fixture();
    for dict in &DICTIONARIES {
        let original = encrypt_message_as(&s, "a", dict.format).unwrap();
        let content = &original.content;
        let payload = content.strip_prefix(dict.prefix).unwrap();
        for invalid in [
            dict.prefix.to_owned(),
            format!("{content} "),
            format!(" {content}"),
            format!("{content} unknown"),
            format!("{}{}", dict.prefix, payload.split_once(' ').unwrap().1),
            format!("{}{}", dict.prefix, payload.replacen(' ', "  ", 1)),
            format!("{}{}", dict.prefix, payload.replacen(' ', "\n", 1)),
            format!("{}{}", dict.prefix, payload.replacen(' ', "\u{3000}", 1)),
            format!(
                "{}{}{payload}",
                dict.prefix,
                format!("{} ", dict.words[0]).repeat(600)
            ),
        ] {
            assert!(!crate::discord::valid_ciphertext(&invalid));
            assert!(validate_outgoing(&invalid, "nonce").is_err());
        }
    }
}
