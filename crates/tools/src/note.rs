//! `note`: one dated, attributed line appended to `mind/notebook.md`.

use std::fs::{self, OpenOptions};
use std::io::{self, ErrorKind, Write};
use std::os::unix::fs::{FileExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use agent::{BoxFuture, Effect, Output, Tool};
use llm::ToolSpec;
use serde::Deserialize;
use serde_json::{Value, json};
use tokio_util::sync::CancellationToken;

/// The notebook, under the home.
pub const NOTEBOOK: &str = "mind/notebook.md";
/// The longest note, in characters.
pub const CHARS: usize = 500;
/// The notes one turn may write.
const PER_TURN: u32 = 4;

/// What a note cites of the turn it is written in.
pub struct Cite {
    /// The turn.
    pub turn: u64,
    /// The event that prompted the note.
    pub event: u64,
    /// The turn's route.
    pub to: String,
}

/// The running turn as `note` sees it: what a note cites, or why the turn may not write one.
pub type Turn = Arc<dyn Fn() -> Result<Cite, String> + Send + Sync>;

/// Appends to the notebook.
pub struct Note {
    path: PathBuf,
    turn: Turn,
    /// The turn last written in, and how many notes it wrote.
    written: Mutex<(u64, u32)>,
}

impl Note {
    /// The tool, for the notebook of this home.
    pub fn new(home: &Path, turn: Turn) -> Self {
        Note {
            path: home.join(NOTEBOOK),
            turn,
            written: Mutex::default(),
        }
    }

    /// Checks a note against the turn and the limits, and takes one of the turn's notes for it.
    fn check(&self, args: &Args) -> Result<(Cite, String), String> {
        let cite = (self.turn)()?;
        let text = args.text.split_whitespace().collect::<Vec<_>>().join(" ");
        match text.chars().count() {
            0 => Err("A note needs text.".into()),
            n if n > CHARS => Err(format!(
                "A note is at most {CHARS} characters, and this one has {n}: keep what was said."
            )),
            _ => Ok(()),
        }?;
        let mut written = self.written.lock().expect("no panic holds it");
        if written.0 != cite.turn {
            *written = (cite.turn, 0);
        }
        if written.1 == PER_TURN {
            return Err(format!("A turn writes at most {PER_TURN} notes."));
        }
        written.1 += 1;
        Ok((cite, text))
    }
}

/// Appends a note under the next free number, and returns its id.
fn append(path: &Path, cite: &Cite, pin: bool, text: &str) -> std::io::Result<String> {
    // Past the dream's cursor too: the newest notes deleted by hand, a number behind it is never dreamt.
    let cursor = fs::read_to_string(path.with_file_name("dream.cursor")).unwrap_or_default();
    let dreamt =
        serde_json::from_str::<Value>(&cursor).map_or(0, |c| c["note"].as_u64().unwrap_or(0));
    let ids = notes(path)?.into_iter().map(|(id, _)| id);
    let id = 1 + ids.max().unwrap_or(0).max(dreamt);
    let when = jiff::ZonedDateTime::now().strftime("%Y-%m-%d %H:%M");
    let pin = if pin { " · pin" } else { "" };
    let Cite { event, to, .. } = cite;
    let line = format!("- n{id} · {when} · #{event} · {to}{pin} · {text}");
    append_line(path, &line)?;
    Ok(format!("n{id}"))
}

/// Appends a line to a file kept in place, such as the notebook or the journal: on a line of its own, even
/// after a last line left without its end by a hand or by a write cut short.
pub fn append_line(path: &Path, line: &str) -> io::Result<()> {
    let mut options = OpenOptions::new();
    options.read(true).append(true).create(true).mode(0o600);
    let (mut file, mut last) = (options.open(path)?, *b"\n");
    // An empty file has no last byte, and reads none.
    file.read_at(&mut last, file.metadata()?.len().saturating_sub(1))?;
    let gap = if last == *b"\n" { "" } else { "\n" };
    file.write_all(format!("{gap}{line}\n").as_bytes())
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Args {
    text: String,
    #[serde(default)]
    pin: bool,
}

impl Tool for Note {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "note".into(),
            description: "Write one dated line in `mind/notebook.md`: what was said, attributed, such as \
                          \"Owner: prefers aisle seats.\" `pin` marks what the owner asked you to keep. \
                          Returns the note's id."
                .into(),
            schema: json!({"type": "object",
                           "properties": {"text": {"type": "string"}, "pin": {"type": "boolean"}},
                           "required": ["text"]}),
        }
    }

    fn effect(&self) -> Effect {
        Effect::Change
    }

    fn call(&self, args: Value, _: CancellationToken) -> BoxFuture<'_, Output> {
        agent::boxed(async move {
            let args: Args = agent::args(args)?;
            let (cite, text) = self.check(&args).map_err(Output::error)?;
            let path = self.path.clone();
            let write = tokio::task::spawn_blocking(move || append(&path, &cite, args.pin, &text));
            match write.await.unwrap_or_else(|e| Err(io::Error::other(e))) {
                // A note is kept, and needs no word to the owner beyond the reply's own.
                Ok(id) => Ok(Output {
                    settled: true,
                    ..Output::ok(id)
                }),
                Err(e) => Err(Output::error(format!("The note was not written: {e}."))),
            }
        })
    }
}

/// The notes in a notebook, each as its number (42 for `n42`) and its line, in file order. A notebook not yet
/// written has none, and a character a crash cut in two is read as `�`.
pub fn notes(path: &Path) -> std::io::Result<Vec<(u64, String)>> {
    let text = match fs::read(path) {
        Ok(bytes) => String::from_utf8_lossy(&bytes).into_owned(),
        Err(e) if e.kind() == ErrorKind::NotFound => String::new(),
        Err(e) => return Err(e),
    };
    let noted = text.lines().filter_map(|line| {
        let id = line.strip_prefix("- n")?.split(' ').next()?.parse().ok()?;
        Some((id, line.to_owned()))
    });
    Ok(noted.collect())
}
