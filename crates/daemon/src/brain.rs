//! The main loop: one context fed by every channel, one turn at a time.

use std::sync::atomic::Ordering::Relaxed;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use agent::{Agent, Control, Ended, Io, Kind, Progress, Reason, Steer};
use llm::{Message, Usage};
use tokio::sync::mpsc;
use tokio::task::JoinHandle;
use tokio::time::Instant;

use crate::checkpoint::{self, KEEP, Made};
use crate::context::{self, channel_of, route};
use crate::delegate::Now;
use crate::forget::{self, Forgotten};
use crate::frame::{Cause, HubFrame, Phase, Work};
use crate::hub::{Hub, Signal, To};
use crate::log::{Entry, Event, Guards, Record, Unfinished, replay};
use crate::mark::Stream;
use crate::supervisor::{Limits, Supervisor};
use crate::{dream, lock, prompt};

/// The window past the system prompt, in tokens, past which a turn's end starts a checkpoint in the
/// background. Counted past the prompt, so memory files that fill it leave the room as it was.
const SOFT: u32 = 24_000;
/// The window past the system prompt beyond which the next turn waits for one.
const HARD: u32 = 48_000;
/// The local hour of the daily dream.
const DAILY: i8 = 4;
/// What a turn that hit its step limit without an answer says.
const LIMIT: &str =
    "I stopped at my step limit before I had an answer. Could you ask more narrowly?";
/// What a reply cut off at the model's length limit ends with.
const CUT: &str = "I was cut off at my length limit; ask me to go on for the rest.";
/// What a turn says whose context the model refused as larger than its window.
const FULL: &str = "The conversation outgrew what the model can take in, so I am summing up its older part. \
                    Please ask again.";

/// The main loop's state.
pub struct Brain {
    agent: Agent,
    hub: Arc<Hub>,
    inputs: mpsc::Receiver<Record>,
    signals: mpsc::Receiver<Signal>,
    history: Vec<Message>,
    waiting: Vec<Record>,
    unfinished: Option<Unfinished>,
    sup: Arc<Supervisor>,
    now: Arc<Mutex<Now>>,
    /// The context's size after the last call, as the provider counted it.
    window: u32,
    /// The system prompt's size in tokens, at four bytes each.
    prompt: u32,
    /// A checkpoint being made, which takes its place between turns.
    making: Option<JoinHandle<Option<Made>>>,
    /// Whether a turn ran since the last checkpoint began.
    dirty: bool,
    /// Idle time before a checkpoint.
    quiet: Duration,
    /// The hash of the system prompt the history was built under.
    prefix: Option<u64>,
    /// What the owner had forgotten when the journal was last cleared of it.
    forgotten: Forgotten,
    /// The agent that dreams, without its tools.
    dreamer: Agent,
    /// A dream running, which ends with its report and the channel that asked for it.
    dreaming: Option<JoinHandle<(String, Option<String>)>>,
    /// Whether a turn ran since the last dream began.
    undreamt: bool,
    /// When the last turn ended, and how long after it the dream runs.
    idle: (Instant, Duration),
    /// When the provider last saw the prefix, and how long it keeps it.
    cached: (Instant, Duration),
    /// Whether the system prompt speaks of `note`.
    note: bool,
}

