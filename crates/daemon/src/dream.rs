//! The dream: the notes and checkpoints since its cursor, filed into the mind files by the `dream` slot with
//! `edit`, a batch at a time, under guards kept in code.

use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, File};
use std::io::{self, BufRead, BufReader};
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use agent::{Agent, Io, Progress, Reason};
use llm::{Message, Part};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use tokio::sync::mpsc;
use tools::{Edit, Evidence, MIND};

use crate::context::local;
use crate::forget::Forgotten;
use crate::log::{Entry, Event, Records};

/// What the dream is told to do, as its system prompt.
pub const ASK: &str = include_str!("../prompts/dream.md");
/// A batch's size, in tokens, at four bytes each.
const BATCH: usize = 8000 * 4;
/// The bytes of each cited event shown.
const EVENT: usize = 2000;
/// Failures after which a batch is skipped.
const FAILS: u32 = 3;
/// The batches `/dream-log` shows.
const LOGGED: usize = 5;
/// The runs `changes.jsonl` keeps, and so how far back `/dream-undo` reaches.
const RUNS: usize = 20;

/// How far the dream has got: the notes through `note` and the checkpoints through `seq`, and how often the
/// batch after them failed.
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Cursor {
    /// The last note dreamt.
    pub note: u64,
    /// The last seq a dreamt checkpoint covered.
    pub seq: u64,
    /// The failures of the next batch.
    #[serde(default)]
    pub fails: u32,
}

/// The cursor in `mind/dream.cursor`; none yet is the start.
pub fn cursor(home: &Path) -> Cursor {
    let text = fs::read_to_string(home.join("mind/dream.cursor")).unwrap_or_default();
    serde_json::from_str(&text).unwrap_or_default()
}

/// The notes the dream has not filed yet, as written.
pub fn waiting(home: &Path) -> io::Result<Vec<String>> {
    let dreamt = cursor(home).note;
    let notes = tools::notes(&home.join(tools::NOTEBOOK))?;
    let waiting = notes.into_iter().filter(|(id, _)| *id > dreamt);
    Ok(waiting.map(|(_, line)| line).collect())
}

/// A journal line, as the checkpoint writes it.
#[derive(Deserialize)]
struct Journaled {
    seq_to: u64,
    ts: String,
    text: String,
}

/// A note or a checkpoint since the cursor: the seq it is at, its note's id (0 for a checkpoint), and its
/// text.
#[derive(Debug)]
struct Item {
    at: u64,
    note: u64,
    text: String,
}

/// Dreams over what is new since the cursor, a batch at a time, and says what it did. `records` reads the
/// log afresh. `citable` tells whether a profile's results may be cited: it reads no untrusted input, and
/// keeps nothing from the main agent. A failed batch stops the run, and one that failed 3 times is skipped.
pub async fn run(
    dreamer: &Agent,
    home: &Path,
    records: impl Fn() -> Records + Send + 'static,
    citable: impl Fn(&str) -> bool + Send + 'static,
) -> String {
    let (mut cursor, forgotten) = (cursor(home), Forgotten::of(home));
    let notes = tools::notes(&home.join(tools::NOTEBOOK)).unwrap_or_default();
    let items = items(home, &notes, cursor, &forgotten);
    if items.is_empty() {
        return "Nothing new to dream over.".into();
    }
    let cited = items.iter().flat_map(|i| numbers(&i.text)).collect();
    let read = move || events((records(), records()), citable, &cited);
    let (mut events, mut texts) = tokio::task::spawn_blocking(read).await.unwrap_or_default();
    // Nothing a forget named can be cited again.
    events.retain(|seq, _| !forgotten.events.contains(seq));
    texts.retain(|seq, _| !forgotten.events.contains(seq));
    let notes = notes.iter().filter(|(n, _)| !forgotten.notes.contains(n));
    let notes = notes.map(|(n, l)| (*n, l.contains(" · pin · "))).collect();
    let evidence = Evidence { notes, events };
    // A run is named by when it began, to the nanosecond, so two never share a name.
    let (evidence, run) = (Arc::new(evidence), jiff::Timestamp::now().to_string());
    let mut said = Vec::new();
    for batch in batches(items) {
        let dreamt = dream(dreamer, home, &batch, &evidence, &texts, &run).await;
        if let Err(why) = &dreamt {
            eprintln!("bot: the dream: {why}");
            cursor.fails += 1;
        }
        // A batch is behind the cursor once dreamt, or once it has failed too often.
        let past = dreamt.is_ok() || cursor.fails >= FAILS;
        if past {
            cursor.note = batch.iter().map(|i| i.note).fold(cursor.note, u64::max);
            let checkpoints = batch.iter().filter(|i| i.note == 0).map(|i| i.at);
            cursor.seq = checkpoints.fold(cursor.seq, u64::max);
            cursor.fails = 0;
        }
        if let Err(e) = write(home, "dream.cursor", &json!(cursor).to_string()) {
            eprintln!("bot: mind/dream.cursor: {e}");
        }
        let skipped = past && dreamt.is_err();
        let report = match dreamt {
            Ok(text) => text,
            Err(why) if past => format!("A batch failed {FAILS} times and is skipped: {why}."),
            Err(why) => format!("A batch could not be dreamt, and will be tried again: {why}."),
        };
        // What a skipped batch held is never filed, so the record that `/dream-log` shows keeps it.
        if skipped && let Err(e) = record(home, &run, Map::new(), &report) {
            eprintln!("bot: mind/changes.jsonl: {e}");
        }
        said.push(report);
        if !past {
            break;
        }
    }
    said.join("\n")
}

