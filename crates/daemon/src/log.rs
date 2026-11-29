//! `log/main.jsonl`: the main context's durable events, numbered, appended, replayed at boot.

use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, DirEntry, File, OpenOptions};
use std::io::{self, BufRead, BufReader, Seek, SeekFrom, Write};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use anyhow::{Context, Result};
use llm::{Message, Part, Usage};
use serde::{Deserialize, Serialize};

use crate::context;
use crate::frame::{Cause, Input};
use crate::lock;

/// One line of the log.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Record {
    /// Its number: monotonic, never reused.
    pub seq: u64,
    /// When it was written, in RFC 3339 (UTC).
    pub ts: String,
    /// What happened.
    #[serde(flatten)]
    pub entry: Entry,
}

/// What a record holds.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Entry {
    /// An input as it arrived. It joins the context through a `message` that lists it.
    Input {
        /// The channel it came from.
        channel: String,
        /// The input.
        input: Input,
        /// Said while incognito was on, so private wherever it joins. The hub sets it as it logs.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        private: bool,
    },
    /// A turn began; its `seq` is its id.
    Turn {
        /// What started it.
        cause: Cause,
        /// Its reply route.
        to: String,
        /// What it may not do, set when it starts.
        #[serde(flatten)]
        guards: Guards,
    },
    /// A message joined the context, with the inputs it carries.
    Message {
        /// The turn.
        turn: u64,
        /// The message, exactly as the model will see it.
        message: Message,
        /// The inputs it consumed.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        inputs: Vec<u64>,
        /// Written once its turn held words said while incognito, which no checkpoint, journal or dream sees.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        private: bool,
        /// Written once its turn read back untrusted words, from the logs or a workspace.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        tainted: bool,
    },
    /// A turn ended.
    Done {
        /// The turn.
        turn: u64,
        /// Why.
        reason: String,
        /// Everything the model said in it.
        text: String,
        /// Its tokens, summed over its calls.
        usage: Usage,
        /// Inputs it dropped unanswered, after a stop.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        dropped: Vec<u64>,
    },
    /// Text the main agent sent with `message` to a route, or to `*`, kept so that a channel that was
    /// offline gets it when it resumes.
    Sent {
        /// The turn that sent it.
        turn: u64,
        /// The route, or `*`.
        to: String,
        /// What it says.
        text: String,
    },
    /// A job fell due: its words, sent to its route as they are, or what the main agent is to do.
    Job {
        /// Its name.
        name: String,
        /// Its route, or `*`.
        to: String,
        /// Its words.
        text: String,
        /// Whether it wakes the main agent, which then takes it as a turn's cause.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        wake: bool,
    },
    /// The context up to `through` gave way to a checkpoint.
    Checkpoint {
        /// The first seq it replaced.
        from: u64,
        /// The last seq it replaced.
        through: u64,
        /// What came before, as the model summed it up, or a raw excerpt where it could not.
        summary: String,
        /// The notes not yet dreamt, copied as written.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        notes: Vec<String>,
    },
    /// The system prompt changed, after a dream or an edit of the mind files: what came before loses its
    /// reasoning, which a provider binds to the prompt that produced it.
    Prefix {
        /// The new prompt's hash.
        hash: u64,
    },
    /// The owner turned incognito on or off.
    Incognito {
        /// Whether it is on.
        on: bool,
    },
    /// A subagent changed state. What the main agent must hear of waits for a turn, as an input does.
    Agent {
        /// Its id, such as `a7`.
        id: String,
        /// Its title.
        title: String,
        /// The route of the turn that spawned it, which its events inherit.
        to: String,
        /// What happened.
        #[serde(flatten)]
        event: Event,
    },
    /// What a file of the log takes over from those before it, as its first record.
    Carried(Box<Carried>),
}

/// What a start needs of the files before a file of the log, so that it reads that file alone.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Carried {
    /// The main context they left.
    pub context: Replay,
    /// The agents they left.
    pub agents: Agents,
    /// The turns they began, by the hour: see [`hours`].
    #[serde(default)]
    pub hours: Vec<[u64; 3]>,
}

