//! `ls`: a directory's entries, or the newest files under it that match a glob.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use agent::{BoxFuture, Effect, Output, Tool};
use llm::ToolSpec;
use serde::Deserialize;
use serde_json::{Value, json};
use tokio_util::sync::CancellationToken;

use crate::Roots;
use crate::fmt::{size, time};

/// Entries shown from one directory.
const ENTRIES: usize = 500;
/// Files shown from a glob.
const MATCHES: usize = 100;
/// Entries a walk visits before it gives up.
pub(crate) const WALK_MAX: usize = 100_000;
/// What a miss adds when its walk gave up: it did not look everywhere it names.
pub(crate) const CUT: &str = " It stopped after 100,000 entries: give a path to search the rest.";

/// Lists what is under a path in the read roots.
pub struct Ls {
    roots: Arc<Roots>,
}

impl Ls {
    /// The tool, over these roots.
    pub fn new(roots: Arc<Roots>) -> Self {
        Ls { roots }
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Args {
    path: Option<String>,
    glob: Option<String>,
}

impl Tool for Ls {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "ls".into(),
            description: "List a directory with sizes and modified times. With a glob such as \
                `**/*.md`, list the newest 100 matching files beneath it instead."
                .into(),
            schema: json!({
                "type": "object",
                "properties": {
                    "path": {"type": "string", "description": "Default: $BOT_HOME."},
                    "glob": {"type": "string"},
                },
            }),
        }
    }

    fn effect(&self) -> Effect {
        Effect::Look
    }

    fn call(&self, args: Value, cancel: CancellationToken) -> BoxFuture<'_, Output> {
        agent::boxed(async move {
            let args: Args = agent::args(args)?;
            let path = args.path.clone().unwrap_or_else(|| ".".into());
            let real = self.roots.resolve(&path).map_err(Output::error)?;
            let (roots, untrusted) = (self.roots.clone(), self.roots.untrusted(&real));
            // A glob with no path looks where `grep` does.
            let from = roots.from(args.path.map(|_| real.clone()));
            tokio::task::spawn_blocking(move || match args.glob {
                Some(glob) => matching(&roots, &from, &glob, &cancel).untrusted(untrusted),
                None => list(&roots, &real, &path).untrusted(untrusted),
            })
            .await
            .map_err(|e| Output::error(format!("ls failed: {e}")))
        })
    }
}

fn list(roots: &Roots, dir: &Path, name: &str) -> Output {
    let entries = match fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(e) => return Output::error(format!("Cannot list {name}: {e}.")),
    };
    // A listing passes over what the daemon keeps, as a walk does.
    let mut lines: Vec<String> = entries
        .filter_map(Result::ok)
        .filter(|entry| !roots.passes_over(&entry.path(), dir))
        .map(|entry| {
            let name = entry.file_name().to_string_lossy().into_owned();
            match entry.metadata() {
                Ok(meta) if meta.is_dir() => format!("{name}/"),
                Ok(meta) => {
                    let modified = meta.modified().map(time).unwrap_or_default();
                    format!("{name}  {}  {modified}", size(meta.len()))
                }
                Err(_) => name,
            }
        })
        .collect();
    if lines.is_empty() {
        return Output::ok(format!("{name} is empty."));
    }
    lines.sort();
    let more = lines.len().saturating_sub(ENTRIES);
    lines.truncate(ENTRIES);
    if more > 0 {
        let note = format!("[{more} more entries not shown; use a glob to narrow]");
        lines.push(note);
    }
    Output::ok(lines.join("\n"))
}

fn matching(roots: &Roots, from: &[PathBuf], pattern: &str, cancel: &CancellationToken) -> Output {
    let glob = match globset::Glob::new(pattern) {
        Ok(glob) => glob.compile_matcher(),
        Err(e) => return Output::error(format!("Invalid glob: {e}.")),
    };
    let mut found = Vec::new();
    let mut walk = roots.walk(from).filter_map(Result::ok);
    for entry in walk.by_ref().take(WALK_MAX) {
        if cancel.is_cancelled() {
            return Output::error("Cancelled.");
        }
        let is_file = entry.file_type().is_some_and(|kind| kind.is_file());
        if !is_file || !glob.is_match(Roots::beneath(entry.path(), from)) {
            continue;
        }
        if let Ok(meta) = entry.metadata() {
            let modified = meta.modified().unwrap_or(std::time::UNIX_EPOCH);
            found.push((modified, roots.display(entry.path()), meta.len()));
        }
    }
    if found.is_empty() {
        let (under, cut) = (roots.under(from), walk.next().map_or("", |_| CUT));
        return Output::ok(format!("No files match {pattern} under {under}.{cut}"));
    }
    found.sort_by_key(|f| std::cmp::Reverse(f.0));
    let more = found.len().saturating_sub(MATCHES);
    let line = |(modified, path, length)| format!("{path}  {}  {}", size(length), time(modified));
    let mut lines: Vec<String> = found.into_iter().take(MATCHES).map(line).collect();
    if more > 0 {
        lines.push(format!("[{more} more matches not shown; narrow the glob]"));
    }
    Output::ok(lines.join("\n"))
}