impl Brain {
    /// The main loop over the context the log left, with the main agent and the dreamer. `now` is what its
    /// tools know of the running turn; `limits` says how long it waits idle before a checkpoint or a dream.
    pub fn new(
        (agent, dreamer): (Agent, Agent),
        records: impl IntoIterator<Item = Record>,
        hub: Arc<Hub>,
        lanes: (mpsc::Receiver<Record>, mpsc::Receiver<Signal>),
        sup: Arc<Supervisor>,
        now: Arc<Mutex<Now>>,
        limits: &Limits,
    ) -> Self {
        let replay = replay(records);
        // What a restart replays counts too, until the next call's usage: a call the window refuses
        // leaves none.
        let window = replay.history.iter().map(checkpoint::tokens).sum::<usize>() as u32;
        lock(&now).incognito = replay.incognito;
        hub.incognito.store(replay.incognito, Relaxed);
        Brain {
            agent,
            hub,
            inputs: lanes.0,
            signals: lanes.1,
            history: replay.history,
            waiting: replay.waiting,
            unfinished: replay.unfinished,
            sup,
            now,
            window,
            prompt: 0,
            making: None,
            dirty: true,
            quiet: limits.quiet,
            prefix: replay.prefix,
            forgotten: Forgotten::default(),
            dreamer,
            dreaming: None,
            undreamt: true,
            idle: (Instant::now(), limits.dream),
            cached: (Instant::now(), limits.cached),
            note: limits.note,
        }
    }

    /// Runs until the hub is gone. A turn the last run left unfinished goes first.
    pub async fn run(mut self) {
        self.agent.warm();
        if let Some(left) = self.unfinished.take() {
            {
                let mut now = lock(&self.now);
                (now.cite, now.private) = (left.cite, left.private);
            }
            self.adopt();
            if !left.begun {
                // The last run stopped before this turn's inputs joined it; they still wait.
                let taken = |r: &mut Record| r.seq < left.turn && route_of(r) == left.to;
                let batch: Vec<Record> = self.waiting.extract_if(.., taken).collect();
                self.join(left.turn, &left.to, &batch);
            }
            self.drive(left.turn, left.to, left.guards).await;
        }
        loop {
            // The most urgent leads, and everything waiting for its route joins it, in arrival order.
            let head = self.waiting.iter().min_by_key(|r| (urgency(r), r.seq));
            let Some((to, cause)) = head.map(|head| (route_of(head), cause(head))) else {
                tokio::select! {
                    biased;
                    Some(signal) = self.signals.recv() => match signal {
                        Signal::Command { channel, name, .. } if name == "/new" => self.renew(channel),
                        Signal::Command { channel, name, .. } if name == "/dream" => self.dream(Some(channel)),
                        Signal::Presence => self.prewarm(),
                        signal => answer(&self.hub, &self.sup, &self.now, signal, None, 0).await,
                    },
                    made = finished(&mut self.making) => self.swap(made.flatten()),
                    dreamt = finished(&mut self.dreaming) => {
                        self.hub.working(Work::Dream, false);
                        // Here, between dreams and commands, nothing writes the dream's record meanwhile.
                        let home = self.hub.home().to_owned();
                        let _ = tokio::task::spawn_blocking(move || dream::trim(&home)).await;
                        if let Some((report, Some(channel))) = dreamt {
                            self.hub.tell(channel, report);
                        }
                    }
                    () = tokio::time::sleep_until(self.idle.0 + self.idle.1), if self.undreamt && self.dreaming.is_none() => {
                        self.dream(None);
                    }
                    () = tokio::time::sleep(until(DAILY)), if self.dreaming.is_none() => self.dream(None),
                    () = tokio::time::sleep(self.quiet), if self.dirty && self.making.is_none() => self.start(KEEP),
                    record = self.inputs.recv() => match record {
                        Some(record) => self.waiting.push(record),
                        None => return,
                    },
                }
                continue;
            };
            // A checkpoint takes its place between turns; past the hard budget, the turn waits for it.
            if self.window > HARD + self.prompt {
                self.start(KEEP);
            }
            let made = self.making.as_ref().is_some_and(JoinHandle::is_finished);
            if self.making.is_some() && (self.window > HARD + self.prompt || made) {
                let made = finished(&mut self.making).await;
                self.swap(made.flatten());
            }
            let batch: Vec<Record> = self.waiting.extract_if(.., |r| route_of(r) == to).collect();
            let agents = batch.iter().filter_map(|record| match &record.entry {
                Entry::Agent { id, .. } => Some(id.clone()),
                _ => None,
            });
            let agents: std::collections::BTreeSet<String> = agents.collect();
            let guards = Guards {
                tainted: batch.iter().any(|record| self.untrusted(record)),
                by_agent: cause.kind == "agent",
                agents: agents.into_iter().collect(),
            };
            self.adopt();
            let entry = Entry::Turn {
                cause,
                to: to.clone(),
                guards: guards.clone(),
            };
            let turn = publish(&self.hub, entry, &To::Route(to.clone())).seq;
            self.join(turn, &to, &batch);
            self.drive(turn, to, guards).await;
            self.hub.rotate();
            (self.dirty, self.undreamt, self.idle.0) = (true, true, Instant::now());
            self.cached.0 = self.idle.0;
            if self.window > SOFT + self.prompt {
                self.start(KEEP);
            }
        }
    }