/// The turns `records` began, by the hour, after those their first record carries over: each hour's number
/// since 1970 that saw one, its last turn, and how many.
pub fn hours(records: impl IntoIterator<Item = Record>) -> Vec<[u64; 3]> {
    let mut hours: Vec<[u64; 3]> = Vec::new();
    for Record { seq, ts, entry } in records {
        let hour = ts.parse::<jiff::Timestamp>().map_or(0, |at| at.as_second()) as u64 / 3600;
        match (entry, hours.last_mut()) {
            (Entry::Carried(carried), _) => hours = carried.hours,
            (Entry::Turn { .. }, Some([at, last, n])) if *at == hour => (*last, *n) = (seq, *n + 1),
            (Entry::Turn { .. }, _) => hours.push([hour, seq, 1]),
            _ => {}
        }
    }
    hours
}

/// The subagents as the log left them.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Agents {
    /// The highest number given, which no agent gets again.
    pub next: u64,
    /// Spawns per profile.
    pub used: BTreeMap<String, usize>,
    /// Those a private turn spawned.
    pub private: BTreeSet<u64>,
    /// Those that have not ended, with their titles, routes and states: what a start closes.
    pub last: Vec<(u64, String, String, State)>,
}

impl Agents {
    /// The agents as `records` leave them.
    pub fn of(records: impl IntoIterator<Item = Record>) -> Agents {
        let mut agents = Agents::default();
        for record in records {
            match record.entry {
                Entry::Carried(carried) => agents = carried.agents,
                Entry::Agent {
                    id,
                    title,
                    to,
                    event,
                } => {
                    let n = crate::supervisor::number(&id).unwrap_or_default();
                    if let Event::Spawned { profile, private } = &event {
                        *agents.used.entry(profile.clone()).or_default() += 1;
                        agents.private.extend(private.then_some(n));
                    }
                    agents.next = agents.next.max(n);
                    agents.last.retain(|agent| agent.0 != n);
                    if !matches!(event.state(), State::Closed | State::Failed) {
                        agents.last.push((n, title, to, event.state()));
                    }
                }
                _ => {}
            }
        }
        agents
    }
}

/// What happened to a subagent.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "event", rename_all = "snake_case")]
pub enum Event {
    /// It was spawned.
    Spawned {
        /// Under this profile.
        profile: String,
        /// By a turn that held words said while incognito, so what it reports is private too.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        private: bool,
    },
    /// It asks something and waits for the answer.
    Asked {
        /// The question and how to answer it, as the main agent reads them.
        text: String,
        /// The question itself, sent to the owner instead, for a `quarantine` profile.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        owner: Option<String>,
    },
    /// Its turn ended.
    Ended {
        /// The agent's stop reason.
        stop: String,
        /// Its result, as the main agent reads it.
        text: String,
        /// The result itself, sent to the owner instead, for a `quarantine` profile.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        owner: Option<String>,
    },
    /// It was prompted again after its turn ended.
    Working,
    /// It has sent nothing for a while.
    Stalled,
    /// It stopped for good without finishing.
    Failed {
        /// Why.
        reason: String,
    },
    /// Its session was closed.
    Closed {
        /// Why.
        reason: String,
    },
}

impl Event {
    /// Whether the main agent must hear of it.
    pub fn wakes(&self) -> bool {
        matches!(
            self,
            Event::Asked { .. } | Event::Ended { .. } | Event::Stalled | Event::Failed { .. }
        )
    }

    /// A `quarantine` profile's question or result, sent to the owner instead.
    pub fn owner(&self) -> Option<&str> {
        match self {
            Event::Asked { owner, .. } | Event::Ended { owner, .. } => owner.as_deref(),
            _ => None,
        }
    }

    /// The state it leaves the agent in.
    pub fn state(&self) -> State {
        match self {
            Event::Spawned { .. } | Event::Working | Event::Stalled => State::Working,
            Event::Asked { .. } => State::InputRequired,
            Event::Ended { .. } => State::Idle,
            Event::Failed { .. } => State::Failed,
            Event::Closed { .. } => State::Closed,
        }
    }
}

/// Where a subagent is in its life: the state names of MCP Tasks and A2A.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum State {
    /// In a turn.
    Working,
    /// In a turn, waiting for an answer to its question.
    InputRequired,
    /// Between turns, its session open for a follow-up.
    Idle,
    /// Its session closed.
    Closed,
    /// Stopped without finishing.
    Failed,
}

impl State {
    /// Its name in frames and `ps`.
    pub fn name(self) -> &'static str {
        match self {
            State::Working => "working",
            State::InputRequired => "input_required",
            State::Idle => "idle",
            State::Closed => "closed",
            State::Failed => "failed",
        }
    }
}

