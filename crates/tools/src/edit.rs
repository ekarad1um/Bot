//! `edit`: the dream's one tool, on staged copies of the mind files, with its rules checked here, in code.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use agent::{BoxFuture, Effect, Output, Tool};
use llm::ToolSpec;
use serde::Deserialize;
use serde_json::{Value, json};
use tokio_util::sync::CancellationToken;

/// The files the dream edits, each with its cap in bytes: about 2k, 2k and 4k tokens.
pub const MIND: [(&str, usize); 3] = [("SOUL.md", 8192), ("USER.md", 8192), ("MEMORY.md", 16384)];

/// What the dream may cite.
#[derive(Clone, Debug, Default)]
pub struct Evidence {
    /// Every note, by id, and whether it is pinned.
    pub notes: BTreeMap<u64, bool>,
    /// Every clean event, by seq, and whether the owner said it rather than a trusted agent.
    pub events: BTreeMap<u64, bool>,
}

/// The mind files as a dream has edited them so far, by name.
pub type Staged = Arc<Mutex<BTreeMap<String, String>>>;

/// Edits the staged mind files.
pub struct Edit {
    staged: Staged,
    evidence: Arc<Evidence>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Args {
    file: String,
    #[serde(default)]
    old: String,
    new: String,
    #[serde(default)]
    cites: Vec<String>,
}

/// A citation.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Ref {
    Note(u64),
    Event(u64),
}

impl Tool for Edit {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "edit".into(),
            description: "Edit SOUL.md, USER.md or MEMORY.md: `old`, which must appear exactly once, becomes \
                `new`; with `old` empty, `new` is added at the end. Each line `new` adds ends with its \
                evidence, such as `(n42)` or `(#1834, 2026-11-12)`. `cites` names the evidence for what the \
                edit removes, such as the note that corrects or forgets it."
                .into(),
            schema: json!({
                "type": "object",
                "properties": {
                    "file": {"type": "string", "enum": ["SOUL.md", "USER.md", "MEMORY.md"]},
                    "old": {"type": "string"},
                    "new": {"type": "string"},
                    "cites": {"type": "array", "items": {"type": "string"}},
                },
                "required": ["file", "new"],
            }),
        }
    }

    fn effect(&self) -> Effect {
        Effect::Change
    }

    fn call(&self, args: Value, _: CancellationToken) -> BoxFuture<'_, Output> {
        let output = match agent::args(args) {
            Ok(args) => self.apply(args).map_or_else(Output::error, Output::ok),
            Err(output) => output,
        };
        Box::pin(std::future::ready(output))
    }
}

impl Edit {
    /// The tool, on these files, citing this evidence.
    pub fn new(staged: Staged, evidence: Arc<Evidence>) -> Self {
        Edit { staged, evidence }
    }

