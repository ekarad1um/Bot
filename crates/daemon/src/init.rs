//! `bot init`: a new home whose config loads without edits.

use std::fs::{self, DirBuilder, OpenOptions};
use std::io::{ErrorKind, Read, Write};
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::path::Path;

use anyhow::{Context, Result, bail};

use crate::home;

/// The agents `bot init --agent` can configure, each with the config it adds. Any other ACP agent is
/// configured by hand.
pub const AGENTS: [&str; 5] = ["pi", "claude", "codex", "goose", "opencode"];

/// The config that `bot init --agent <name>` adds.
pub fn agent(name: &str) -> Result<&'static str> {
    Ok(match name {
        "pi" => include_str!("../templates/agents/pi.toml"),
        "claude" => include_str!("../templates/agents/claude.toml"),
        "codex" => include_str!("../templates/agents/codex.toml"),
        "goose" => include_str!("../templates/agents/goose.toml"),
        "opencode" => include_str!("../templates/agents/opencode.toml"),
        _ => bail!("unknown agent `{name}`; choose pi, claude, codex, goose or opencode"),
    })
}

/// The channels every home starts with, each with a generated token.
const CHANNELS: [&str; 2] = ["cli", "webui"];

/// Creates the home at `home`, which must not exist or must be an empty directory. `agent` is the config
/// of one of [`AGENTS`], added to the home's own. Built beside its target and renamed into place, so a
/// failure leaves nothing half-written.
pub fn create(home: &Path, agent: Option<&str>) -> Result<()> {
    match fs::symlink_metadata(home) {
        Ok(meta) if meta.is_dir() && fs::read_dir(home)?.next().is_none() => {}
        Ok(_) => bail!("{} already exists; not touching it", home.display()),
        Err(e) if e.kind() == ErrorKind::NotFound => {}
        Err(e) => return Err(e).with_context(|| format!("cannot inspect {}", home.display())),
    }
    let name = home.file_name();
    let name = name.with_context(|| format!("{} has no file name", home.display()))?;
    let parent = home.parent().filter(|p| !p.as_os_str().is_empty());
    let parent = parent.unwrap_or(Path::new("."));
    fs::create_dir_all(parent).with_context(|| format!("cannot create {}", parent.display()))?;
    let staging = parent.join(format!(".{}.init-{}", name.display(), std::process::id()));
    mkdir(&staging)?;
    let result = populate(&staging, agent).and_then(|()| {
        fs::rename(&staging, home)
            .with_context(|| format!("cannot move the new home to {}", home.display()))
    });
    result.inspect_err(|_| {
        let _ = fs::remove_dir_all(&staging);
    })
}

fn populate(dir: &Path, agent: Option<&str>) -> Result<()> {
    for sub in home::DIRS {
        mkdir(&dir.join(sub))?;
    }
    for channel in CHANNELS {
        write_new(&dir.join(format!("secrets/{channel}.token")), &token()?)?;
    }
    let config = include_str!("../templates/config.toml");
    let config = format!("{config}{}", agent.unwrap_or_default());
    let files = [
        ("config.toml", config.as_str()),
        ("mind/SOUL.md", include_str!("../templates/SOUL.md")),
        ("mind/USER.md", include_str!("../templates/USER.md")),
        ("mind/MEMORY.md", include_str!("../templates/MEMORY.md")),
        ("mind/notebook.md", ""),
    ];
    for (path, text) in files {
        write_new(&dir.join(path), text)?;
    }
    Ok(())
}

/// Creates a directory that only the owner can enter.
fn mkdir(path: &Path) -> Result<()> {
    let made = DirBuilder::new().mode(0o700).create(path);
    made.with_context(|| format!("cannot create {}", path.display()))
}

/// Writes a new file that only the owner can read.
fn write_new(path: &Path, text: &str) -> Result<()> {
    let mut options = OpenOptions::new();
    let file = options.write(true).create_new(true).mode(0o600).open(path);
    let written = file.and_then(|mut file| file.write_all(text.as_bytes()));
    written.with_context(|| format!("cannot write {}", path.display()))
}

/// 256 random bits as hex.
fn token() -> Result<String> {
    let mut bytes = [0u8; 32];
    let read = fs::File::open("/dev/urandom").and_then(|mut random| random.read_exact(&mut bytes));
    read.context("cannot read /dev/urandom")?;
    Ok(crate::hex(&bytes))
}
