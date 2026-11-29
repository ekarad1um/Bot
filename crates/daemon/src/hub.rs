//! The hub: channels connect over WebSocket, prove who they are with a token, and get their frames.

use std::collections::{BTreeMap, HashMap, VecDeque};
use std::io;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use axum::Router;
use axum::extract::ws::{Message as Ws, Utf8Bytes, WebSocket, WebSocketUpgrade};
use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode, Uri, header};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use llm::{Outcome, Part, Role};
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

use crate::context::channel_of;
use crate::frame::{ClientFrame, HubFrame, Input, Medium, Phase, Shown, WirePart, Work};
use crate::log::{Entry, Event, Log, Record, Records, widen};
use crate::mark::Marks;
use crate::{lock, media};

/// Frames queued for one connection; a client that falls further behind is dropped and resumes.
const BEHIND: usize = 1024;
/// How long an input id is remembered, so a retried input is answered once.
const REPEAT: Duration = Duration::from_secs(600);
/// How many of the log's last records a start reads for the inputs of [`REPEAT`]: far more than it writes.
const RECENT: u64 = 10_000;
/// Inputs that may wait for the main loop, and what a channel reads when it is full.
const INBOX: usize = 256;
const BUSY: &str = "too many inputs are waiting; try again shortly";
/// Durable frames kept for channels that resume; a resume from further back reads the log.
const RING: usize = 1024;
/// How long a browser may keep a photo or a built file of the WebUI: its name is its content, so it never
/// changes.
const KEPT: &str = "private, immutable, max-age=31536000";
/// Characters of a call's arguments, and of its result, that a `step` shows.
const BRIEF: usize = 400;
/// What an apply over a version that is not the file's is told.
const STALE: &str = "config.toml changed since it was read: read it again";
/// The most frames one `/history` page holds, and the default.
const PAGE: (u64, u64) = (500, 100);
/// How long a browser's pass lasts, in seconds.
const PASS_AGE: i64 = 30 * 24 * 3600;
/// What the WebUI's page may load: the hub's own files, and a photo also from the page's own memory, where
/// the composer shows it. No inline script or style runs, so no marked-up text brings one.
#[cfg(feature = "webui")]
const POLICY: &str = "default-src 'self'; img-src 'self' blob: data:; frame-ancestors 'none'; \
    base-uri 'none'; form-action 'none'";

/// The WebUI's build, as build.rs lists it: each file's path, media type and bytes.
#[cfg(feature = "webui")]
static DIST: &[(&str, &str, &[u8])] = include!(concat!(env!("OUT_DIR"), "/webui.rs"));

/// Who gets a frame.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum To {
    /// The channel of a route, and every observer.
    Route(String),
    /// Observers only.
    Observers,
    /// One channel only.
    Channel(String),
    /// Every channel: a broadcast.
    All,
}

impl To {
    /// Whether a connection of `channel` gets it.
    fn reaches(&self, channel: &str, observe: bool) -> bool {
        match self {
            To::Route(route) => observe || channel_of(route) == channel,
            To::Observers => observe,
            To::Channel(only) => only == channel,
            To::All => true,
        }
    }
}

/// A control for the main loop. Inputs travel on their own lane, as log records.
#[derive(Debug)]
pub enum Signal {
    /// Stop a turn's output.
    Interrupt {
        /// The turn.
        turn: u64,
        /// What the owner heard.
        heard: Option<String>,
    },
    /// A control-plane command.
    Command {
        /// The channel that asked, which gets the answer.
        channel: String,
        /// The command, such as `/stop`.
        name: String,
        /// What follows it, such as the id in `/kill a3`.
        args: String,
    },
    /// The owner is about to speak.
    Presence,
}

/// A channel allowed to connect.
#[derive(Debug)]
pub struct Gate {
    /// Its name.
    pub name: String,
    /// The token it presents.
    pub token: String,
    /// Whether it sees every channel's timeline.
    pub observe: bool,
    /// How its replies reach the owner.
    pub medium: Medium,
}

/// The latest durable frames and who sees each, complete from `from` on.
struct Ring {
    from: u64,
    frames: VecDeque<(u64, To, Utf8Bytes)>,
}

/// A connection. It is gone once its session drops the receiving end.
struct Conn {
    channel: String,
    observe: bool,
    tx: mpsc::Sender<Utf8Bytes>,
}

/// What the main agent is doing: in which turn, how, what runs beside it, and what each held mark holds.
type Doing = (Option<u64>, Phase, Vec<Work>, BTreeMap<String, String>);

/// The hub's state.
pub struct Hub {
    gates: Vec<Gate>,
    origins: Vec<String>,
    log: Log,
    inputs: mpsc::Sender<Record>,
    signals: mpsc::Sender<Signal>,
    cookie: String,
    conns: Mutex<Vec<Conn>>,
    seen: Mutex<HashMap<(String, String), Instant>>,
    ring: Mutex<Ring>,
    /// Whether incognito is on, for `ready`.
    pub(crate) incognito: AtomicBool,
    /// What the main agent is doing, and what it holds.
    state: Mutex<Doing>,
    /// The marks its replies may make.
    pub(crate) marks: Marks,
    /// Fired once an apply has written the config, for the run to end and `bot serve` to start again.
    pub(crate) applied: CancellationToken,
}

