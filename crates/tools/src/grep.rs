//! `grep`: lines matching a regular expression, in files under a path. It reaches the past in `log/` too, where
//! it reads what was said, the newest first.

use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::Arc;

use agent::{BoxFuture, Effect, Output, Tool};
use grep_matcher::Matcher;
use grep_regex::{RegexMatcher, RegexMatcherBuilder};
use grep_searcher::sinks::Lossy;
use grep_searcher::{BinaryDetection, SearcherBuilder};
use llm::{Message, Part, Role, ToolSpec};
use serde::Deserialize;
use serde_json::{Value, json};
use tokio_util::sync::CancellationToken;

use crate::Roots;
use crate::ls::{CUT, WALK_MAX};

/// Matching lines shown by default.
const LIMIT: usize = 100;
/// Characters shown of one line.
const LINE_MAX: usize = 500;
/// Bytes shown before a match that lies past where a line is cut.
const LEAD: usize = 100;
/// The most a search holds of one line, in bytes.
const HEAP: usize = 16 << 20;

/// Searches files under the read roots.
pub struct Grep {
    roots: Arc<Roots>,
}

impl Grep {
    /// The tool, over these roots.
    pub fn new(roots: Arc<Roots>) -> Self {
        Grep { roots }
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Args {
    pattern: String,
    path: Option<String>,
    glob: Option<String>,
    ignore_case: Option<bool>,
    limit: Option<usize>,
}

impl Tool for Grep {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "grep".into(),
            description: "Search file contents with a regular expression (Rust syntax: no look-around or \
                backreferences). Answers `path:line: text`, newest first, in any case unless `ignore_case` is \
                false. With no path it searches all you can read but the logs and the agents' work: \
                mind/journal.jsonl sums up past conversations, and log/ holds them word for word, each message \
                after who said it and when."
                .into(),
            schema: json!({
                "type": "object",
                "properties": {
                    "pattern": {"type": "string"},
                    "path": {"type": "string", "description": "A file or directory. Default: all you can read but log/ and the agents' work."},
                    "glob": {"type": "string", "description": "Only files matching this, such as `*.md`."},
                    "ignore_case": {"type": "boolean", "description": "Default: true."},
                    "limit": {"type": "integer", "minimum": 1, "description": "Most lines to return. Default: 100."},
                },
                "required": ["pattern"],
            }),
        }
    }

    fn effect(&self) -> Effect {
        Effect::Look
    }

    fn call(&self, args: Value, cancel: CancellationToken) -> BoxFuture<'_, Output> {
        agent::boxed(async move {
            let args: Args = agent::args(args)?;
            let real = args.path.as_deref().map(|path| self.roots.resolve(path));
            let from = self.roots.from(real.transpose().map_err(Output::error)?);
            let roots = self.roots.clone();
            tokio::task::spawn_blocking(move || grep(&roots, &from, &args, &cancel))
                .await
                .map_err(|e| Output::error(format!("grep failed: {e}")))
        })
    }
}

