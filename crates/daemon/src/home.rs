//! Where the home directory is, and what it contains.

use std::path::PathBuf;

use anyhow::{Context, Result};

/// The directories every home has, created by `bot init`.
pub const DIRS: [&str; 8] = [
    "mind",
    "skills",
    "log",
    "log/agents",
    "inbox",
    "workspace",
    "run",
    "secrets",
];

/// `$BOT_HOME`, or `~/.bot` when it is unset or empty.
pub fn dir() -> Result<PathBuf> {
    if let Some(home) = std::env::var_os("BOT_HOME").filter(|home| !home.is_empty()) {
        return Ok(PathBuf::from(home));
    }
    let user = std::env::var_os("HOME").context("neither BOT_HOME nor HOME is set")?;
    Ok(PathBuf::from(user).join(".bot"))
}