/// A line of `changes.jsonl`: a batch the dream filed, or the undoing of a run.
#[derive(Deserialize)]
struct Change {
    #[serde(default)]
    run: String,
    ts: String,
    #[serde(default)]
    files: BTreeMap<String, Files>,
    #[serde(default)]
    report: String,
    undo: Option<String>,
}

/// A file as a batch found it and left it.
#[derive(Deserialize)]
struct Files {
    before: String,
    after: String,
}

/// The lines of `changes.jsonl`, and the runs undone.
fn changes(home: &Path) -> (Vec<Change>, BTreeSet<String>) {
    // A character a crash cut in two is read as `�`, and the lines around it still are.
    let bytes = fs::read(home.join("mind/changes.jsonl")).unwrap_or_default();
    let text = String::from_utf8_lossy(&bytes);
    let all = text.lines().filter_map(|l| serde_json::from_str(l).ok());
    let (undos, batches): (Vec<_>, _) = all.partition(|c: &Change| c.undo.is_some());
    (batches, undos.into_iter().filter_map(|c| c.undo).collect())
}

/// `/dream-log`: the newest batches the dream filed, each with its report and the lines it removed and added.
pub fn log(home: &Path) -> String {
    let (batches, undone) = changes(home);
    let mut said = Vec::new();
    for batch in batches.iter().rev().take(LOGGED) {
        let was_undone = undone.contains(&batch.run);
        let mark = if was_undone { " (undone)" } else { "" };
        let mut text = format!("{}{mark}: {}", local(&batch.ts), batch.report);
        for (name, f) in &batch.files {
            let gone = lacks(&f.before, &f.after).map(|l| format!("\n- {l}"));
            let new = lacks(&f.after, &f.before).map(|l| format!("\n+ {l}"));
            text += &format!("\n{name}{}", gone.chain(new).collect::<String>());
        }
        said.push(text);
    }
    match said.is_empty() {
        true => "The dream has filed nothing yet.".into(),
        false => said.join("\n\n"),
    }
}