impl Hub {
    /// A hub for these channels and marks, and the main loop's two lanes from it: inputs, and controls on
    /// their own, so an interrupt never waits behind inputs.
    pub fn new(
        gates: Vec<Gate>,
        origins: Vec<String>,
        log: Log,
        marks: Marks,
    ) -> (Arc<Hub>, mpsc::Receiver<Record>, mpsc::Receiver<Signal>) {
        let (inputs, inbox) = mpsc::channel(INBOX);
        let (signals, controls) = mpsc::channel(32);
        let (from, frames) = (log.last() + 1, VecDeque::new());
        // Cookies are kept per host, not per port, so each home names its own.
        let home = log.home().as_os_str().as_encoded_bytes();
        let home = ring::digest::digest(&ring::digest::SHA256, home);
        let seen = Mutex::new(recent(&log));
        let hub = Hub {
            gates,
            origins,
            log,
            inputs,
            signals,
            cookie: format!("bot_{}", crate::hex(&home.as_ref()[..4])),
            conns: Mutex::default(),
            seen,
            ring: Mutex::new(Ring { from, frames }),
            incognito: AtomicBool::default(),
            state: Mutex::new((None, Phase::Idle, Vec::new(), marks.first())),
            marks,
            applied: CancellationToken::new(),
        };
        (Arc::new(hub), inbox, controls)
    }

    /// Tells every channel what the main agent is doing in `turn`, when that changed.
    pub fn doing(&self, turn: Option<u64>, now: Phase) {
        self.change(|state| (state.0, state.1) = (turn, now));
    }

    /// Tells every channel that `work` began or ended, beside any turn.
    pub fn working(&self, work: Work, on: bool) {
        self.change(|state| {
            state.2.retain(|w| *w != work);
            state.2.extend(on.then_some(work));
            state.2.sort();
        });
    }

    /// Holds `value` as what the held mark `mark` holds, until another, when it is one of its values and
    /// incognito is off: what was said then would reach later turns through it.
    pub fn hold(&self, mark: &str, value: &str) -> bool {
        let held = self.marks.holds(mark, value) && !self.incognito.load(Ordering::Relaxed);
        if held {
            self.change(|state| drop(state.3.insert(mark.to_owned(), value.to_owned())));
        }
        held
    }

    /// What each held mark holds, as an event header ends with it: ` · mood tired`.
    pub fn held(&self) -> String {
        let state = lock(&self.state);
        state.3.iter().map(|(m, v)| format!(" · {m} {v}")).collect()
    }

    /// Sends the state once it changes, under its lock, so channels get the changes in order.
    fn change(&self, change: impl FnOnce(&mut Doing)) {
        let mut state = lock(&self.state);
        let was = state.clone();
        change(&mut state);
        if *state != was {
            self.deliver(&self.state_of(&state), &To::All);
        }
    }

    fn state_of(&self, state: &Doing) -> HubFrame {
        let (turn, now, background, held) = state.clone();
        HubFrame::State {
            seq: self.seq(),
            turn,
            now,
            background,
            held,
        }
    }

    /// The last durable number, which streamed frames carry.
    pub fn seq(&self) -> u64 {
        self.log.last()
    }

    /// The channels, by name.
    pub fn channels(&self) -> Vec<&str> {
        self.gates.iter().map(|gate| gate.name.as_str()).collect()
    }

    /// The medium of a channel's replies; `chat` for one the config does not name.
    pub fn medium(&self, channel: &str) -> Medium {
        let gate = self.gates.iter().find(|gate| gate.name == channel);
        gate.map_or_else(Medium::default, |gate| gate.medium)
    }

    /// Whether a frame for `to` would reach a channel now, not counting observers.
    pub fn online(&self, to: &To) -> bool {
        let reached = |c: &Conn| !c.tx.is_closed() && to.reaches(&c.channel, false);
        lock(&self.conns).iter().any(reached)
    }

    /// Sends a frame to every connection that should see it.
    pub fn deliver(&self, frame: &HubFrame, to: &To) {
        self.fan_out(&text(frame), to);
    }

    /// Sends words of the daemon's own, not the model's: a command's answer to its channel.
    pub fn tell(&self, channel: String, text: String) {
        let frame = message(self.seq(), None, &channel, &text);
        self.deliver(&frame, &To::Channel(channel));
    }

    /// A connection too far behind is dropped, and resumes.
    fn fan_out(&self, text: &Utf8Bytes, to: &To) {
        lock(&self.conns).retain(|conn| {
            let wanted = to.reaches(&conn.channel, conn.observe);
            !conn.tx.is_closed() && (!wanted || conn.tx.try_send(text.clone()).is_ok())
        });
    }

    /// Logs a durable event and sends its frames: its own to `to`, and a message's `step` to observers.
    pub fn publish(&self, mut entry: Entry, to: &To) -> io::Result<Record> {
        // The ring's lock orders appends with `attach`, so a resuming channel gets each frame once. It orders
        // them with incognito's records too, so an input is private by its place in the log.
        let mut ring = lock(&self.ring);
        if let Entry::Input { private, .. } = &mut entry {
            *private = self.incognito.load(Ordering::Relaxed);
        }
        let record = self.log.append(entry)?;
        if let Entry::Incognito { on } = record.entry {
            self.incognito.store(on, Ordering::Relaxed);
        }
        let m = &self.marks;
        for (frame, to) in [(frame(&record, m), to), (step(&record, m), &To::Observers)] {
            let Some(frame) = frame else { continue };
            let text = text(&frame);
            self.fan_out(&text, to);
            if ring.frames.len() == RING {
                ring.from = ring.frames.pop_front().map_or(ring.from, |f| f.0 + 1);
            }
            ring.frames.push_back((record.seq, to.clone(), text));
        }
        Ok(record)
    }

