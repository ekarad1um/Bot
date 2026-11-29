//! `forget`: the owner's forget, kept by striking what it names from the notebook, and by leaving out of
//! every later reading what cites it.

use std::collections::BTreeSet;
use std::fs;
use std::io::{self, ErrorKind};
use std::path::{Path, PathBuf};

use agent::{BoxFuture, Effect, Output, Tool};
use llm::ToolSpec;
use serde::Deserialize;
use serde_json::{Value, json};
use tokio_util::sync::CancellationToken;
use tools::{CHARS, Cite, NOTEBOOK, Turn};

/// What the owner had forgotten: the notes struck, the forgets themselves, and the events they rest on or
/// name.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Forgotten {
    /// Notes, by number.
    pub notes: BTreeSet<u64>,
    /// Events, by seq.
    pub events: BTreeSet<u64>,
}

impl Forgotten {
    /// What the notebook of this home says was forgotten; nothing if it cannot be read.
    pub fn of(home: &Path) -> Self {
        let mut forgotten = Forgotten::default();
        for (id, line) in tools::notes(&home.join(NOTEBOOK)).unwrap_or_default() {
            let fields: Vec<&str> = line.split(" · ").collect();
            let last = fields.last().copied().unwrap_or_default();
            let named = last.strip_prefix("forgets ");
            if named.is_none() && !last.starts_with("forgotten (") {
                continue;
            }
            forgotten.notes.insert(id);
            let named = named.into_iter().flat_map(|named| named.split(", "));
            for word in fields.get(2).into_iter().copied().chain(named) {
                forgotten.add(word);
            }
        }
        forgotten
    }

    /// Adds a note, as `n42`, or an event, as `#1834`; false for anything else.
    fn add(&mut self, word: &str) -> bool {
        match name(word) {
            Some((true, n)) => self.notes.insert(n),
            Some((false, seq)) => self.events.insert(seq),
            None => return false,
        };
        true
    }

    /// Whether a line cites anything forgotten, as `n42` or `#1834` anywhere in it.
    pub fn hides(&self, line: &str) -> bool {
        let mut words = line.split(|c: char| !c.is_ascii_alphanumeric() && c != '#');
        words.any(|word| match name(word) {
            Some((true, n)) => self.notes.contains(&n),
            Some((false, seq)) => self.events.contains(&seq),
            None => false,
        })
    }

    /// The lines of `text` that cite nothing forgotten, each with its own line end.
    pub fn keep(&self, text: &str) -> String {
        let lines = text.split_inclusive('\n');
        lines.filter(|line| !self.hides(line)).collect()
    }
}

/// A note's number, as in `n42`, or an event's, as in `#1834`: whether it is a note's, and the number.
fn name(word: &str) -> Option<(bool, u64)> {
    let (note, number) = match (word.strip_prefix('n'), word.strip_prefix('#')) {
        (Some(n), _) => (true, n),
        (_, Some(seq)) => (false, seq),
        _ => return None,
    };
    Some((note, number.parse().ok()?))
}

/// The main agent's `forget`.
pub struct Forget {
    home: PathBuf,
    turn: Turn,
}

impl Forget {
    /// The tool, for the notebook of this home; `turn` says what a forget cites, or why it may not be written.
    pub fn new(home: &Path, turn: Turn) -> Self {
        let home = home.to_owned();
        Forget { home, turn }
    }