/// `/dream-undo`: puts the files back as they were before the newest run not yet undone, unless one changed
/// since, so an owner's edit is never lost.
pub fn undo(home: &Path) -> String {
    let (batches, undone) = changes(home);
    // A batch that changed nothing, as one skipped, has nothing to put back.
    let undoable = |b: &&Change| !undone.contains(&b.run) && !b.files.is_empty();
    let Some(Change { run, .. }) = batches.iter().rfind(undoable) else {
        return "There is no dream to undo.".into();
    };
    // Each file as the run's first batch found it and its last left it.
    let mut files: BTreeMap<&str, (&str, &str)> = BTreeMap::new();
    for batch in batches.iter().filter(|b| &b.run == run) {
        for (name, f) in &batch.files {
            files.entry(name).or_insert((&f.before, &f.after)).1 = &f.after;
        }
    }
    let disk = mind(home).unwrap_or_default();
    for (name, (_, after)) in &files {
        if disk.get(*name).is_none_or(|text| text != after) {
            return format!(
                "{name} changed since that dream, so undoing it would lose the change: edit it by hand instead."
            );
        }
    }
    for (name, (before, _)) in &files {
        if let Err(e) = write(home, name, before) {
            return format!("Cannot put back mind/{name}: {e}.");
        }
    }
    if let Err(e) = append(home, "changes.jsonl", json!({"undo": run})) {
        eprintln!("bot: mind/changes.jsonl: {e}");
    }
    let names = files.keys().copied().collect::<Vec<_>>().join(" and ");
    format!("Undid the dream of {}, in {names}.", local(run))
}

/// Leaves `changes.jsonl` its newest [`RUNS`] runs, each whole: every batch adds whole copies of the files it
/// changed, and `/dream-log` and `/dream-undo` read it whole. Called between dreams, where no command runs.
pub fn trim(home: &Path) {
    let text = fs::read(home.join("mind/changes.jsonl")).unwrap_or_default();
    let text = String::from_utf8_lossy(&text);
    // Where each run begins; an undo has none of its own.
    let (mut starts, mut at): (Vec<(usize, String)>, usize) = (Vec::new(), 0);
    for line in text.split_inclusive('\n') {
        let run = serde_json::from_str(line).map_or(String::new(), |c: Change| c.run);
        if !run.is_empty() && starts.last().is_none_or(|s| s.1 != run) {
            starts.push((at, run));
        }
        at += line.len();
    }
    if let Some(n) = starts.len().checked_sub(RUNS).filter(|&n| n > 0)
        && let Err(e) = write(home, "changes.jsonl", &text[starts[n].0..])
    {
        eprintln!("bot: mind/changes.jsonl: {e}");
    }
}

/// The notes and checkpoints since the cursor, in the order they happened.
fn items(home: &Path, notes: &[(u64, String)], cursor: Cursor, forgotten: &Forgotten) -> Vec<Item> {
    // Never a note before one written earlier, though it cite an older event: the cursor is the newest note
    // dreamt, so a run that stops after it would pass over one placed behind.
    let (mut items, mut last) = (Vec::new(), 0);
    for (id, line) in notes.iter().filter(|(id, _)| *id > cursor.note) {
        let event = line.split(" · ").nth(2);
        let at = event.and_then(|f| f.strip_prefix('#')?.parse::<u64>().ok());
        last = at.unwrap_or_default().max(last);
        let (at, note, text) = (last, *id, line.clone());
        items.push(Item { at, note, text });
    }
    // A line at a time, so a long journal is never held whole; a character a crash cut in two reads as `�`.
    let journal =
        File::open(home.join("mind/journal.jsonl")).map(|f| BufReader::new(f).split(b'\n'));
    let lines = journal.into_iter().flatten().map_while(Result::ok);
    let entries = lines.filter_map(|l| serde_json::from_str(&String::from_utf8_lossy(&l)).ok());
    // A checkpoint that added nothing to the summary before it has nothing to file.
    let entries = entries.filter(|j: &Journaled| !j.text.trim().is_empty());
    for j in entries.filter(|j: &Journaled| j.seq_to > cursor.seq) {
        let (when, said) = (local(&j.ts), forgotten.keep(&j.text));
        let text = format!("[checkpoint of {when}]\n{said}");
        let (at, note) = (j.seq_to, 0);
        items.push(Item { at, note, text });
    }
    items.sort_by_key(|i| i.at);
    items
}

