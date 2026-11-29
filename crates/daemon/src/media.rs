//! Media a channel sends: kept once in `inbox/`, named by its content, so records carry a path rather than
//! the bytes, and an agent can be given the file.

use std::path::Path;

use base64::Engine;

use crate::frame::{Input, WirePart};

/// Keeps each image of an input in `$BOT_HOME/inbox/` and swaps its bytes for the path, as a smaller JPEG if it
/// does not fit what every provider takes. An image that is not a PNG, JPEG, GIF or WebP that opens refuses
/// the whole input.
pub fn keep(home: &Path, input: &mut Input) -> Result<(), (&'static str, String)> {
    let bad = |why: String| ("bad_image", why);
    for part in &mut input.parts {
        let WirePart::Image { mime, data, path } = part else {
            continue;
        };
        if path.is_some() {
            return Err(bad("send an image's data; the hub sets its path".into()));
        }
        let bytes = base64::engine::general_purpose::STANDARD.decode(data.as_bytes());
        let bytes = bytes.map_err(|e| bad(format!("an image's data is not base64: {e}")))?;
        let kind =
            tools::image(&bytes).ok_or(bad("send images as PNG, JPEG, GIF or WebP".into()))?;
        let fitted = tools::fit(&bytes, kind);
        let fitted = fitted.map_err(|e| bad(format!("an image cannot be opened: {e}")))?;
        let (bytes, kind) = fitted.map_or((bytes, kind), |(jpeg, _)| (jpeg, "image/jpeg"));
        let name = tools::keep(home, &bytes, kind);
        let name = name.map_err(|e| ("store", format!("cannot keep an image: {e}")))?;
        (*mime, *path) = (kind.to_owned(), Some(name));
        data.clear();
    }
    Ok(())
}