/// How much a file of the log takes before a new one follows it, which bounds what a start reads.
pub const ROTATE: u64 = 4 << 20;

/// The log, open for appending.
pub struct Log {
    home: PathBuf,
    path: PathBuf,
    /// The file, the next seq, and the length of the record it began with if it carries others over.
    file: Mutex<(File, u64, u64)>,
}

impl Log {
    /// Opens the log for appending, after a new file follows it if it has taken its share. A torn last line,
    /// left by a crash mid-write, is cut off. Only the log's ends are read for it.
    pub fn start(home: &Path) -> Result<Log> {
        let path = home.join("log/main.jsonl");
        let mut records =
            Records::open(&path).with_context(|| format!("reading {}", path.display()))?;
        let carries = matches!(records.next().map(|r| r.entry), Some(Entry::Carried(_)));
        let carried = if carries { records.whole } else { 0 };
        let next = records.end().map_or(1, |r| r.seq + 1);
        // Only a torn last line is cut: after a failed read the start fails, and the log is left as it is.
        anyhow::ensure!(!records.failed, "cannot read {} to its end", path.display());
        let mut options = OpenOptions::new();
        let file = options.create(true).append(true).mode(0o600).open(&path);
        let file = file.and_then(|file| file.set_len(records.whole).map(|()| file));
        let file = file.with_context(|| format!("opening {}", path.display()))?;
        let file = Mutex::new((file, next, carried));
        let home = home.to_path_buf();
        let log = Log { home, path, file };
        log.rotate(ROTATE);
        Ok(log)
    }

    /// Follows the file with a new one once it has taken `limit` bytes past what it carried over. The new one
    /// begins with what a start needs of the records before it, which stay in this file under the number of
    /// its first. Appends wait meanwhile. A rotation that fails leaves the file as it was, for a slower start.
    pub fn rotate(&self, limit: u64) {
        if let Err(e) = self.turn_over(limit) {
            eprintln!("bot: rotating {}: {e}", self.path.display());
        }
    }

    fn turn_over(&self, limit: u64) -> io::Result<()> {
        let mut file = lock(&self.file);
        if file.0.metadata()?.len() <= file.2 + limit {
            return Ok(());
        }
        let open = || Records::open(&self.path);
        let first = open()?.next().map_or(0, |r| r.seq);
        let entry = Entry::Carried(Box::new(Carried {
            context: replay(open()?),
            agents: Agents::of(open()?),
            hours: hours(open()?),
        }));
        let line = line(&Record::new(file.1, entry))?;
        // Written whole beside the log first, so that a rotation cut short leaves the log as it was.
        let next = self.path.with_extension("next");
        let _ = fs::remove_file(&next);
        let mut new = OpenOptions::new();
        let mut new = new.append(true).create_new(true).mode(0o600).open(&next)?;
        new.write_all(&line)?;
        new.sync_all()?;
        let kept = self.path.with_file_name(format!("main.{first}.jsonl"));
        if let Err(e) = fs::hard_link(&self.path, &kept) {
            // A rotation cut short may have kept it already.
            let ino = |path: &Path| fs::metadata(path).map(|m| m.ino());
            if e.kind() != io::ErrorKind::AlreadyExists || ino(&self.path)? != ino(&kept)? {
                return Err(e);
            }
        }
        fs::rename(&next, &self.path)?;
        // Appends follow the name at once: a failed sync below must not leave them in the kept file.
        *file = (new, file.1 + 1, line.len() as u64);
        File::open(self.path.parent().unwrap_or(&self.home))?.sync_all()
    }

    /// The whole log, read as one file: those rotations kept, oldest first, then this one.
    pub fn all(&self) -> io::Result<Records> {
        // Listed and opened while no rotation renames them.
        let _file = lock(&self.file);
        let dir = self.path.parent().unwrap_or(&self.home);
        let number = |name: &str| {
            let digits = name.strip_prefix("main.")?.strip_suffix(".jsonl")?;
            digits.parse::<u64>().ok()
        };
        let named = |entry: DirEntry| Some((number(entry.file_name().to_str()?)?, entry.path()));
        let mut kept: Vec<_> = fs::read_dir(dir)?.flatten().filter_map(named).collect();
        kept.sort();
        let paths = kept.into_iter().map(|(_, path)| path);
        Records::chain(paths.chain([self.path.clone()]))
    }

