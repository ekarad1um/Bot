//! Images as the model is shown them: their type read from their bytes, fitted to what every provider takes,
//! and kept once in `inbox/` under the name of their content.

use std::fs::{self, File};
use std::io::{self, Cursor, Write};
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};

use image::codecs::jpeg::JpegEncoder;
use image::{DynamicImage, ImageDecoder, ImageFormat, ImageReader, ImageResult, Limits, RgbaImage};

/// The most bytes an image is shown as it is.
const IMAGE_MAX: u64 = 5 * 1024 * 1024;
/// The most pixels on an image's long side: Anthropic refuses more once a request holds 20 images.
const LONG: u32 = 2000;
/// The most memory opening an image may take, which a small board can spare.
const OPENED_MAX: u64 = 256 << 20;

/// An image made a JPEG to be shown, with its width and height.
pub type Jpeg = (Vec<u8>, (u32, u32));

/// The image of type `kind` as every provider takes it: `None` when it fits as it is, as most do; else a JPEG
/// at most `LONG` pixels on its long side, upright and white where it was see-through, and its width and
/// height.
pub fn fit(bytes: &[u8], kind: &str) -> ImageResult<Option<Jpeg>> {
    let format = ImageFormat::from_mime_type(kind).expect("a type `image` names");
    let mut decoder = ImageReader::with_format(Cursor::new(bytes), format).into_decoder()?;
    let (width, height) = decoder.dimensions();
    // Gemini takes no GIF.
    if bytes.len() as u64 <= IMAGE_MAX && width.max(height) <= LONG && format != ImageFormat::Gif {
        return Ok(None);
    }
    // A decoder opened this way leaves its limit on memory unchecked.
    let mut limits = Limits::default();
    limits.max_alloc = Some(OPENED_MAX);
    limits.reserve(decoder.total_bytes())?;
    let orientation = decoder.orientation()?;
    let mut picture =
        DynamicImage::from_decoder(decoder)?.thumbnail(LONG.min(width), LONG.min(height));
    picture.apply_orientation(orientation);
    let mut white = RgbaImage::from_pixel(picture.width(), picture.height(), image::Rgba([255; 4]));
    image::imageops::overlay(&mut white, &picture.into_rgba8(), 0, 0);
    let shown = DynamicImage::ImageRgba8(white).into_rgb8();
    let mut jpeg = Vec::new();
    shown.write_with_encoder(JpegEncoder::new_with_quality(&mut jpeg, 85))?;
    Ok(Some((jpeg, shown.dimensions())))
}

/// Keeps an image in `inbox/` under the name of its content, written whole or not at all, and returns that
/// path within the home.
pub fn keep(home: &Path, bytes: &[u8], kind: &str) -> io::Result<String> {
    static N: AtomicU64 = AtomicU64::new(0);
    let digest = ring::digest::digest(&ring::digest::SHA256, bytes);
    let hex = u128::from_be_bytes(digest.as_ref()[..16].try_into().expect("32 bytes"));
    let name = format!("inbox/{hex:032x}.{}", &kind["image/".len()..]);
    let (file, n) = (home.join(&name), N.fetch_add(1, Ordering::Relaxed));
    let part = file.with_extension(format!("{n}.part"));
    // On the disk before it has its name: a power cut could leave a new name empty, and an empty image fails
    // every request that shows it.
    if !file.exists() {
        let mut written = File::create(&part)?;
        written.write_all(bytes).and_then(|()| written.sync_all())?;
        fs::rename(&part, &file)?;
    }
    Ok(name)
}

/// The image type of a file, from its first bytes: PNG, JPEG, GIF or WebP.
pub fn image(head: &[u8]) -> Option<&'static str> {
    match head {
        [0x89, b'P', b'N', b'G', ..] => Some("image/png"),
        [0xFF, 0xD8, 0xFF, ..] => Some("image/jpeg"),
        [b'G', b'I', b'F', b'8', ..] => Some("image/gif"),
        [b'R', b'I', b'F', b'F', _, _, _, _, rest @ ..] if rest.starts_with(b"WEBP") => {
            Some("image/webp")
        }
        _ => None,
    }
}