/// Items in batches of at most [`BATCH`] bytes, kept whole: one larger goes alone.
fn batches(items: Vec<Item>) -> Vec<Vec<Item>> {
    let size = |batch: &[Item]| batch.iter().map(|i| i.text.len()).sum::<usize>();
    let mut batches: Vec<Vec<Item>> = Vec::new();
    for item in items {
        match batches.last_mut() {
            Some(last) if size(last) + item.text.len() <= BATCH => last.push(item),
            _ => batches.push(vec![item]),
        }
    }
    batches
}

/// The clean events, each with whether the owner said it, and the message that carries each `cited` one, as
/// the main agent read it: from two readings of the log, keeping no more. An event is clean when the owner
/// said it, or a citable profile's agent reported it, and no private message carries it.
fn events(
    (first, second): (Records, Records),
    citable: impl Fn(&str) -> bool,
    cited: &BTreeSet<u64>,
) -> (BTreeMap<u64, bool>, BTreeMap<u64, Message>) {
    let (mut profiles, mut kinds) = (BTreeMap::new(), BTreeMap::new());
    for record in first {
        match record.entry {
            Entry::Input { input, .. } if input.from.owner => {
                kinds.insert(record.seq, true);
            }
            Entry::Agent { id, event, .. } => match event {
                Event::Spawned { profile, .. } => {
                    profiles.insert(id, profile);
                }
                Event::Ended { .. } if profiles.get(&id).is_some_and(|p| citable(p)) => {
                    kinds.insert(record.seq, false);
                }
                _ => {}
            },
            _ => {}
        }
    }
    let (mut events, mut texts) = (BTreeMap::new(), BTreeMap::new());
    for record in second {
        let Entry::Message {
            message,
            inputs,
            private: false,
            ..
        } = record.entry
        else {
            continue;
        };
        for seq in inputs {
            if let Some(&owner) = kinds.get(&seq) {
                events.insert(seq, owner);
                if cited.contains(&seq) {
                    texts.insert(seq, message.clone());
                }
            }
        }
    }
    (events, texts)
}

/// The events a text cites, by their `#` numbers.
fn numbers(text: &str) -> impl Iterator<Item = u64> + '_ {
    let numbers = text.split('#').skip(1);
    numbers.filter_map(|n| n.split(|c: char| !c.is_ascii_digit()).next()?.parse().ok())
}

/// Dreams over one batch, and keeps what it filed if the guards pass: the run's own report.
async fn dream(
    dreamer: &Agent,
    home: &Path,
    batch: &[Item],
    evidence: &Arc<Evidence>,
    texts: &BTreeMap<u64, Message>,
    run: &str,
) -> Result<String, String> {
    let before = mind(home)?;
    // The lines that cite what a forget named leave the files with this batch.
    let (forgotten, mut clean) = (Forgotten::of(home), before.clone());
    clean.values_mut().for_each(|t| *t = forgotten.keep(t));
    // So does what one named since the run began: a note shows as the notebook now has it, struck or not, and
    // an event it named, or a summary's line citing one, goes.
    let notes = tools::notes(&home.join(tools::NOTEBOOK)).unwrap_or_default();
    let notes: BTreeMap<u64, String> = notes.into_iter().collect();
    let kept = |i: &Item| {
        let text = match i.note {
            0 => forgotten.keep(&i.text),
            n => notes.get(&n).cloned().unwrap_or_else(|| i.text.clone()),
        };
        Item { text, ..*i }
    };
    let batch: Vec<Item> = batch.iter().map(kept).collect();
    let mut texts = texts.clone();
    texts.retain(|seq, _| !forgotten.events.contains(seq));
    let staged = Arc::new(Mutex::new(clean.clone()));
    let mut agent = dreamer.clone();
    agent.tools = vec![Arc::new(Edit::new(staged.clone(), evidence.clone()))];
    let asked = prompt(&clean, &batch, &texts, &evidence.notes);
    let mut history = vec![agent::said(&asked)];
    let mut said = vec![answer(&agent, &mut history).await?];
    // A pin or what holds after a forget, with no line citing it, is named to it once: code sees what a
    // report may only claim.
    let left = |files: &_| unfiled(&Forgotten::of(home), &batch, files);
    let missing = left(&staged.lock().expect("no panic holds it"));
    if !missing.is_empty() {
        history.push(agent::said(&format!(
            "Cite each in the files, on the line that holds it or a new one: {missing}."
        )));
        said.push(answer(&agent, &mut history).await?);
    }
    let mut after = staged.lock().expect("no panic holds it").clone();
    // A forget made while it ran leaves what it files too.
    let forgotten = Forgotten::of(home);
    after.values_mut().for_each(|t| *t = forgotten.keep(t));
    let changed = MIND.iter().map(|m| m.0).filter(|n| before[*n] != after[*n]);
    let changed: Vec<&str> = changed.collect();
    if let Some(name) = changed.iter().find(|n| shrinks(&clean[**n], &after[**n])) {
        return Err(format!("it would drop more than a quarter of {name}"));
    }
    if mind(home)? != before {
        return Err("the owner changed the files meanwhile".into());
    }
    let mut files = Map::new();
    for name in changed {
        write(home, name, &after[name]).map_err(|e| format!("mind/{name}: {e}"))?;
        let change = json!({"before": before[name], "after": after[name]});
        files.insert(name.into(), change);
    }
    let missing = left(&after);
    said.extend((!missing.is_empty()).then(|| format!("Not filed: {missing}.")));
    let report = said.join("\n");
    record(home, run, files, &report).map_err(|e| format!("mind/changes.jsonl: {e}"))?;
    Ok(report)
}

