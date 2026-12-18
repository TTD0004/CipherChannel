use super::*;

fn encoded(w: u32, h: u32, format: ImageFormat) -> Vec<u8> {
    let mut file = Cursor::new(Vec::new());
    DynamicImage::new_rgb8(w, h)
        .write_to(&mut file, format)
        .unwrap();
    file.into_inner()
}

#[test]
fn accepted_raster_formats_produce_bounded_png_previews() {
    for (format, kind) in [
        (ImageFormat::Png, Kind::Png),
        (ImageFormat::Jpeg, Kind::Jpeg),
        (ImageFormat::WebP, Kind::Webp),
    ] {
        let data = encoded(1120, 30, format);
        let picture = decode(&data).unwrap();
        assert_eq!(picture.kind, kind);
        let thumb = picture.thumbnail().unwrap();
        let thumb = decode(&thumb).unwrap();
        assert_eq!(thumb.kind, Kind::Png);
        assert_eq!(thumb.pixels.width(), 896);
        assert_eq!(thumb.pixels.height(), 24);
    }
}

#[test]
fn reject_text_animation_corruption_and_extreme_dimensions_before_rendering() {
    for bytes in [
        b"".as_slice(),
        b"GIF89a",
        b"<svg onload='bad'/>",
        b"\x89PNG\r\n\x1a\n",
        b"RIFF\0\0\0\0WEBP",
        b"\xff\xd8\xff",
    ] {
        assert!(decode(bytes).is_err());
    }
    assert!(decode(&encoded(8193, 1, ImageFormat::Png)).is_err());
    assert!(decode(&vec![0; MAX_IMAGE + 1]).is_err());
}

#[test]
fn animated_png_and_webp_containers_are_rejected_even_for_one_frame() {
    // The PNG encoder supplies IHDR, IDAT and IEND. Insert the APNG
    // animation and frame control chunks (one 1x1 frame) after IHDR.
    let png = encoded(1, 1, ImageFormat::Png);
    let apng = [
        &png[..33],
        b"\0\0\0\x08acTL\0\0\0\x01\0\0\0\0\xb4\x2d\xe9\xa0",
        b"\0\0\0\x1afcTL\0\0\0\0\0\0\0\x01\0\0\0\x01\0\0\0\0\0\0\0\0\0\x01\0\x0a\0\0\x5a\x7f\x30\xd0",
        &png[33..],
    ].concat();
    assert!(PngDecoder::new(Cursor::new(&apng))
        .unwrap()
        .is_apng()
        .unwrap());
    assert!(decode(&apng).is_err());

    // Wrap the encoded VP8L data in a one-frame animated WebP container.
    let webp = encoded(1, 1, ImageFormat::WebP);
    let frame = &webp[12..];
    let mut animation =
        b"RIFF\0\0\0\0WEBPVP8X\x0a\0\0\0\x02\0\0\0\0\0\0\0\0\0ANIM\x06\0\0\0\0\0\0\0\0\0ANMF"
            .to_vec();
    animation.extend_from_slice(&(frame.len() as u32 + 16).to_le_bytes());
    animation.extend_from_slice(&[0; 16]);
    animation.extend_from_slice(frame);
    let size = (animation.len() as u32 - 8).to_le_bytes();
    animation[4..8].copy_from_slice(&size);
    assert!(WebPDecoder::new(Cursor::new(&animation))
        .unwrap()
        .has_animation());
    assert!(decode(&animation).is_err());
}

#[test]
fn caption_frame_checks_both_lengths_and_utf8_without_splitting_code_points() {
    let mut packet = vec![0, 7];
    packet.extend_from_slice("字😊".as_bytes());
    packet.push(42);
    assert_eq!(split(&packet).unwrap(), ("字😊", &[42][..]));
    for malformed in [
        b"".as_slice(),
        b"\0",
        b"\0\0",
        b"\0\x03x",
        b"\0\x01\xffy",
        b"\xff\xffx",
    ] {
        assert!(split(malformed).is_err());
    }
    let mut packet = vec![0x40, 0x00];
    packet.extend(std::iter::repeat_n(b'A', MAX_BODY_BYTES + MAX_IMAGE));
    assert!(split(&packet).is_ok());
    packet.push(1);
    assert!(split(&packet).is_err());
    packet[1] = 1;
    assert!(split(&packet).is_err());
}