fn grep(roots: &Roots, from: &[PathBuf], args: &Args, cancel: &CancellationToken) -> Output {
    let ignore_case = args.ignore_case.unwrap_or(true);
    let mut builder = RegexMatcherBuilder::new();
    let matcher = match builder.case_insensitive(ignore_case).build(&args.pattern) {
        Ok(matcher) => matcher,
        Err(e) => return Output::error(format!("Invalid pattern: {e}")),
    };
    let every = RegexMatcher::new("").expect("an empty pattern builds");
    let glob = match args.glob.as_deref().map(globset::Glob::new).transpose() {
        Ok(glob) => glob.map(|g| g.compile_matcher()),
        Err(e) => return Output::error(format!("Invalid glob: {e}.")),
    };
    // No more than a result could ever show.
    let limit = args.limit.unwrap_or(LIMIT).clamp(1, 2000);
    // A file with a line longer than the heap allows is skipped, not held whole.
    let mut searcher = SearcherBuilder::new()
        .line_number(true)
        .binary_detection(BinaryDetection::quit(0))
        .heap_limit(Some(HEAP))
        .build();
    let (mut lines, mut untrusted) = (Vec::new(), false);
    let mut walk = roots.walk(from).filter_map(Result::ok);
    for entry in walk.by_ref().take(WALK_MAX) {
        if cancel.is_cancelled() {
            return Output::error("Cancelled.");
        }
        let (path, inside) = (entry.path(), Roots::beneath(entry.path(), from));
        let is_file = entry.file_type().is_some_and(|kind| kind.is_file());
        if !is_file || glob.as_ref().is_some_and(|g| !g.is_match(inside)) {
            continue;
        }
        // The log's own files hold records, read for what was said. A file grows at its end, so its last
        // matches are kept, the newest first.
        let records = path.parent() == Some(roots.home.join("log").as_path());
        let (shown, room) = (roots.display(path), limit + 1 - lines.len());
        let mut found = VecDeque::new();
        let sink = Lossy(|number, line| {
            let said = (!roots.veiled(path, line)).then(|| said(line, records));
            let Some((head, line)) = said.flatten() else {
                return Ok(true);
            };
            let Ok(Some(at)) = matcher.find(line.as_bytes()) else {
                return Ok(true);
            };
            // A match past where the line is cut is shown, with a little of what comes before it, after the
            // line's head, which says who said it and when.
            let past = (at.end() > LINE_MAX).then(|| at.start().saturating_sub(LEAD).max(head));
            let from = line.floor_char_boundary(past.unwrap_or(0));
            let gap = if from > 0 { "…" } else { "" };
            let head = if from > 0 { &line[..head] } else { "" };
            let words = agent::clip(&line[from..], LINE_MAX);
            found.push_back(format!("{shown}:{number}: {head}{gap}{words}"));
            if found.len() > room {
                found.pop_front();
            }
            Ok(true)
        });
        // An unreadable file is skipped, as ripgrep does, and so is one that changed as it was opened. A
        // record is matched as it is read, since JSON escapes what was said and its head is not in it.
        let lines_of = if records { &every } else { &matcher };
        let file = Roots::open(path);
        let _ = file.and_then(|file| searcher.search_file(lines_of, &file, sink));
        untrusted |= !found.is_empty() && roots.untrusted(path);
        lines.extend(found.into_iter().rev());
        if lines.len() > limit {
            break;
        }
    }
    if lines.is_empty() {
        let under = roots.under(from);
        let mut none = format!("No matches for {} under {under}.", args.pattern);
        if !ignore_case && args.pattern.chars().any(char::is_alphabetic) {
            none.push_str(" The search was case-sensitive; `ignore_case: true` matches any case.");
        }
        none.push_str(walk.next().map_or("", |_| CUT));
        return Output::ok(none);
    }
    if lines.len() > limit {
        lines.truncate(limit);
        let note = format!("[stopped at {limit} lines; narrow the pattern or the path]");
        lines.push(note);
    }
    Output::ok(lines.join("\n")).untrusted(untrusted)
}

/// A line as a search reads it, and the length of its head, which says who said it and when. A log record gives
/// its message's words, or itself where no message holds them; `None` if it repeats one, as the owner's input does,
/// or holds what a look gave back, which was read rather than said.
fn said(line: &str, records: bool) -> Option<(usize, String)> {
    let raw = Some((0, line.trim_end().to_owned()));
    if !records {
        return raw;
    }
    let record: Value = serde_json::from_str(line).ok()?;
    let message = match record["kind"].as_str()? {
        "input" if record["input"]["from"]["owner"] != true => return raw,
        "job" | "sent" => return raw,
        "message" => Message::deserialize(&record["message"]).ok()?,
        _ => return None,
    };
    let words = message.parts.iter().filter_map(|part| match part {
        Part::Text { text } => Some(text.replace('\n', " ")),
        _ => None,
    });
    let words = words.collect::<Vec<_>>().join(" ");
    // The owner's words and an agent's begin with the header that numbers them; the main agent's own are
    // given the time it said them.
    let at: jiff::Timestamp = record["ts"].as_str()?.parse().ok()?;
    let head = match message.role {
        Role::User => String::new(),
        Role::Assistant => format!("[you, {}] ", crate::fmt::time(at.try_into().ok()?)),
    };
    let header = words.starts_with("[#").then(|| words.find("] ")).flatten();
    let size = head.len() + header.map_or(0, |end| end + 2);
    (!words.is_empty()).then(|| (size, head + &words))
}