/// One turn of the dream over `history`: what it answered, or why it failed.
async fn answer(agent: &Agent, history: &mut Vec<Message>) -> Result<String, String> {
    let ((_steers, mut steer), (_controls, mut control)) = (mpsc::channel(1), mpsc::channel(1));
    let mut progress = |_: Progress| {};
    let io = Io {
        steer: &mut steer,
        control: &mut control,
        progress: &mut progress,
    };
    let ended = agent.turn(history, io).await;
    match ended.reason {
        Reason::Completed => Ok(ended.text.trim().to_owned()),
        Reason::Error(e) | Reason::Full(e) => Err(format!("the model failed: {e}")),
        Reason::Cut => Err("its reply was cut off at the length limit".into()),
        _ => Err("it ran out of steps".into()),
    }
}

/// The batch's new notes that must have a line, a pinned one or one at a forget's event, which says what
/// holds instead, but that no line of `files` cites: "n3, n7". A note that removes a line cites it in the
/// edit alone.
fn unfiled(forgotten: &Forgotten, batch: &[Item], files: &BTreeMap<String, String>) -> String {
    let word = |c: char| !c.is_ascii_alphanumeric();
    let cited: BTreeSet<&str> = files.values().flat_map(|t| t.split(word)).collect();
    let holds = |i: &Item| numbers(&i.text).any(|seq| forgotten.events.contains(&seq));
    let new = |i: &Item| i.note > 0 && !forgotten.notes.contains(&i.note);
    let must = |i: &&Item| new(i) && (i.text.contains(" · pin · ") || holds(i));
    let ids = batch.iter().filter(must).map(|i| format!("n{}", i.note));
    let left: Vec<String> = ids.filter(|n| !cited.contains(n.as_str())).collect();
    left.join(", ")
}

/// Adds a batch to the dream's record: each file it changed, as it found and left it, and its report.
fn record(home: &Path, run: &str, files: Map<String, Value>, report: &str) -> io::Result<()> {
    let line = json!({"run": run, "files": files, "report": report});
    append(home, "changes.jsonl", line)
}

/// The mind files as they are on disk; one the owner removed is empty.
pub(crate) fn mind(home: &Path) -> Result<BTreeMap<String, String>, String> {
    let read = |name: &str| match fs::read_to_string(home.join("mind").join(name)) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(String::new()),
        read => read,
    };
    let files = MIND.map(|(name, _)| Ok((name.to_owned(), read(name)?)));
    let files: io::Result<_> = files.into_iter().collect();
    files.map_err(|e| format!("reading the mind files: {e}"))
}