    /// Starts a checkpoint in the background, keeping about `keep` tokens of the newest turns, unless one is
    /// being made.
    fn start(&mut self, keep: usize) {
        if self.making.is_some() {
            return;
        }
        self.dirty = false;
        let (agent, hub) = (self.agent.clone(), self.hub.clone());
        self.making = Some(tokio::spawn(async move {
            let reader = hub.clone();
            let replayed = tokio::task::spawn_blocking(move || replay(reader.records(false))).await;
            checkpoint::make(&agent, hub.home(), replayed.ok()?, keep).await
        }));
        self.hub.working(Work::Checkpoint, true);
    }

    /// Puts a checkpoint in place between turns: journaled, logged, and swapped in as a restart replays it.
    fn swap(&mut self, made: Option<Made>) {
        self.hub.working(Work::Checkpoint, false);
        let Some(made) = made else { return };
        let made = checkpoint::settle(made, self.hub.home());
        if let Err(e) = checkpoint::journal(self.hub.home(), &made) {
            eprintln!("bot: mind/journal.jsonl: {e}");
        }
        let (cut, summary, notes) = (made.cut, made.summary, made.notes);
        crate::log::swap(&mut self.history, cut.replaced, &summary, &notes);
        let entry = Entry::Checkpoint {
            from: cut.from,
            through: cut.through,
            summary,
            notes,
        };
        publish(&self.hub, entry, &To::Observers);
        self.window = 0;
    }

    /// Takes the mind files as they are now, between turns. If the prompt changed, through a dream or the
    /// owner's edit, the history loses its reasoning, and a `prefix` record lets a replay do the same.
    fn adopt(&mut self) {
        // A forget leaves the journal and the memory files before the next turn, as it leaves the prompt;
        // it is taken as done only once it is, so a failure is tried again.
        let (home, forgotten) = (self.hub.home(), Forgotten::of(self.hub.home()));
        if forgotten != self.forgotten {
            match forget::journal(home, &forgotten).and_then(|()| forget::files(home, &forgotten)) {
                Ok(()) => self.forgotten = forgotten,
                Err(e) => eprintln!("bot: mind/: {e}"),
            }
        }
        let system = prompt::system(self.hub.home(), self.note, &self.hub.marks);
        self.prompt = (system.len() / crate::checkpoint::BYTES) as u32;
        let hash = prompt::hash(&system);
        if self.prefix == Some(hash) {
            return;
        }
        self.agent.system = system;
        crate::log::strip(&mut self.history);
        publish(&self.hub, Entry::Prefix { hash }, &To::Observers);
        self.prefix = Some(hash);
    }

    /// Warms the cache on the owner's presence, once the provider has likely dropped the prefix: with the
    /// mind files as they are now, which the next turn reads.
    fn prewarm(&mut self) {
        if self.cached.0.elapsed() < self.cached.1 {
            return;
        }
        self.adopt();
        self.agent.warm();
        self.cached.0 = Instant::now();
    }