    /// Opens the log and reads it whole, as a test or a one-off look may.
    pub fn open(home: &Path) -> Result<(Log, Vec<Record>)> {
        let log = Log::start(home)?;
        let records = log.records()?.collect();
        Ok((log, records))
    }

    /// The home it is kept in.
    pub fn home(&self) -> &Path {
        &self.home
    }

    /// Appends an entry and returns its record.
    pub fn append(&self, entry: Entry) -> io::Result<Record> {
        let mut file = lock(&self.file);
        let record = Record::new(file.1, entry);
        // A write cut short is cut off, so the next record begins a line of its own.
        let at = file.0.metadata()?.len();
        if let Err(e) = file.0.write_all(&line(&record)?) {
            let _ = file.0.set_len(at);
            return Err(e);
        }
        file.1 += 1;
        Ok(record)
    }

    /// The number of the last record, 0 for an empty log.
    pub fn last(&self) -> u64 {
        lock(&self.file).1 - 1
    }

    /// The records of its newest file, read again a line at a time.
    pub fn records(&self) -> io::Result<Records> {
        Records::open(&self.path)
    }
}

impl Record {
    /// Record `seq`, written now.
    fn new(seq: u64, entry: Entry) -> Record {
        let ts = format!("{:.0}", jiff::Timestamp::now());
        Record { seq, ts, entry }
    }
}

/// A record as a line of the log.
fn line(record: &Record) -> io::Result<Vec<u8>> {
    let mut line = serde_json::to_vec(record)?;
    line.push(b'\n');
    Ok(line)
}

/// A log's records, read a line at a time, so that no reader holds the log whole; its files are read as
/// one, and a byte's place is its place in them all. A last line without its newline is a write in progress
/// or a crash's leftover; lines that do not parse are reported and skipped.
#[derive(Default)]
pub struct Records {
    /// The files, oldest first, each with where it begins. The newest is open from the start, so a rotation
    /// that renames it is not seen; the others are never renamed, and each is open only while it is read, so a
    /// reader of years of log holds two files, not one for every 4 MiB.
    files: Vec<(PathBuf, u64, Option<BufReader<File>>)>,
    /// The file being read.
    at: usize,
    line: Vec<u8>,
    /// Where the whole lines read so far end.
    whole: u64,
    /// Whether a read failed: what lies past it is unknown, not torn.
    failed: bool,
}

/// How much of the log's end is read first for what lies there; four times more while that is too little.
pub const BACK: u64 = 256 * 1024;

/// What `read` finds when it reads `back` bytes back from where it looks: [`BACK`] first, then four times as far
/// each time it finds nothing. Each read finds what it looks for once it reaches the log's start.
pub(crate) fn widen<T>(read: impl FnMut(u64) -> Option<T>) -> T {
    let mut backs = std::iter::successors(Some(BACK), |back| back.checked_mul(4));
    backs.find_map(read).expect("a read reaches the start")
}

impl Records {
    /// The records in the file at `path`; none if there is no file.
    pub fn open(path: &Path) -> io::Result<Records> {
        Records::chain([path.to_path_buf()])
    }

    /// The records in the files at `paths`, read as one; a path with no file is passed over.
    fn chain(paths: impl IntoIterator<Item = PathBuf>) -> io::Result<Records> {
        let (mut records, mut begins) = (Records::default(), 0);
        for path in paths {
            let length = match fs::metadata(&path) {
                Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
                read => read?.len(),
            };
            records.files.push((path, begins, None));
            begins += length;
        }
        if let Some((path, _, file)) = records.files.last_mut() {
            *file = Some(BufReader::new(File::open(path)?));
        }
        Ok(records)
    }

    /// The files' length.
    fn length(&self) -> u64 {
        let last = self.files.last();
        let meta = last.and_then(|(_, _, file)| file.as_ref()?.get_ref().metadata().ok());
        last.map_or(0, |(_, begins, _)| *begins) + meta.map_or(0, |m| m.len())
    }

