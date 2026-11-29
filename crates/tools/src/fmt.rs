//! Sizes and times, written the way the model reads them.

use std::time::SystemTime;

/// A byte count: `812 B`, `4.2 KB`, `1.3 MB`.
pub(crate) fn size(bytes: u64) -> String {
    match bytes {
        0..1024 => format!("{bytes} B"),
        1024..1_048_576 => format!("{:.1} KB", bytes as f64 / 1024.0),
        _ => format!("{:.1} MB", bytes as f64 / 1_048_576.0),
    }
}

/// A time in the local zone, to the minute: `2026-11-12 14:09`.
pub(crate) fn time(at: SystemTime) -> String {
    jiff::ZonedDateTime::try_from(at)
        .map(|at| at.strftime("%Y-%m-%d %H:%M").to_string())
        .unwrap_or_default()
}