    /// Starts a dream in the background, unless one is running; `channel` asked for it, and hears how it went.
    fn dream(&mut self, channel: Option<String>) {
        let text = match self.dreaming {
            Some(_) => "A dream is running.",
            None => "Dreaming over what is new; I will say when it is done.",
        };
        if let Some(channel) = &channel {
            self.hub.tell(channel.clone(), text.into());
        }
        if self.dreaming.is_some() {
            return;
        }
        self.undreamt = false;
        let (dreamer, hub, sup) = (self.dreamer.clone(), self.hub.clone(), self.sup.clone());
        self.dreaming = Some(tokio::spawn(async move {
            let reader = hub.clone();
            let records = move || reader.records(true);
            let citable = move |profile: &str| sup.citable(profile);
            let report = dream::run(&dreamer, hub.home(), records, citable).await;
            (report, channel)
        }));
        self.hub.working(Work::Dream, true);
    }

    /// `/new`: every turn so far gives way to a checkpoint.
    fn renew(&mut self, channel: String) {
        let text = match self.making.is_some() {
            true => "A checkpoint is being made; say /new again once it is in place.",
            false => {
                self.start(0);
                "Starting afresh: what came before is summed up, and the notes stay."
            }
        };
        self.hub.tell(channel, text.to_owned());
    }

    /// A turn's inputs join the context, each as a message of its own. The first also lists the agents still
    /// at work.
    fn join(&mut self, turn: u64, to: &str, batch: &[Record]) {
        let mut now = lock(&self.now);
        now.cite = batch.last().map_or(0, |r| r.seq);
        // Private while incognito is on, and wherever what was said while it was on, or what a private agent
        // found, joins.
        let private = |r: &Record| match &r.entry {
            Entry::Input { private, .. } => *private,
            Entry::Agent { id, .. } => self.sup.private(id),
            _ => false,
        };
        now.private = now.incognito || batch.iter().any(private);
        let running = self.sup.running(now.private);
        // What waits more than once the same, as a job's fires that a busy loop kept waiting, joins once: as the
        // last of it, with every one as an input, so a restart brings none back.
        let mut joining: Vec<(Record, Vec<u64>)> = Vec::new();
        for record in batch {
            let at = joining.iter().position(|(r, _)| r.entry == record.entry);
            let mut inputs = at.map_or_else(Vec::new, |at| joining.remove(at).1);
            inputs.push(record.seq);
            joining.push((record.clone(), inputs));
        }
        for (n, (mut record, inputs)) in joining.into_iter().enumerate() {
            if let (Entry::Job { text, .. }, 2..) = (&mut record.entry, inputs.len()) {
                text.push_str(&format!(" (due {} times)", inputs.len()));
            }
            if let Entry::Input { input, .. } = &record.entry {
                now.heard(record.seq, to, &input.text());
                now.cite = record.seq;
            }
            let mut message = message(&self.hub, &record, now.private);
            if n == 0 && !running.is_empty() {
                context::under_header(&mut message, &format!("[running: {}]", running.join("; ")));
            }
            // As within a turn, what joins counts until the next call's usage does.
            self.window += crate::checkpoint::tokens(&message) as u32;
            self.history.push(message.clone());
            let entry = Entry::Message {
                turn,
                message,
                inputs,
                private: now.private,
                tainted: false,
            };
            publish(&self.hub, entry, &To::Route(to.to_owned()));
        }
    }

    /// Whether a record brings untrusted words: what an agent that reads untrusted content asks, found or
    /// failed with, since its error is its own words. Only the owner's input steers, so a
    /// turn's taint is set when it starts.
    fn untrusted(&self, record: &Record) -> bool {
        match &record.entry {
            Entry::Agent {
                id,
                event: Event::Asked { .. } | Event::Ended { .. } | Event::Failed { .. },
                ..
            } => self.sup.untrusted(id),
            _ => false,
        }
    }