    /// Checks an edit against the rules, then stages it.
    fn apply(&self, args: Args) -> Result<String, String> {
        let file = args.file.as_str();
        let cap = MIND.iter().find(|(name, _)| *name == file).map(|m| m.1);
        let cap = cap.ok_or_else(|| {
            format!("{file} is not a file you edit: choose SOUL.md, USER.md or MEMORY.md.")
        })?;
        let mut staged = self.staged.lock().expect("no panic holds it");
        let text = staged.get(file).cloned().unwrap_or_default();
        let after = match text.matches(args.old.as_str()).count() {
            _ if args.old.is_empty() => {
                let ended = text.is_empty() || text.ends_with('\n');
                let gap = if ended { "" } else { "\n" };
                Ok(format!("{text}{gap}{}\n", args.new.trim_end()))
            }
            1 => Ok(text.replacen(&args.old, &args.new, 1)),
            0 => Err(format!(
                "That text is not in {file}: copy it exactly, or leave `old` empty to add at the end."
            )),
            n => Err(format!(
                "That text is in {file} {n} times: give more of its lines."
            )),
        }?;
        let (was, is) = (lines(&args.old), lines(&args.new));
        // The evidence of each line it adds, and what it names for what it removes.
        let added = is.iter().filter(|line| !was.contains(line)).copied();
        let named: Vec<String> = args.cites.iter().map(|cite| format!("({cite})")).collect();
        let mut cited = Vec::new();
        for line in added.chain(named.iter().map(String::as_str)) {
            let refs = refs(line).ok_or_else(|| {
                format!("Each line ends with its evidence, such as (n42) or (#1834): `{line}`.")
            })?;
            cited.extend(refs);
        }
        for &cite in &cited {
            self.check(file, cite)?;
        }
        // The owner writes SOUL.md by hand too, and such a line cites no pin to keep it.
        if file == "SOUL.md" && args.cites.is_empty() && was.iter().any(|l| !is.contains(l)) {
            return Err("A line leaves SOUL.md only on an owner's note, named in `cites`.".into());
        }
        let freed: Vec<Ref> = named.iter().filter_map(|c| refs(c)).flatten().collect();
        let newer = |pin| freed.iter().any(|c| matches!(c, Ref::Note(n) if *n > pin));
        let pinned = |cite: Ref| match cite {
            Ref::Note(n) if self.evidence.notes.get(&n) == Some(&true) => Some(n),
            _ => None,
        };
        let dropped = was.iter().filter(|line| !is.contains(line));
        let dropped = dropped.flat_map(|line| refs(line).unwrap_or_default());
        for pin in dropped.filter_map(pinned) {
            // The pin itself counts only on a line the edit adds, which keeps what it pinned; a newer note
            // releases it only from `cites`, or making room could put any new fact in a pin's place.
            let kept =
                |l: &&str| !was.contains(l) && refs(l).is_some_and(|r| r.contains(&Ref::Note(pin)));
            if !is.iter().any(kept) && !newer(pin) {
                return Err(format!(
                    "That drops a line pinned by n{pin}; only a newer note in `cites` releases it."
                ));
            }
        }
        if after.len() > cap && after.len() > text.len() {
            let over = after.len() - cap;
            return Err(format!(
                "{file} would be {over} bytes over its cap of {cap}: free that much in the same edit, by \
                 putting the new lines in place of ones that matter less, or by merging lines."
            ));
        }
        staged.insert(args.file.clone(), after);
        Ok(format!("Edited {file}."))
    }

    /// Whether `file` may cite this: clean evidence only, the owner's for USER.md, and notes for SOUL.md.
    fn check(&self, file: &str, cite: Ref) -> Result<(), String> {
        let owners = match cite {
            Ref::Note(n) if self.evidence.notes.contains_key(&n) => true,
            Ref::Note(n) => return Err(format!("n{n} is forgotten or not in the notebook.")),
            Ref::Event(seq) => *self.evidence.events.get(&seq).ok_or_else(|| {
                format!(
                    "#{seq} cannot be cited: cite a note, the owner's words or a trusted agent's result, none \
                     of them said while incognito."
                )
            })?,
        };
        match (file, cite) {
            ("SOUL.md", Ref::Event(seq)) => Err(format!(
                "SOUL.md changes only on the owner's notes, and #{seq} is not one."
            )),
            ("USER.md", Ref::Event(seq)) if !owners => Err(format!(
                "USER.md cites only the owner, and #{seq} is an agent's result: file it in MEMORY.md."
            )),
            _ => Ok(()),
        }
    }
}

/// The lines of `text` that are not blank. A heading is one too: one the files did not have needs evidence
/// like any line, or any words could be filed as a title, in SOUL.md as well.
fn lines(text: &str) -> Vec<&str> {
    let lines = text.lines().map(str::trim);
    lines.filter(|l| !l.is_empty()).collect()
}

/// The citations a line ends with, as in `(n42, #1834, 2026-11-12)`; `None` if it ends with none.
fn refs(line: &str) -> Option<Vec<Ref>> {
    let inner = line.trim_end().strip_suffix(')')?;
    let inner = &inner[inner.rfind('(')? + 1..];
    let mut found = Vec::new();
    let tokens = inner.split(|c: char| c == ',' || c == ';' || c.is_whitespace());
    for token in tokens.filter(|t| !t.is_empty()) {
        let number = || token[1..].parse().ok();
        match token.as_bytes()[0] {
            b'n' => found.push(Ref::Note(number()?)),
            b'#' => found.push(Ref::Event(number()?)),
            _ if jiff::civil::Date::strptime("%Y-%m-%d", token).is_ok() => {}
            _ => return None,
        }
    }
    (!found.is_empty()).then_some(found)
}
