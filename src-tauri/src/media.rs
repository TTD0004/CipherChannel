//! Byte limits, static raster decoders and local previews. A file name, extension or
//! browser-supplied MIME type never decides what is rendered or saved.
use crate::crypto::{photo::MAX_IMAGE, MAX_BODY_BYTES};
use image::{
    codecs::{jpeg::JpegDecoder, png::PngDecoder, webp::WebPDecoder},
    DynamicImage, ImageDecoder, ImageFormat, Limits,
};
use std::io::Cursor;

const INVALID: &str = "画像を読み込めません。静止画のPNG・JPEG・WebPを選択してください。";
const DIMENSIONS: &str =
    "画像が大きすぎます。各辺8,192px、合計2,400万画素までの画像を選んでください。";
const PACKET_ERROR: &str = "画像または説明文の形式が不正です。";
const MAX_EDGE: u32 = 8192;
const MAX_PIXELS: u64 = 24_000_000;
const MAX_DECODE: u64 = 96 * 1024 * 1024;

#[cfg(test)]
mod tests;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[repr(u8)]
pub(crate) enum Kind {
    Png = 1,
    Jpeg = 2,
    Webp = 3,
}
impl Kind {
    pub(crate) fn extension(self) -> &'static str {
        match self {
            Self::Png => "png",
            Self::Jpeg => "jpg",
            Self::Webp => "webp",
        }
    }
}

/// The raw upload IPC and CC4 plaintext share this exact layout.
pub(crate) fn split(packet: &[u8]) -> Result<(&str, &[u8]), String> {
    let prefix = packet.get(..2).ok_or(PACKET_ERROR)?;
    let n = usize::from(u16::from_be_bytes([prefix[0], prefix[1]]));
    if n > MAX_BODY_BYTES {
        return Err(crate::crypto::CryptoError::BodyTooLong.to_string());
    }
    let caption =
        std::str::from_utf8(packet.get(2..2 + n).ok_or(PACKET_ERROR)?).map_err(|_| PACKET_ERROR)?;
    let image = &packet[2 + n..];
    check_length(image)?;
    Ok((caption, image))
}

fn check_length(bytes: &[u8]) -> Result<(), String> {
    if bytes.len() > MAX_IMAGE {
        return Err("画像は1枚8 MiBまでです。".into());
    }
    if bytes.is_empty() {
        return Err(INVALID.into());
    }
    Ok(())
}

pub(crate) struct Decoded {
    pub(crate) kind: Kind,
    pixels: DynamicImage,
}

fn read_pixels(mut decoder: impl ImageDecoder, limits: Limits) -> Result<DynamicImage, String> {
    let (w, h) = decoder.dimensions();
    if w == 0
        || h == 0
        || w > MAX_EDGE
        || h > MAX_EDGE
        || u64::from(w) * u64::from(h) > MAX_PIXELS
        || decoder.total_bytes() > MAX_DECODE
    {
        return Err(DIMENSIONS.into());
    }
    decoder.set_limits(limits).map_err(|_| DIMENSIONS)?;
    let orientation = decoder.orientation().map_err(|_| INVALID)?;
    let mut pixels = DynamicImage::from_decoder(decoder).map_err(|_| INVALID)?;
    pixels.apply_orientation(orientation);
    Ok(pixels)
}

pub(crate) fn decode(bytes: &[u8]) -> Result<Decoded, String> {
    check_length(bytes)?;
    let mut limits = Limits::default();
    limits.max_image_width = Some(MAX_EDGE);
    limits.max_image_height = Some(MAX_EDGE);
    limits.max_alloc = Some(MAX_DECODE);
    let reader = Cursor::new(bytes);
    let (kind, pixels) = match image::guess_format(bytes) {
        Ok(ImageFormat::Png) => {
            let decoder = PngDecoder::with_limits(reader, limits.clone()).map_err(|_| INVALID)?;
            if decoder.is_apng().map_err(|_| INVALID)? {
                return Err(INVALID.into());
            }
            (Kind::Png, read_pixels(decoder, limits)?)
        }
        Ok(ImageFormat::Jpeg) => {
            let decoder = JpegDecoder::new(reader).map_err(|_| INVALID)?;
            (Kind::Jpeg, read_pixels(decoder, limits)?)
        }
        Ok(ImageFormat::WebP) => {
            let decoder = WebPDecoder::new(reader).map_err(|_| INVALID)?;
            if decoder.has_animation() {
                return Err(INVALID.into());
            }
            (Kind::Webp, read_pixels(decoder, limits)?)
        }
        _ => return Err(INVALID.into()),
    };
    Ok(Decoded { kind, pixels })
}

impl Decoded {
    // Generate a bounded preview with no metadata. The original stays encrypted
    // at rest and is decrypted separately for the full-size viewer or export.
    pub(crate) fn thumbnail(self) -> Result<Vec<u8>, String> {
        let preview = if self.pixels.width() > 896 || self.pixels.height() > 640 {
            self.pixels.thumbnail(896, 640)
        } else {
            self.pixels
        };
        let mut out = Cursor::new(Vec::new());
        preview
            .write_to(&mut out, ImageFormat::Png)
            .map_err(|_| INVALID)?;
        Ok(out.into_inner())
    }
}