    /// Runs the agent loop for a turn while taking steers, interrupts and other inputs.
    async fn drive(&mut self, turn: u64, to: String, guards: Guards) {
        // What the tools spawn inherits this route, in a resumed turn too.
        {
            let mut now = lock(&self.now);
            (now.turn, now.to, now.guards, now.spawns) = (turn, to.clone(), guards, 0);
        }
        let (steer_tx, mut steer_rx) = mpsc::channel(32);
        let (control_tx, mut control_rx) = mpsc::channel(4);
        // The turn's usage, the context's size and the reply's words as they stream.
        let mut kept = (Usage::default(), self.window, Stream::default());
        let (mut steered, mut stopped) = (Vec::new(), false);
        let ended = {
            let (hub, now) = (&self.hub, self.now.clone());
            let mut progress = |p| report(hub, &now, turn, &to, &mut kept, p);
            let io = Io {
                steer: &mut steer_rx,
                control: &mut control_rx,
                progress: &mut progress,
            };
            let run = self.agent.turn(&mut self.history, io);
            tokio::pin!(run);
            loop {
                tokio::select! {
                    biased;
                    Some(signal) = self.signals.recv() => match signal {
                        Signal::Interrupt { turn: target, heard } if target == turn => {
                            let _ = control_tx.try_send(Control::Interrupt { heard });
                        }
                        Signal::Command { channel, name, .. } if name == "/stop" => {
                            stopped = true;
                            let _ = control_tx.try_send(Control::Stop);
                            let agents = self.sup.stop_all().await;
                            let and: String = agents.iter().map(|id| format!(", {id}")).collect();
                            self.hub.tell(channel, format!("Stopping the turn{and}."));
                        }
                        signal => answer(&self.hub, &self.sup, &self.now, signal, Some(turn), self.waiting.len()).await,
                    },
                    Some(record) = self.inputs.recv() => {
                        // Same-origin owner input steers this turn; anything else, agent events too, waits.
                        let steers = matches!(&record.entry, Entry::Input { channel, input, .. }
                            if route(channel, &input.from) == to);
                        let private = lock(&self.now).incognito || matches!(record.entry, Entry::Input { private: true, .. });
                        let said = message(&self.hub, &record, private);
                        // Once the owner has stopped the turn, what they say next starts the next one.
                        if steers && !stopped && steer_tx.try_send(Steer { id: record.seq, parts: said.parts }).is_ok() {
                            if let Entry::Input { input, .. } = &record.entry {
                                let mut now = lock(&self.now);
                                // Private first, so its words are not kept for an agent's context.
                                now.private |= private;
                                now.heard(record.seq, &to, &input.text());
                            }
                            steered.push(record);
                        } else {
                            if let Entry::Input { channel, .. } = &record.entry {
                                let status = HubFrame::Status { seq: self.hub.seq(), kind: "queued", turn: None, eta: None };
                                self.hub.deliver(&status, &To::Channel(channel.clone()));
                            }
                            self.waiting.push(record);
                        }
                    }
                    ended = &mut run => break ended,
                }
            }
        };
        // Steers the turn never used wait for the next one, unless the owner stopped it.
        let mut dropped = Vec::new();
        while let Ok(steer) = steer_rx.try_recv() {
            if let Some(at) = steered.iter().position(|r: &Record| r.seq == steer.id) {
                let record = steered.remove(at);
                match stopped {
                    true => dropped.push(record.seq),
                    false => self.waiting.push(record),
                }
            }
        }
        self.waiting.sort_by_key(|r| r.seq);
        // A window the model refused is full, whatever the count says: a checkpoint starts as the turn ends,
        // and the next turn waits for it.
        let full = matches!(ended.reason, Reason::Full(_));
        let floor = if full { HARD + self.prompt + 1 } else { 0 };
        let (usage, window, _) = kept;
        self.window = window.max(floor);
        self.finish(turn, &to, ended, usage, dropped);
        self.hub.doing(None, Phase::Idle);
    }