    /// Logs a background event, such as a subagent's result, and queues it for the main loop once there is
    /// room.
    pub async fn queue(&self, entry: Entry, to: &To) -> io::Result<Record> {
        let permit = self.inputs.reserve().await;
        let record = self.publish(entry, to)?;
        // A main loop that has stopped finds the record in the log when the daemon starts again.
        if let Ok(permit) = permit {
            permit.send(record.clone());
        }
        Ok(record)
    }

    /// Takes a channel's frame: logs inputs and passes them on, sends controls down their own lane.
    pub fn take(&self, channel: &str, frame: ClientFrame) -> Result<(), (&'static str, String)> {
        match frame {
            ClientFrame::Hello { .. } => Err(("bad_frame", "hello was already sent".into())),
            ClientFrame::Input(input) => self.input(channel, input),
            ClientFrame::Interrupt { turn, heard } => self.signal(Signal::Interrupt {
                turn,
                heard: heard.map(|h| h.text),
            }),
            ClientFrame::Command { name, args } => self.signal(Signal::Command {
                channel: channel.to_owned(),
                name,
                args,
            }),
            ClientFrame::Presence { .. } => self.signal(Signal::Presence),
            ClientFrame::Hold { mark, value } => {
                let held = self.marks.by(&mark, channel) && self.hold(&mark, &value);
                let why = format!("{channel} cannot set {mark} to {value} now");
                held.then_some(()).ok_or(("refused", why))
            }
        }
    }

    /// The home the hub keeps its log and media in.
    pub fn home(&self) -> &std::path::Path {
        self.log.home()
    }

    fn input(&self, channel: &str, mut input: Input) -> Result<(), (&'static str, String)> {
        let id = (channel.to_owned(), input.id.clone());
        let mut seen = lock(&self.seen);
        seen.retain(|_, at| at.elapsed() < REPEAT);
        if seen.insert(id.clone(), Instant::now()).is_some() {
            return Ok(());
        }
        drop(seen);
        // A command in an input is held to the same id, so a channel's retry does not run it twice.
        let taken = match command(&input) {
            Some(command) => self.take(channel, command),
            None => media::keep(self.home(), &mut input).and_then(|()| self.admit(channel, input)),
        };
        if taken.is_err() {
            // A refused input was not taken, so the channel may send it again.
            lock(&self.seen).remove(&id);
        }
        taken
    }

    fn admit(&self, channel: &str, input: Input) -> Result<(), (&'static str, String)> {
        // Reserve room first: owner input is refused when the inbox is full, never dropped after logging.
        // What anyone else says goes to the log and the observers, never to the model.
        let room = input.from.owner.then(|| self.inputs.try_reserve());
        let room = room.transpose().map_err(|_| ("busy", BUSY.to_owned()))?;
        let entry = Entry::Input {
            channel: channel.to_owned(),
            input,
            // `publish` marks it private while incognito is on.
            private: false,
        };
        let record = self.publish(entry, &To::Observers);
        let record = record.map_err(|e| ("log", e.to_string()))?;
        if let Some(room) = room {
            room.send(record);
        }
        Ok(())
    }

    fn signal(&self, signal: Signal) -> Result<(), (&'static str, String)> {
        let sent = self.signals.try_send(signal);
        sent.map_err(|_| ("busy", "the control lane is full".into()))
    }

    /// Adds a connection and returns what it gets after `ready`: the durable frames it missed after `resume`, from
    /// the ring when it reaches back that far, else from the log, where a frame published meanwhile may come twice;
    /// then the state as it joined, numbered as the last record so that a resume from it skips none of them.
    fn attach(&self, conn: Conn, resume: Option<u64>) -> Vec<Utf8Bytes> {
        let ring = lock(&self.ring);
        // Under the ring's lock: what is published once it is let go reaches this connection live, so what the
        // log gives back ends here. Under the state's: so does each change, and none is older than `now`.
        let (channel, observe, upto) = (conn.channel.clone(), conn.observe, self.log.last());
        let state = lock(&self.state);
        lock(&self.conns).push(conn);
        let now = text(&self.state_of(&state));
        drop(state);
        let Some(resume) = resume else {
            return vec![now];
        };
        let missed =
            |seq: &u64, to: &To| *seq > resume && *seq <= upto && to.reaches(&channel, observe);
        if resume >= ring.from - 1 {
            let frames = ring.frames.iter().filter(|(seq, to, _)| missed(seq, to));
            return frames.map(|(.., t)| t.clone()).chain([now]).collect();
        }
        drop(ring);
        // Read from a turn that began before what was missed, so the turn under way then is whole.
        let mut records = self.records(true);
        let end = records.place(resume.saturating_add(1));
        widen(|back| {
            let mut read = turns(&mut records, end, back).peekable();
            let whole = back >= end || read.peek().is_some_and(|r| r.seq <= resume);
            let frames = durable(read, &self.marks).filter(|(seq, to, _)| missed(seq, to));
            whole.then(|| frames.map(|f| text(&f.2)).chain([now.clone()]).collect())
        })
    }