    /// Strikes the notes named, keeping each line's number and sources, and notes the forget after them,
    /// then what holds instead, if anything, as a note of its own.
    fn forget(&self, what: &[String], holds: &str) -> Result<String, String> {
        let Cite { event, to, .. } = (self.turn)()?;
        let mut named = Forgotten::default();
        if what.is_empty() || !what.iter().all(|word| named.add(word)) {
            return Err("Name what to forget: notes as n42, events as #1834.".into());
        }
        let holds = holds.split_whitespace().collect::<Vec<_>>().join(" ");
        if holds.chars().count() > CHARS {
            return Err(format!("What holds is at most {CHARS} characters."));
        }
        let text = match fs::read(self.home.join(NOTEBOOK)) {
            Err(e) if e.kind() == ErrorKind::NotFound => Vec::new(),
            read => read.map_err(|e| format!("Cannot read the notebook: {e}."))?,
        };
        // A character a crash cut in two is read as `�`, as `tools::notes` reads it.
        let text = String::from_utf8_lossy(&text);
        let ids: Vec<u64> = text.lines().filter_map(number).collect();
        if let Some(n) = named.notes.iter().find(|n| !ids.contains(n)) {
            return Err(format!("n{n} is not in the notebook."));
        }
        // Past the dream's cursor too, as a note is, or the dream would pass over what holds.
        let dreamt = crate::dream::cursor(&self.home).note;
        let id = 1 + ids.iter().max().unwrap_or(&0).max(&dreamt);
        let struck = |line: &str| match number(line) {
            Some(n) if named.notes.contains(&n) => strike(line, id),
            _ => line.to_owned(),
        };
        let mut lines: Vec<String> = text.lines().map(struck).collect();
        let when = jiff::ZonedDateTime::now().strftime("%Y-%m-%d %H:%M");
        let what = what.join(", ");
        let forgets = format!("- n{id} · {when} · #{event} · {to} · forgets {what}");
        lines.push(forgets);
        let mut done = format!("Forgot {what}.");
        if !holds.is_empty() {
            let id = id + 1;
            lines.push(format!("- n{id} · {when} · #{event} · {to} · {holds}"));
            done += &format!(" n{id} says what holds.");
        }
        let written = crate::dream::write(&self.home, "notebook.md", &(lines.join("\n") + "\n"));
        written.map_err(|e| format!("The forget was not written: {e}."))?;
        // What cites it leaves the memory files and the journal now, before a search can find it there; the
        // next turn's start tries again if this fails.
        let forgotten = Forgotten::of(&self.home);
        if let Err(e) = files(&self.home, &forgotten).and_then(|()| journal(&self.home, &forgotten))
        {
            eprintln!("bot: forget: {e}");
        }
        Ok(done)
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Args {
    what: Vec<String>,
    #[serde(default)]
    holds: String,
}

impl Tool for Forget {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "forget".into(),
            description: "Forget what the owner asks you to forget: name the notes (n42) and the events \
                (#1834) that hold it. Their words leave the notebook and your memory files at once, and \
                nothing that cites them reaches you again. Give in `holds` what the owner \
                says holds instead, if anything, without a word of what goes: it becomes a note."
                .into(),
            schema: json!({"type": "object",
                           "properties": {"what": {"type": "array", "items": {"type": "string"}},
                                          "holds": {"type": "string"}},
                           "required": ["what"]}),
        }
    }

    fn effect(&self) -> Effect {
        Effect::Change
    }

    fn call(&self, args: Value, _: CancellationToken) -> BoxFuture<'_, Output> {
        agent::boxed(async move {
            let Args { what, holds } = agent::args(args)?;
            let text = self.forget(&what, &holds).map_err(Output::error)?;
            // Like a note, a forget needs no word beyond the reply's own.
            Ok(Output {
                settled: true,
                ..Output::ok(text)
            })
        })
    }
}

/// A note's number, from its line.
fn number(line: &str) -> Option<u64> {
    line.strip_prefix("- n")?.split(' ').next()?.parse().ok()
}

/// A note's line with its words struck by the forget `by`; its number, time, event, route and pin stay.
fn strike(line: &str, by: u64) -> String {
    let fields: Vec<&str> = line.split(" · ").collect();
    let kept = if fields.get(4) == Some(&"pin") { 5 } else { 4 };
    let kept = fields[..kept.min(fields.len())].join(" · ");
    format!("{kept} · forgotten (n{by})")
}

/// Leaves out of the memory files every line that cites what was forgotten, as the next dream would.
pub fn files(home: &Path, forgotten: &Forgotten) -> io::Result<()> {
    for (name, _) in tools::MIND {
        let text = match fs::read_to_string(home.join("mind").join(name)) {
            Err(e) if e.kind() == ErrorKind::NotFound => continue,
            read => read?,
        };
        let kept = forgotten.keep(&text);
        if kept != text {
            crate::dream::write(home, name, &kept)?;
        }
    }
    Ok(())
}

/// Leaves out of the journal's checkpoints every line that cites what was forgotten.
pub fn journal(home: &Path, forgotten: &Forgotten) -> io::Result<()> {
    let text = match fs::read(home.join("mind/journal.jsonl")) {
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(()),
        read => String::from_utf8_lossy(&read?).into_owned(),
    };
    let mut kept = String::new();
    for line in text.lines() {
        let Ok(mut entry) = serde_json::from_str::<Value>(line) else {
            kept += &format!("{line}\n");
            continue;
        };
        if let Some(said) = entry["text"].as_str() {
            entry["text"] = forgotten.keep(said).into();
        }
        kept += &format!("{entry}\n");
    }
    crate::dream::write(home, "journal.jsonl", &kept)
}