    fn finish(&self, turn: u64, to: &str, ended: Ended, usage: Usage, dropped: Vec<u64>) {
        // A reply of only a mark said nothing.
        let quiet = self.hub.marks.split(&ended.text).0.is_empty();
        let (reason, text) = match ended.reason {
            Reason::Completed => ("completed", ended.text),
            Reason::Interrupted => ("interrupted", ended.text),
            Reason::Cancelled => ("cancelled", ended.text),
            Reason::Limit if quiet => ("limit", LIMIT.to_owned()),
            Reason::Limit => ("limit", ended.text),
            Reason::Cut if quiet => ("limit", CUT.to_owned()),
            Reason::Cut => ("limit", format!("{}\n\n{CUT}", ended.text)),
            Reason::Error(error) => {
                eprintln!("bot: turn {turn}: {error}");
                let text = format!("Sorry, I could not get an answer from the model: {error}");
                ("error", text)
            }
            Reason::Full(error) => {
                eprintln!("bot: turn {turn}: {error}");
                ("error", FULL.to_owned())
            }
        };
        lock(&self.now).said(to, "assistant", &self.hub.marks.split(&text).0);
        let entry = Entry::Done {
            turn,
            reason: reason.into(),
            text,
            usage,
            dropped,
        };
        publish(&self.hub, entry, &To::Route(to.to_owned()));
    }
}

/// Turns the loop's progress into log records and frames, and keeps the turn's guards, its usage, the
/// context's size and the reply's stream current.
fn report(
    hub: &Hub,
    now: &Mutex<Now>,
    turn: u64,
    to: &str,
    (usage, window, stream): &mut (Usage, u32, Stream),
    progress: Progress,
) {
    let route = To::Route(to.to_owned());
    match progress {
        Progress::Asking => hub.doing(Some(turn), Phase::Waiting),
        Progress::Delta { seg, kind, text } => {
            let (kind, audience, phase) = match kind {
                Kind::Text => ("text", route, Phase::Replying),
                Kind::Thinking => ("thinking", To::Observers, Phase::Thinking),
            };
            hub.doing(Some(turn), phase);
            stream.seg = seg;
            speak((hub, now), (turn, kind, &audience), (stream, &text, false));
        }
        // A call and its end reach observers with the message that holds them, as its `step`.
        Progress::ToolStart { .. } => hub.doing(Some(turn), Phase::Acting),
        // Words read back from the logs or a workspace taint the rest of the turn.
        Progress::ToolEnd { untrusted, .. } => lock(now).guards.tainted |= untrusted,
        Progress::Message { message, steers } => {
            // What joins the context counts until the next call's usage does: a call the window refuses
            // leaves no usage, and the next turn must still see the size it reached.
            if message.role == llm::Role::User {
                *window += crate::checkpoint::tokens(&message) as u32;
            } else {
                // What a reply kept back while it might be a mark goes before its step.
                speak((hub, now), (turn, "text", &route), (stream, "", true));
            }
            let mut now = lock(now);
            // Once the owner's words join the context, they have heard what the agents said.
            if let Some(&last) = steers.iter().max() {
                (now.guards.by_agent, now.guards.agents) = (false, Vec::new());
                now.cite = last;
            }
            let entry = Entry::Message {
                turn,
                message,
                inputs: steers,
                private: now.private,
                tainted: now.guards.tainted,
            };
            drop(now);
            publish(hub, entry, &route);
        }
        Progress::Usage(call) => {
            *window = call.input + call.cache_read + call.cache_write + call.output;
            usage.input += call.input;
            usage.output += call.output;
            usage.cache_read += call.cache_read;
            usage.cache_write += call.cache_write;
        }
        Progress::Retry {
            model,
            after_ms,
            error,
        } => {
            eprintln!("bot: turn {turn}: retrying on {model} in {after_ms} ms: {error}");
            hub.doing(Some(turn), Phase::Waiting);
            let frame = HubFrame::Status {
                seq: hub.seq(),
                kind: "retry",
                turn: Some(turn),
                eta: Some(after_ms),
            };
            hub.deliver(&frame, &route);
        }
    }
}