    /// The log's newest file read again, a record at a time, or with `all` every file it has had; a failure
    /// is reported and reads as empty.
    pub(crate) fn records(&self, all: bool) -> Records {
        let read = if all { Log::all } else { Log::records };
        read(&self.log).unwrap_or_else(|e| {
            eprintln!("bot: reading the log: {e}");
            Records::default()
        })
    }

    /// Follows the log's file with a new one, off the runtime, once it has taken its share.
    pub(crate) fn rotate(self: &Arc<Self>) {
        let hub = self.clone();
        tokio::task::spawn_blocking(move || hub.log.rotate(crate::log::ROTATE));
    }

    /// The channel a request speaks for: the one whose token it presents as a bearer, or the observer
    /// whose pass a browser's cookie holds. Every cookie of that name is tried, since a server on another
    /// port of the host may have set one too.
    fn gate(&self, headers: &HeaderMap) -> Option<&Gate> {
        let bearer = headers.get(header::AUTHORIZATION);
        if let Some(token) = bearer.and_then(|v| v.to_str().ok()?.strip_prefix("Bearer ")) {
            let mut gates = self.gates.iter();
            return gates.find(|gate| same(gate.token.as_bytes(), token.as_bytes()));
        }
        cookies(headers, &self.cookie).find_map(|pass| self.check(pass))
    }

    /// The observer a pass is for, while it is genuine and unexpired.
    fn check(&self, given: &str) -> Option<&Gate> {
        let mut parts = given.rsplitn(3, '.');
        let (_, until, name) = (parts.next()?, parts.next()?, parts.next()?);
        let until: i64 = until.parse().ok()?;
        let gate = self.gates.iter().find(|g| g.observe && g.name == name)?;
        let live = until > jiff::Timestamp::now().as_second();
        (live && same(pass(gate, until).as_bytes(), given.as_bytes())).then_some(gate)
    }

    /// Whether a request's origin, when it has one, is allowed: a page on any other site is refused.
    fn origin_ok(&self, headers: &HeaderMap) -> bool {
        headers.get(header::ORIGIN).is_none_or(|origin| {
            let origin = origin.to_str();
            origin.is_ok_and(|o| self.origins.iter().any(|a| a == o))
        })
    }

    /// Why a request may not read what observers see, when it may not.
    fn refuse(&self, headers: &HeaderMap) -> Option<Response> {
        if !self.origin_ok(headers) {
            return Some((StatusCode::FORBIDDEN, "origin not allowed").into_response());
        }
        let observer = self.gate(headers).is_some_and(|gate| gate.observe);
        let refused = (StatusCode::UNAUTHORIZED, "an observer's token is needed");
        (!observer).then(|| refused.into_response())
    }
}

/// `records` from the first turn that begins in the `back` bytes before `end`, or from the log's first line
/// when those reach it. Where a turn begins none is under way, so what is read from there is whole.
fn turns(records: &mut Records, end: u64, back: u64) -> impl Iterator<Item = Record> + '_ {
    let from = end.saturating_sub(back);
    records.seek(from);
    let midway = move |r: &Record| from > 0 && !matches!(r.entry, Entry::Turn { .. });
    records.skip_while(midway)
}

/// The durable frames of `records` as they come, with who sees each, and no mark in their words. A turn's
/// route is kept until it is done.
fn durable(
    records: impl IntoIterator<Item = Record>,
    marks: &Marks,
) -> impl Iterator<Item = (u64, To, HubFrame)> {
    let mut routes = BTreeMap::new();
    records.into_iter().flat_map(move |record| {
        let to = match &record.entry {
            Entry::Turn { to, .. } => {
                routes.insert(record.seq, To::Route(to.clone()));
                To::Route(to.clone())
            }
            Entry::Done { turn, .. } => routes.remove(turn).unwrap_or(To::Observers),
            Entry::Message { turn, .. } => routes.get(turn).cloned().unwrap_or(To::Observers),
            Entry::Agent { to, event, .. } => audience(to, event),
            Entry::Sent { to, .. } => route(to),
            Entry::Job { to, wake, .. } if !wake => route(to),
            Entry::Input { .. }
            | Entry::Prefix { .. }
            | Entry::Incognito { .. }
            | Entry::Checkpoint { .. }
            | Entry::Carried(_)
            | Entry::Job { .. } => To::Observers,
        };
        let m = marks;
        let shown = [(to, frame(&record, m)), (To::Observers, step(&record, m))];
        let shown = shown.into_iter();
        shown.filter_map(move |(to, frame)| Some((record.seq, to, frame?)))
    })
}

/// A frame as it goes out, with no secret the daemon has read in it.
fn text(frame: &HubFrame) -> Utf8Bytes {
    let mut text = serde_json::to_string(frame).expect("frames always serialize");
    crate::secret::conceal(&mut text);
    text.into()
}