    /// Reads on from the first line that begins at byte `at` or after it.
    pub fn seek(&mut self, at: u64) {
        // The file that holds the byte: the last to begin at or before it.
        self.to(self.files.partition_point(|f| f.1 <= at).saturating_sub(1));
        let Some((_, begins, Some(file))) = self.files.get_mut(self.at) else {
            return;
        };
        // The line that holds the byte before `at` ends where the next begins.
        let at = at - *begins;
        let before = at.saturating_sub(1);
        self.line.clear();
        let moved = file.seek(SeekFrom::Start(before)).is_ok() && at > 0;
        let rest = moved.then(|| file.read_until(b'\n', &mut self.line).ok());
        self.whole = *begins + before + rest.flatten().unwrap_or(0) as u64;
    }

    /// Reads on in the file at `at`, opened if it is not; the one read before is let go, but the newest.
    fn to(&mut self, at: usize) {
        if self.at != at && self.at + 1 < self.files.len() {
            self.files[self.at].2 = None;
        }
        self.at = at;
        if let Some((path, _, file @ None)) = self.files.get_mut(at) {
            match File::open(&*path) {
                Ok(open) => *file = Some(BufReader::new(open)),
                Err(e) => eprintln!("bot: {}: {e}", path.display()),
            }
        }
    }

    /// Where the record numbered `seq`, or the first after it, begins in the file. Found by halving, since
    /// the numbers only rise: a reader of the log's end does not pass through the rest of it.
    pub fn place(&mut self, seq: u64) -> u64 {
        // Every record that begins before `low` is numbered under `seq`, and none from `high` on.
        let (mut low, mut high) = (0, self.length());
        while low < high {
            let middle = low + (high - low) / 2;
            self.seek(middle);
            match self.next() {
                Some(record) if record.seq < seq => low = self.whole,
                _ => high = middle,
            }
        }
        low
    }

    /// The last record, read from the file's end; after it `whole` is where the file's whole lines end.
    fn end(&mut self) -> Option<Record> {
        let length = self.length();
        widen(|back| {
            let from = length.saturating_sub(back);
            self.seek(from);
            let last = self.by_ref().last();
            (last.is_some() || from == 0).then_some(last)
        })
    }
}

impl Iterator for Records {
    type Item = Record;

    fn next(&mut self) -> Option<Record> {
        // A reader that has not sought begins at the first file, which is opened when it is read.
        self.to(self.at);
        loop {
            self.line.clear();
            let more = self.at + 1 < self.files.len();
            let (path, begins, file) = self.files.get_mut(self.at)?;
            // A file the owner deleted since it was listed reads as empty, and the reader goes on past it.
            let line = &mut self.line;
            let read = file.as_mut().map_or(Ok(0), |f| f.read_until(b'\n', line));
            if let Err(e) = &read {
                eprintln!("bot: {}: {e}", path.display());
                self.failed = true;
            }
            // A file read to its end goes on into the next, from its start.
            if matches!(read, Ok(0)) && more {
                self.to(self.at + 1);
                let file = self.files[self.at].2.as_mut();
                file.map_or(Ok(0), |f| f.seek(SeekFrom::Start(0))).ok()?;
                continue;
            }
            if read.is_err() || !self.line.ends_with(b"\n") {
                return None;
            }
            self.whole += self.line.len() as u64;
            match serde_json::from_slice(&self.line) {
                Ok(record) => return Some(record),
                Err(_) if self.line.len() == 1 => {}
                Err(e) => {
                    let at = self.whole - *begins - self.line.len() as u64;
                    eprintln!("bot: {} at byte {at}: skipped: {e}", path.display());
                }
            }
        }
    }
}

/// The main context as the log left it.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Replay {
    /// The context window: the last checkpoint, if any, then every message logged after what it replaced.
    pub history: Vec<Message>,
    /// Where each message of `history` came from.
    pub meta: Vec<Meta>,
    /// The last checkpoint's summary.
    pub summary: String,
    /// A turn that began and did not end.
    pub unfinished: Option<Unfinished>,
    /// Inputs no turn has taken yet, in arrival order.
    pub waiting: Vec<Record>,
    /// Whether incognito is on.
    pub incognito: bool,
    /// The hash of the system prompt the context was built under.
    pub prefix: Option<u64>,
}

/// Where a message of the context came from.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Meta {
    /// Its record's seq; a checkpoint's is the last it replaced.
    pub seq: u64,
    /// Its turn; 0 for a checkpoint.
    pub turn: u64,
    /// Whether it is private.
    pub private: bool,
}