/// Streams a delta. A reply's words go with their marks taken out, keeping back what may still become one but
/// at its `end`, and a held mark holds first, unless the turn is tainted or private.
fn speak(
    (hub, now): (&Hub, &Mutex<Now>),
    (turn, kind, to): (u64, &'static str, &To),
    (stream, text, end): (&mut Stream, &str, bool),
) {
    let (text, marks) = match kind {
        "text" => stream.take(&hub.marks, text, end),
        _ => (text.to_owned(), Vec::new()),
    };
    let now = lock(now);
    let clean = !now.private && !now.guards.tainted;
    drop(now);
    for (mark, value) in marks.iter().filter(|_| clean) {
        hub.hold(mark, value);
    }
    if !text.is_empty() {
        let frame = HubFrame::Delta {
            seq: hub.seq(),
            turn,
            seg: stream.seg,
            kind,
            text,
        };
        hub.deliver(&frame, to);
    }
}

/// Answers a command, from a template: the control plane never waits on the model. A `/stop`
/// during a turn is the loop's own, and its answer is the turn's `done`.
async fn answer(
    hub: &Hub,
    sup: &Supervisor,
    now: &Mutex<Now>,
    signal: Signal,
    turn: Option<u64>,
    waiting: usize,
) {
    let Signal::Command {
        channel,
        name,
        args,
    } = signal
    else {
        return;
    };
    let text = match name.as_str() {
        "/stop" => match sup.stop_all().await {
            stopped if stopped.is_empty() => "Nothing is running.".to_owned(),
            stopped => format!("Stopped {}.", stopped.join(", ")),
        },
        "/status" => {
            let running = sup.running(true);
            let agents = match running.is_empty() {
                true => "No agent is at work.".to_owned(),
                false => running.join("\n"),
            };
            let incognito = match lock(now).incognito {
                true => "\nIncognito is on.",
                false => "",
            };
            let rest = format!("{agents}{incognito}");
            match turn {
                Some(turn) => format!("Turn {turn} is running; {waiting} inputs wait.\n{rest}"),
                None => format!("Idle.\n{rest}"),
            }
        }
        "/ps" => sup.ps(None, true).unwrap_or_else(|e| e),
        "/memory" => memory(hub.home()),
        "/dream-log" => dream::log(hub.home()),
        "/dream-undo" => dream::undo(hub.home()),
        "/incognito" => incognito(hub, now, &args),
        "/new" | "/dream" => format!("A turn is running; say {name} again once it is done."),
        "/kill" if args.is_empty() => "Say which agent: /kill <id>.".to_owned(),
        "/kill" => sup
            .kill(&args, "the owner killed it")
            .await
            .unwrap_or_else(|e| e),
        _ => format!(
            "Unknown command {name}. Commands: /stop, /status, /ps, /kill <id>, /new, /memory, \
             /dream, /dream-log, /dream-undo, /incognito [off]."
        ),
    };
    hub.tell(channel, text);
}

/// What a task in the background gave, once it ends, or `None` if it panicked; while none runs, this
/// never ends.
async fn finished<T>(task: &mut Option<JoinHandle<T>>) -> Option<T> {
    let given = match task {
        Some(handle) => handle.await.ok(),
        None => std::future::pending().await,
    };
    *task = None;
    given
}

/// The time until the next `hour` o'clock here.
fn until(hour: i8) -> Duration {
    let (now, time) = (jiff::ZonedDateTime::now(), jiff::civil::time(hour, 0, 0, 0));
    let at = |day: &jiff::ZonedDateTime| day.with().time(time).build().ok();
    let today = at(&now).filter(|at| *at > now);
    let next = today.or_else(|| at(&now.tomorrow().ok()?));
    let wait = next.and_then(|next| Duration::try_from(now.duration_until(&next)).ok());
    wait.unwrap_or(Duration::from_secs(3600))
}

/// Turns incognito on, or with `off` off, and logs it, so it holds across a restart.
fn incognito(hub: &Hub, now: &Mutex<Now>, args: &str) -> String {
    let on = match args {
        "" | "on" => true,
        "off" => false,
        _ => return "Say /incognito, or /incognito off.".to_owned(),
    };
    let was = std::mem::replace(&mut lock(now).incognito, on);
    let name = if on { "on" } else { "off" };
    if was == on {
        return format!("Incognito is already {name}.");
    }
    publish(hub, Entry::Incognito { on }, &To::Observers);
    match on {
        true => "Incognito is on: nothing said from now on is noted or remembered, until /incognito off."
            .to_owned(),
        false => "Incognito is off: what is said from now on can be remembered.".to_owned(),
    }
}

/// How full each memory file is, then the notes the dream has not filed yet.
fn memory(home: &std::path::Path) -> String {
    let files = dream::mind(home).unwrap_or_default();
    let full = tools::MIND
        .map(|(n, cap)| format!("{n} {}%", files.get(n).map_or(0, String::len) * 100 / cap));
    let notes = match dream::waiting(home) {
        Ok(notes) if notes.is_empty() => "No notes wait for the dream.".to_owned(),
        Ok(notes) => notes.join("\n"),
        Err(e) => format!("Cannot read the notebook: {e}."),
    };
    format!("{} of their caps.\n{notes}", full.join(", "))
}

/// Logs an entry and shows its frame to `to`. Writing the log is what makes a turn durable: if it fails the
/// daemon stops, and its restart replays.
fn publish(hub: &Hub, entry: Entry, to: &To) -> Record {
    hub.publish(entry, to)
        .expect("the log must be writable; a restart replays it")
}

/// A waiting record's reply route: an input's origin, or the route an agent inherited or a job was set on.
fn route_of(record: &Record) -> String {
    match &record.entry {
        Entry::Input { channel, input, .. } => route(channel, &input.from),
        Entry::Agent { to, .. } | Entry::Job { to, .. } => to.clone(),
        _ => unreachable!("only inputs, agent events and jobs wait for the main loop"),
    }
}

/// How soon a waiting record should lead a turn: the owner's input, then an agent's question, then the rest
/// of what agents report, then a job.
fn urgency(record: &Record) -> u8 {
    match &record.entry {
        Entry::Input { .. } => 0,
        Entry::Agent {
            event: Event::Asked { .. },
            ..
        } => 1,
        Entry::Job { .. } => 3,
        _ => 2,
    }
}

/// What a turn that a waiting record starts gives as its cause.
fn cause(record: &Record) -> Cause {
    let (kind, reference) = match &record.entry {
        Entry::Input { input, .. } => ("input".to_owned(), input.id.clone()),
        Entry::Agent { id, .. } => ("agent".to_owned(), id.clone()),
        Entry::Job { name, .. } => ("job".to_owned(), name.clone()),
        _ => unreachable!("only inputs, agent events and jobs wait for the main loop"),
    };
    Cause { kind, reference }
}

/// A waiting record as the model reads it, in the medium its reply goes out in, marked if it is `private`.
fn message(hub: &Hub, record: &Record, private: bool) -> Message {
    let (seq, ts) = (record.seq, &record.ts);
    let mut message = match &record.entry {
        Entry::Input { channel, input, .. } => {
            let medium = input.medium.unwrap_or_else(|| hub.medium(channel));
            context::message(seq, ts, channel, input, medium, hub.home())
        }
        Entry::Agent {
            id,
            title,
            to,
            event,
        } => context::agent(seq, ts, id, title, to, event, hub.medium(channel_of(to))),
        Entry::Job { name, to, text, .. } => {
            context::job(seq, ts, name, to, text, hub.medium(channel_of(to)))
        }
        _ => unreachable!("only inputs, agent events and jobs wait for the main loop"),
    };
    if private {
        context::end_header(&mut message, " · private");
    }
    context::end_header(&mut message, &hub.held());
    message
}