/// The values a browser sends for the cookie `name`.
fn cookies<'a>(headers: &'a HeaderMap, name: &'a str) -> impl Iterator<Item = &'a str> {
    let values = headers.get_all(header::COOKIE).into_iter();
    let texts = values.filter_map(|v| v.to_str().ok());
    let pairs = texts.flat_map(|v| v.split(';'));
    pairs.filter_map(move |pair| pair.trim().strip_prefix(name)?.strip_prefix('='))
}

/// An observer's pass until `until`: its name, the time, and a MAC under its token. The cookie never holds
/// the token, lapses on its own, and dies when the token changes; no state is kept.
fn pass(gate: &Gate, until: i64) -> String {
    let key = ring::hmac::Key::new(ring::hmac::HMAC_SHA256, gate.token.as_bytes());
    let mac = ring::hmac::sign(&key, format!("bot-webui|{}|{until}", gate.name).as_bytes());
    format!("{}.{until}.{}", gate.name, crate::hex(mac.as_ref()))
}

/// The frame a durable record is shown as, with the marks taken out of the model's words.
fn frame(record: &Record, marks: &Marks) -> Option<HubFrame> {
    let seq = record.seq;
    Some(match &record.entry {
        Entry::Input { channel, input, .. } => HubFrame::Input {
            seq,
            ts: record.ts.clone(),
            channel: channel.clone(),
            input: input.clone(),
        },
        Entry::Turn { cause, to, .. } => HubFrame::Turn {
            seq,
            ts: record.ts.clone(),
            turn: seq,
            cause: cause.clone(),
            to: to.clone(),
        },
        Entry::Done {
            turn, reason, text, ..
        } => HubFrame::Done {
            seq,
            turn: *turn,
            reason: reason.clone(),
            text: marks.split(text).0,
        },
        Entry::Agent {
            id,
            title,
            to,
            event,
        } => match event.owner() {
            Some(text) => message(seq, None, to, text),
            None => HubFrame::Agent {
                seq,
                id: id.clone(),
                title: title.clone(),
                state: event.state().name(),
                to: to.clone(),
                plan: Vec::new(),
                tail: String::new(),
            },
        },
        Entry::Message { turn, inputs, .. } if !inputs.is_empty() => HubFrame::Joined {
            seq,
            turn: *turn,
            inputs: inputs.clone(),
        },
        Entry::Incognito { on } => HubFrame::Incognito { seq, on: *on },
        Entry::Job { to, text, wake, .. } if !wake => message(seq, None, to, &marks.split(text).0),
        Entry::Sent { turn, to, text } => message(seq, Some(*turn), to, &marks.split(text).0),
        // What a job wakes the main agent for shows as the turn it starts.
        Entry::Message { .. }
        | Entry::Prefix { .. }
        | Entry::Checkpoint { .. }
        | Entry::Carried(_)
        | Entry::Job { .. } => return None,
    })
}

/// A message frame of words only: a command's answer, an owner's words from an agent, a job's or a sent one.
fn message(seq: u64, turn: Option<u64>, to: &str, text: &str) -> HubFrame {
    HubFrame::Message {
        seq,
        turn,
        to: to.to_owned(),
        parts: vec![WirePart::Text(text.to_owned())],
    }
}

/// What a message of a turn shows observers, as a `step`: the model's thoughts, words and calls, or its
/// calls' ends. What an input said is its own frame's to show.
fn step(record: &Record, marks: &Marks) -> Option<HubFrame> {
    let Entry::Message { turn, message, .. } = &record.entry else {
        return None;
    };
    let said = message.role == Role::Assistant;
    let parts = message.parts.iter().filter_map(|part| match part {
        Part::Thinking { text, .. } if !text.is_empty() => Some(Shown::Thinking(text.clone())),
        Part::Text { text } if said => Some(marks.split(text).0)
            .filter(|t| !t.is_empty())
            .map(Shown::Text),
        Part::ToolCall(call) => Some(Shown::Call {
            id: call.id.clone(),
            name: call.name.clone(),
            brief: agent::clip(&marks.split(&call.args.to_string()).0, BRIEF),
        }),
        Part::ToolResult {
            call_id,
            text,
            outcome,
        } => Some(Shown::Ended {
            id: call_id.clone(),
            ok: *outcome == Outcome::Ok,
            brief: agent::clip(text, BRIEF),
        }),
        _ => None,
    });
    let (seq, turn, parts) = (record.seq, *turn, parts.collect::<Vec<_>>());
    (!parts.is_empty()).then_some(HubFrame::Step { seq, turn, parts })
}

/// Who a `message` to a route reaches: its channel, or every channel for `*`.
pub fn route(to: &str) -> To {
    match to {
        "*" => To::All,
        to => To::Route(to.to_owned()),
    }
}

/// Who sees an agent record: what a `quarantine` profile's agent says goes to the owner on its route;
/// the rest is for observers.
pub fn audience(to: &str, event: &Event) -> To {
    match event.owner() {
        Some(_) => To::Route(to.to_owned()),
        None => To::Observers,
    }
}

/// An owner's text that starts with `/` is a command: its name and what follows.
fn command(input: &Input) -> Option<ClientFrame> {
    match input.parts.as_slice() {
        [WirePart::Text(text)] if input.from.owner && text.starts_with('/') => {
            let (name, args) = text.trim().split_once(' ').unwrap_or((text.trim(), ""));
            let (name, args) = (name.to_owned(), args.trim().to_owned());
            Some(ClientFrame::Command { name, args })
        }
        _ => None,
    }
}

