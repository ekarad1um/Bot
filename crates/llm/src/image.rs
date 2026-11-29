//! Images in requests: each is read from its file when a request is sent, the newest first while they fit.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use base64::Engine;
use serde_json::{Value, json};

use crate::{Message, Part};

/// The base64 one request may carry in images, which every request sends again; every provider takes more.
pub(crate) const BUDGET: u64 = 12 * 1024 * 1024;

/// The images a request carries, by path, encoded: the newest first, while they fit in `budget`. An older
/// one is named instead, and so is one whose file is gone, so a long conversation never outgrows the
/// provider. Old images change only when the budget is full, which keeps the cached prefix.
pub(crate) fn inline(messages: &[Message], budget: u64) -> Images {
    let parts = messages.iter().rev().flat_map(|m| m.parts.iter().rev());
    let paths = parts.filter_map(|part| match part {
        Part::Image { path, .. } => Some(path.as_path()),
        _ => None,
    });
    let (mut shown, mut left) = (HashMap::new(), budget);
    // By its real path: a file named two ways, as through a home reached by a link, is one image.
    for path in paths.filter_map(|path| path.canonicalize().ok()) {
        let size = match std::fs::metadata(&path) {
            Ok(meta) if !shown.contains_key(&path) => meta.len().div_ceil(3) * 4,
            _ => continue,
        };
        if size > left {
            break;
        }
        if let Ok(bytes) = std::fs::read(&path) {
            left -= size;
            let data = base64::engine::general_purpose::STANDARD.encode(bytes);
            shown.insert(path, Some(data));
        }
    }
    shown
}

/// The images a request carries, by real path; each one's data is taken where the request first shows it.
pub(crate) type Images = HashMap<PathBuf, Option<String>>;

/// How the request sends the image at `path` here: its data, in the part `sent` makes of it, or a text part
/// with a line in its place. Its data goes once, where it first appears, so a photo read again while in view
/// is not sent twice.
pub(crate) fn show(images: &mut Images, path: &Path, sent: impl FnOnce(String) -> Value) -> Value {
    let real = path.canonicalize().unwrap_or_else(|_| path.to_path_buf());
    let line = match images.get_mut(&real).map(Option::take) {
        Some(Some(data)) => return sent(data),
        Some(None) => format!("[image {}: the same as above]", path.display()),
        None => format!(
            "[image {} not sent with this request; `read` it to see it again]",
            path.display()
        ),
    };
    json!({"type": "text", "text": line})
}

#[cfg(test)]
mod tests;