/// What the dream reads: the date, the files and their lines whose `until` has passed but for pinned ones,
/// which stay, the batch, and the events it cites, each checked first.
fn prompt(
    files: &BTreeMap<String, String>,
    batch: &[Item],
    texts: &BTreeMap<u64, Message>,
    notes: &BTreeMap<u64, bool>,
) -> String {
    let now = jiff::ZonedDateTime::now();
    let mut text = format!("Today is {}.\n", now.strftime("%a %Y-%m-%d"));
    for (name, cap) in MIND {
        let (file, bytes) = (files[name].trim_end(), files[name].len());
        text +=
            &format!("\n<file name=\"{name}\" bytes=\"{bytes}\" cap=\"{cap}\">\n{file}\n</file>\n");
    }
    text += "\n<ended>\n";
    let pin = |(n, pinned): (&u64, &bool)| pinned.then(|| format!("n{n}"));
    let pins: BTreeSet<String> = notes.iter().filter_map(pin).collect();
    let word = |c: char| !c.is_ascii_alphanumeric();
    let pinned = |line: &str| line.split(word).any(|w| pins.contains(w));
    let ended = |line: &&str| until(line).is_some_and(|date| date < now.date()) && !pinned(line);
    for line in MIND.iter().flat_map(|m| files[m.0].lines()).filter(ended) {
        text += &format!("{line}\n");
    }
    text += "</ended>\n\n<new>\n";
    let mut cited = BTreeSet::new();
    for item in batch {
        text += &format!("{}\n", item.text);
        cited.extend(numbers(&item.text));
    }
    text += "</new>\n\n<events>\n";
    for seq in cited {
        match texts.get(&seq) {
            Some(message) => text += &format!("{}\n\n", agent::truncate(&said(message), EVENT)),
            None => text += &format!("#{seq}: not citable.\n\n"),
        }
    }
    text + "</events>"
}

/// The date a line holds until, as in "In Osaka until 2026-12-11. (n3)".
fn until(line: &str) -> Option<jiff::civil::Date> {
    let (_, rest) = line.rsplit_once("until ")?;
    rest.get(..10)?.parse().ok()
}

/// Whether going from `before` to `after` drops more than a quarter of a file's lines; up to two may go, and
/// those whose `until` has passed, which the dream is told to remove.
fn shrinks(before: &str, after: &str) -> bool {
    let lines = before.lines().filter(|l| !l.trim().is_empty()).count();
    let today = jiff::ZonedDateTime::now().date();
    let ended = |line: &&str| until(line).is_some_and(|date| date < today);
    let dropped = lacks(before, after).filter(|l| !ended(l)).count();
    dropped > 2 && dropped * 4 > lines
}

/// The lines of `from` that `to` lacks, blank ones aside.
pub(crate) fn lacks<'a>(from: &'a str, to: &str) -> impl Iterator<Item = &'a str> {
    let lines = from.lines().filter(|l| !l.trim().is_empty());
    lines.filter(move |l| !to.lines().any(|t| t == *l))
}

/// The text of a message, without tool results.
fn said(message: &Message) -> String {
    let texts = message.parts.iter().filter_map(|p| match p {
        Part::Text { text } => Some(text.as_str()),
        _ => None,
    });
    texts.collect::<Vec<_>>().join("\n")
}

/// Writes a file of `mind/` whole: beside it first, under a name no other writer takes, as the dream's and the
/// main loop's may meet.
pub(crate) fn write(home: &Path, name: &str, text: &str) -> io::Result<()> {
    static N: AtomicU64 = AtomicU64::new(0);
    let temp = format!(".{name}.{}.dream", N.fetch_add(1, Ordering::Relaxed));
    let dir = home.join("mind");
    crate::replace(&dir.join(temp), &dir.join(name), text)
}

/// Appends a line to a file of `mind/`, stamped with the time, on a line of its own after one a crash cut
/// short.
pub(crate) fn append(home: &Path, name: &str, mut line: Value) -> io::Result<()> {
    line["ts"] = format!("{:.0}", jiff::Timestamp::now()).into();
    tools::append_line(&home.join("mind").join(name), &line.to_string())
}