/// The inputs the log holds from the last ten minutes, by channel and id: a channel's retry across a restart
/// is still a repeat. Read from every file, as a rotation, at start too, may have just kept them.
fn recent(log: &Log) -> HashMap<(String, String), Instant> {
    let since = jiff::Timestamp::now() - REPEAT;
    let fresh = |r: &Record| r.ts.parse().is_ok_and(|ts: jiff::Timestamp| ts > since);
    let input = |record: Record| match record.entry {
        Entry::Input { channel, input, .. } => Some(((channel, input.id), Instant::now())),
        _ => None,
    };
    let mut records = log.all().unwrap_or_default();
    let at = records.place(log.last().saturating_sub(RECENT));
    records.seek(at);
    records.filter(fresh).filter_map(input).collect()
}

/// Compares in time independent of where the bytes differ.
fn same(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len() && a.iter().zip(b).fold(0, |acc, (x, y)| acc | (x ^ y)) == 0
}

/// `/ws` for channels; `/login`, `/logout`, `/history`, `/days`, `/media`, `/agent` and `/config` for the WebUI;
/// `/health` for supervisors; and the WebUI's own files under any other path.
pub fn router(hub: Arc<Hub>) -> Router {
    let router = Router::new()
        .route("/ws", get(upgrade))
        .route("/login", post(login))
        .route("/logout", post(logout))
        .route("/history", get(history))
        .route("/days", get(days))
        .route("/media/{name}", get(kept))
        .route("/agent/{id}", get(agent))
        .route("/config", get(config).put(apply))
        .route("/health", get(|| async { "ok" }));
    #[cfg(feature = "webui")]
    let router = router.fallback(page);
    router.with_state(hub)
}

/// A file of the WebUI's build, the page itself for `/`. Only what was built is served, by its name, so no
/// path reaches a file on disk.
#[cfg(feature = "webui")]
async fn page(uri: Uri) -> Response {
    let path = uri.path().trim_start_matches('/');
    let path = if path.is_empty() { "index.html" } else { path };
    let Some((_, kind, bytes)) = DIST.iter().find(|(name, ..)| *name == path) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    // Vite names what is under assets/ by its content; the page is asked for anew each time.
    let named = path.starts_with("assets/");
    let cache = if named { KEPT } else { "no-cache" };
    let headers = [
        (header::CONTENT_TYPE, *kind),
        (header::CACHE_CONTROL, cache),
        (header::CONTENT_SECURITY_POLICY, POLICY),
    ];
    (headers, *bytes).into_response()
}

/// Takes an observer's token as the body and sets a pass for it as an HttpOnly, same-site cookie, so a
/// browser never carries the token in a URL, where a script can read it, or to another port.
async fn login(State(hub): State<Arc<Hub>>, headers: HeaderMap, token: String) -> Response {
    if !hub.origin_ok(&headers) {
        return (StatusCode::FORBIDDEN, "origin not allowed").into_response();
    }
    let token = token.trim();
    let known = |gate: &&Gate| gate.observe && same(gate.token.as_bytes(), token.as_bytes());
    let Some(gate) = hub.gates.iter().find(known) else {
        return (StatusCode::UNAUTHORIZED, "unknown token").into_response();
    };
    let until = jiff::Timestamp::now().as_second() + PASS_AGE;
    let origin = headers.get(header::ORIGIN).and_then(|o| o.to_str().ok());
    let https = origin.is_some_and(|o| o.starts_with("https://"));
    let secure = if https { "; Secure" } else { "" };
    let (name, pass) = (&hub.cookie, pass(gate, until));
    let cookie =
        format!("{name}={pass}; HttpOnly; SameSite=Strict; Path=/; Max-Age={PASS_AGE}{secure}");
    (StatusCode::NO_CONTENT, [(header::SET_COOKIE, cookie)]).into_response()
}

/// Clears this browser's pass. Others stay good until they expire or the token changes.
async fn logout(State(hub): State<Arc<Hub>>, headers: HeaderMap) -> Response {
    if !hub.origin_ok(&headers) {
        return (StatusCode::FORBIDDEN, "origin not allowed").into_response();
    }
    let name = &hub.cookie;
    let cookie = format!("{name}=; HttpOnly; SameSite=Strict; Path=/; Max-Age=0");
    (StatusCode::NO_CONTENT, [(header::SET_COOKIE, cookie)]).into_response()
}