/// What a turn may not do, set when it starts and kept in its record across a restart.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Guards {
    /// It carries untrusted words: it may not start an agent that acts outside, or message other routes.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub tainted: bool,
    /// An agent's event started it: until the owner speaks, it may not tell an agent anything or start one.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub by_agent: bool,
    /// Agents whose question, result or failure it holds: until the owner speaks, it may not answer them.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub agents: Vec<String>,
}

/// A turn that began and did not end.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Unfinished {
    /// Its id.
    pub turn: u64,
    /// Its route.
    pub to: String,
    /// Whether a message of it was logged. Until one is, the inputs it took still wait.
    pub begun: bool,
    /// What it may not do.
    pub guards: Guards,
    /// The event a note in it cites, as when it ran.
    pub cite: u64,
    /// Whether it holds words said while incognito.
    pub private: bool,
}

/// Rebuilds the main context from the records, keeping only what it needs of them.
pub fn replay(records: impl IntoIterator<Item = Record>) -> Replay {
    let mut replay = Replay::default();
    let (mut taken, mut owners) = (BTreeSet::new(), BTreeSet::new());
    let mut open = BTreeMap::new();
    for record in records {
        match record.entry {
            Entry::Turn { to, guards, .. } => {
                let unfinished = Unfinished {
                    turn: record.seq,
                    to,
                    guards,
                    ..Unfinished::default()
                };
                open.insert(record.seq, unfinished);
            }
            Entry::Message {
                turn,
                message,
                inputs,
                private,
                tainted,
            } => {
                if let Some(open) = open.get_mut(&turn) {
                    (open.begun, open.private) = (true, open.private || private);
                    open.guards.tainted |= tainted;
                    // The newest owner input, or else the newest event, as the running turn kept it.
                    for &seq in &inputs {
                        if owners.contains(&seq) || !owners.contains(&open.cite) {
                            open.cite = seq;
                        }
                    }
                }
                let seq = record.seq;
                replay.meta.push(Meta { seq, turn, private });
                replay.history.push(message);
                taken.extend(inputs);
            }
            Entry::Done { turn, dropped, .. } => {
                open.remove(&turn);
                taken.extend(dropped);
            }
            // What anyone but the owner said waits for no turn: the model is not shown it.
            Entry::Input { ref input, .. } if input.from.owner => {
                owners.insert(record.seq);
                replay.waiting.push(record);
            }
            Entry::Agent { ref event, .. } if event.wakes() => replay.waiting.push(record),
            Entry::Job { wake: true, .. } => replay.waiting.push(record),
            Entry::Checkpoint {
                through,
                summary,
                notes,
                ..
            } => {
                let replaced = replay.meta.iter().take_while(|m| m.seq <= through).count();
                swap(&mut replay.history, replaced, &summary, &notes);
                replay.meta.drain(..replaced);
                let (seq, turn, private) = (through, 0, false);
                replay.meta.insert(0, Meta { seq, turn, private });
                replay.summary = summary;
            }
            Entry::Prefix { hash } => {
                strip(&mut replay.history);
                replay.prefix = Some(hash);
            }
            Entry::Incognito { on } => replay.incognito = on,
            // What the files before it left, with the turn under way and what waits on it as they were.
            Entry::Carried(carried) => {
                replay = carried.context;
                open = BTreeMap::from_iter(replay.unfinished.take().map(|u| (u.turn, u)));
                let owner = |r: &&Record| matches!(r.entry, Entry::Input { .. });
                owners = replay.waiting.iter().filter(owner).map(|r| r.seq).collect();
            }
            Entry::Input { .. } | Entry::Agent { .. } | Entry::Sent { .. } | Entry::Job { .. } => {}
        }
    }
    replay.unfinished = open.into_values().next_back();
    replay.waiting.retain(|r| !taken.contains(&r.seq));
    replay
}

/// Puts a checkpoint in place of the first `replaced` messages of `history`. The rest lose their reasoning.
pub fn swap(history: &mut Vec<Message>, replaced: usize, summary: &str, notes: &[String]) {
    strip(&mut history[replaced..]);
    history.splice(..replaced, [context::checkpoint(summary, notes)]);
}

/// Drops the reasoning from `history`, which a provider binds to the prefix that produced it.
pub fn strip(history: &mut [Message]) {
    for message in history {
        let reasoning = |p: &Part| matches!(p, Part::Thinking { .. } | Part::Redacted { .. });
        message.parts.retain(|p| !reasoning(p));
    }
}
