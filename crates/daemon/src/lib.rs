//! The daemon: hub, main loop, supervisor, scheduler, memory, config and the CLI.

pub mod brain;
pub mod chat;
pub mod checkpoint;
pub mod cli;
pub mod config;
pub mod context;
pub mod delegate;
pub mod digest;
pub mod dream;
pub mod forget;
pub mod frame;
pub mod home;
pub mod hub;
pub mod init;
pub mod jobs;
pub mod legs;
pub mod log;
pub mod mark;
pub mod media;
pub mod probe;
pub mod prompt;
pub mod secret;
pub mod serve;
pub mod session;
pub mod supervisor;

use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::path::Path;
use std::sync::{Mutex, MutexGuard};

/// No holder of a daemon lock panics, so none is ever poisoned.
fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().expect("no lock holder panics")
}

/// Bytes as lowercase hex.
fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// Puts `item` at the back of `queue`, which keeps the latest `most`: the oldest goes to make room.
fn push<T>(queue: &mut std::collections::VecDeque<T>, item: T, most: usize) {
    if queue.len() == most {
        queue.pop_front();
    }
    queue.push_back(item);
}

/// Puts `text` in place of the file at `path`: written whole at `temp` beside it first, and on the disk before
/// it takes the file's place, or a power cut could leave it empty.
fn replace(temp: &Path, path: &Path, text: &str) -> io::Result<()> {
    let mut options = OpenOptions::new();
    options.write(true).create(true).truncate(true).mode(0o600);
    let mut file = options.open(temp)?;
    file.write_all(text.as_bytes())
        .and_then(|()| file.sync_all())?;
    fs::rename(temp, path)
}