/// `?before=<seq>&limit=<n>`: the observers' timeline before `before`, oldest first.
async fn history(State(hub): State<Arc<Hub>>, headers: HeaderMap, uri: Uri) -> Response {
    if let Some(refused) = hub.refuse(&headers) {
        return refused;
    }
    let query = uri.query().unwrap_or_default();
    let param = |name: &str| {
        let (prefix, mut pairs) = (format!("{name}="), query.split('&'));
        pairs.find_map(|pair| pair.strip_prefix(&prefix)?.parse::<u64>().ok())
    };
    let before = param("before").unwrap_or(u64::MAX);
    let limit = param("limit").unwrap_or(PAGE.1).min(PAGE.0) as usize;
    // Read off the runtime, and only as far back as the page reaches. A page starts where no turn is under
    // way, with a few frames more than asked if need be: a reply is shown by its steps, which no page then
    // holds in part.
    let page = tokio::task::spawn_blocking(move || {
        // The WebUI asks for a page of nothing to learn whether its pass holds: nothing is read for it.
        if limit == 0 {
            return Vec::new();
        }
        let mut records = hub.records(true);
        let end = records.place(before);
        widen(|back| {
            // The page is whole once frames were dropped ahead of it: then no earlier one could begin it.
            let (mut page, mut inside, mut whole) = (VecDeque::new(), false, back >= end);
            let older = turns(&mut records, end, back).take_while(|r| r.seq < before);
            for (.., frame) in durable(older, &hub.marks) {
                let turn = matches!(frame, HubFrame::Turn { .. });
                let starts = turn || !inside;
                inside = (inside || turn) && !matches!(frame, HubFrame::Done { .. });
                page.push_back((starts, frame));
                // What is over the limit goes once the frame after it may start a page.
                let over = page.len().saturating_sub(limit);
                if over > 0 && page.get(over).is_none_or(|(starts, _)| *starts) {
                    page.drain(..over);
                    whole = true;
                }
            }
            whole.then(|| page.into_iter().map(|(_, frame)| frame).collect())
        })
    });
    let page: Vec<HubFrame> = page.await.unwrap_or_default();
    let mut body = serde_json::to_string(&page).expect("frames always serialize");
    crate::secret::conceal(&mut body);
    ([(header::CONTENT_TYPE, "application/json")], body).into_response()
}

/// The turns the log holds, by the hour, for an observer's rail of days. The newest file alone is
/// read: it carries over those before it.
async fn days(State(hub): State<Arc<Hub>>, headers: HeaderMap) -> Response {
    if let Some(refused) = hub.refuse(&headers) {
        return refused;
    }
    let hours = tokio::task::spawn_blocking(move || crate::log::hours(hub.records(false)));
    let body = serde_json::to_string(&hours.await.unwrap_or_default()).expect("numbers serialize");
    ([(header::CONTENT_TYPE, "application/json")], body).into_response()
}

/// A photo kept in `inbox/`, by the name the hub gave it, for an observer's timeline.
async fn kept(State(hub): State<Arc<Hub>>, head: HeaderMap, Path(name): Path<String>) -> Response {
    let (hex, kind) = name.split_once('.').unwrap_or_default();
    let named = hex.len() == 32 && hex.bytes().all(|b| b.is_ascii_hexdigit());
    let named = named && ["png", "jpeg", "gif", "webp"].contains(&kind);
    let kind = [(header::CONTENT_TYPE, format!("image/{kind}"))];
    match file(&hub, &head, named.then(|| format!("inbox/{name}"))).await {
        Ok(photo) => (kind, [(header::CACHE_CONTROL, KEPT)], photo).into_response(),
        Err(refused) => *refused,
    }
}

/// An agent's transcript, by the agent's id, for an observer's card to open.
async fn agent(State(hub): State<Arc<Hub>>, head: HeaderMap, Path(id): Path<String>) -> Response {
    let n = id.strip_prefix('a').unwrap_or_default();
    let named = !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit());
    let lines = file(&hub, &head, named.then(|| format!("log/agents/{id}.jsonl"))).await;
    lines.map_or_else(|refused| *refused, IntoResponse::into_response)
}

/// A file of the home for an observer, read off the runtime. `at` is there only when the name asked for is
/// one the hub gives, so no spelling reaches another file.
async fn file(hub: &Hub, head: &HeaderMap, at: Option<String>) -> Result<Vec<u8>, Box<Response>> {
    if let Some(refused) = hub.refuse(head) {
        return Err(Box::new(refused));
    }
    let path = at.map(|path| hub.home().join(path));
    let read = tokio::task::spawn_blocking(move || std::fs::read(path?).ok());
    let missing = || Box::new(StatusCode::NOT_FOUND.into_response());
    read.await.ok().flatten().ok_or_else(missing)
}

/// `config.toml` as it is, for an observer's editor, and its version, which the write after names.
async fn config(State(hub): State<Arc<Hub>>, head: HeaderMap) -> Response {
    match file(&hub, &head, Some("config.toml".into())).await {
        Ok(text) => ([(header::ETAG, version(&text))], text).into_response(),
        Err(refused) => *refused,
    }
}

/// Writes a config's text over the version the editor read, once it holds for the next start, keeping the one
/// before as `run/config.toml`; then the run ends, for `bot serve` to start again on it in place.
async fn apply(State(hub): State<Arc<Hub>>, head: HeaderMap, text: String) -> Response {
    if let Some(refused) = hub.refuse(&head) {
        return refused;
    }
    let by = hub.gate(&head).map(|g| g.name.clone()).unwrap_or_default();
    let (read, shared) = (head.get(header::IF_MATCH).cloned(), hub.clone());
    let written = tokio::task::spawn_blocking(move || {
        // Held while an apply checks and writes, so two never cross.
        static APPLYING: Mutex<()> = Mutex::new(());
        let (_one, home) = (lock(&APPLYING), shared.home());
        // A link is written through: the file it names is replaced, by one written whole beside it.
        let path = home.join("config.toml").canonicalize()?;
        let was = std::fs::read_to_string(&path)?;
        if read.is_none_or(|read| read != version(was.as_bytes()).as_str()) {
            return Ok((StatusCode::PRECONDITION_FAILED, STALE).into_response());
        }
        // Without its channel observing, or with the hub at another address or origins, the page that applies it
        // loses the hub: `[hub]` is changed by hand. Asked before any key is read, since each one read is struck.
        let config = crate::config::parse(home, &text)?;
        let kept = config.channel.iter().any(|c| c.name == by && c.observe);
        if !kept || crate::serve::origins(config.hub.listen, &config) != shared.origins {
            anyhow::bail!("keep {by} observing and [hub] as it runs, or this page loses the hub");
        }
        crate::serve::ready(home, &text)?;
        let next = home.join("run/config.next");
        crate::replace(&next, &home.join("run/config.toml"), &was)?;
        crate::replace(&path.with_extension("next"), &path, &text)?;
        eprintln!("bot: {by} applied config.toml; starting again on it");
        shared.applied.cancel();
        Ok(StatusCode::ACCEPTED.into_response())
    });
    let written = written.await.expect("an apply does not panic");
    // A config a check refused, in the words a start would say of it.
    written.unwrap_or_else(|error| {
        (StatusCode::UNPROCESSABLE_ENTITY, format!("{error:#}")).into_response()
    })
}

/// A file's version, as an entity tag: the first 16 hex digits of its SHA-256.
fn version(bytes: &[u8]) -> String {
    let digest = ring::digest::digest(&ring::digest::SHA256, bytes);
    format!("\"{}\"", crate::hex(&digest.as_ref()[..8]))
}

/// Every WebSocket upgrade must present a known token and, from a browser, an allowed origin: otherwise
/// any page the owner visits could talk to the hub on loopback.
async fn upgrade(State(hub): State<Arc<Hub>>, head: HeaderMap, ws: WebSocketUpgrade) -> Response {
    if !hub.origin_ok(&head) {
        return (StatusCode::FORBIDDEN, "origin not allowed").into_response();
    }
    // A browser always says where a page is from; only a bearer token may come without it.
    if !head.contains_key(header::AUTHORIZATION) && !head.contains_key(header::ORIGIN) {
        let refused = "a browser's upgrade names its origin";
        return (StatusCode::FORBIDDEN, refused).into_response();
    }
    // The session keeps who the channel is, not its token.
    let Some((channel, observe)) = hub.gate(&head).map(|g| (g.name.clone(), g.observe)) else {
        return (StatusCode::UNAUTHORIZED, "unknown token").into_response();
    };
    ws.on_upgrade(move |socket| session(hub, socket, channel, observe))
}

async fn session(hub: Arc<Hub>, mut socket: WebSocket, channel: String, observe: bool) {
    let resume = first(&mut socket).await;
    let Some(resume) = resume else { return };
    let (tx, mut frames) = mpsc::channel(BEHIND);
    let conn = Conn {
        channel: channel.clone(),
        observe,
        tx,
    };
    // What it missed may come from the log, which is read off the runtime.
    let shared = hub.clone();
    let missed = tokio::task::spawn_blocking(move || shared.attach(conn, resume));
    let Ok(missed) = missed.await else { return };
    let ready = HubFrame::Ready {
        seq: hub.seq(),
        channel: channel.clone(),
        agent: "bot".into(),
        incognito: hub.incognito.load(Ordering::Relaxed),
    };
    for frame in [text(&ready)].into_iter().chain(missed) {
        if socket.send(Ws::Text(frame)).await.is_err() {
            return;
        }
    }
    loop {
        tokio::select! {
            frame = frames.recv() => match frame {
                Some(text) => if socket.send(Ws::Text(text)).await.is_err() { break },
                None => break,
            },
            message = socket.recv() => match message {
                Some(Ok(Ws::Text(json))) => {
                    let refused = match serde_json::from_str::<ClientFrame>(&json) {
                        // Off the runtime: an image made smaller takes seconds on a small board.
                        Ok(frame) => {
                            let (hub, channel) = (hub.clone(), channel.clone());
                            let take = move || hub.take(&channel, frame);
                            let Ok(taken) = tokio::task::spawn_blocking(take).await else { break };
                            taken.err()
                        }
                        Err(e) => Some(("bad_frame", e.to_string())),
                    };
                    if let Some((code, message)) = refused {
                        let error = HubFrame::Error { seq: hub.seq(), code, message, fatal: false };
                        if socket.send(Ws::Text(text(&error))).await.is_err() { break }
                    }
                }
                Some(Ok(Ws::Close(_)) | Err(_)) | None => break,
                Some(Ok(_)) => {}
            },
        }
    }
}

/// Waits for `hello` and returns its `resume`. Anything else first closes the connection.
async fn first(socket: &mut WebSocket) -> Option<Option<u64>> {
    let frame = tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            match socket.recv().await?.ok()? {
                Ws::Text(text) => return Some(text),
                Ws::Close(_) => return None,
                _ => {}
            }
        }
    });
    if let Ok(ClientFrame::Hello { resume, .. }) = serde_json::from_str(&frame.await.ok()??) {
        return Some(resume);
    }
    let error = HubFrame::Error {
        seq: 0,
        code: "bad_frame",
        message: "the first frame must be hello".into(),
        fatal: true,
    };
    let _ = socket.send(Ws::Text(text(&error))).await;
    None
}
