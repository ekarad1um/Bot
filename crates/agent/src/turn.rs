//! One turn: model calls and tool batches until the model answers.

use std::collections::HashMap;
use std::sync::Arc;

use llm::{
    Effort, ErrorKind, Event, Message, Outcome, Part, Provider, Reply, Request, Role, StopReason,
    ToolCall, ToolChoice, Usage,
};
use serde_json::Value;
use tokio::sync::mpsc;
use tokio::task::{JoinError, JoinSet};
use tokio_util::sync::CancellationToken;

use crate::tool::{Effect, Output, Tool, clip, truncate};

/// The largest result one call may return; the rest is cut, and the model is told.
pub const RESULT_MAX: usize = 50 * 1024;
/// How much of an interrupted reply the note quotes: words, or characters of a script without spaces.
const HEARD_WORDS: usize = 12;
const HEARD_CHARS: usize = 20;
/// What a turn goes on with when a reply said more would follow, but made no call.
const GO_ON: &str =
    "[your reply ended with \"…\" but made no call: make the call now, without repeating the line]";
/// What it goes on with when that reply came after a look, so the answer is what follows.
const ANSWER: &str = "[your reply ended with \"…\" after the results above: answer from them now, without \
                      repeating the line]";
/// What a call the owner's interrupt cut off returns: one that changes something may have begun.
const INTERRUPTED: &str = "Interrupted before it was known to finish; it may have taken effect.";
/// What the history keeps after a reply the length limit cut, so a later turn can go on from it.
const CUT: &str = "[your reply was cut off at the length limit]";

/// What came before a reply that ends with "…" and makes no call, which says what it owes.
#[derive(Clone, Copy, PartialEq)]
enum Before {
    /// No batch, or the owner's words joined the last one: the line announces work, and a call is owed.
    Nothing,
    /// A batch that only handed work on: the line tells of it, and nothing is owed.
    Handed,
    /// A batch that looked, or failed: the answer is owed.
    Looked,
}

/// What every call of a turn shares.
#[derive(Clone)]
pub struct Agent {
    /// The model slot.
    pub provider: Arc<dyn Provider>,
    /// The system prompt.
    pub system: String,
    /// The tools, in the order the model sees them.
    pub tools: Vec<Arc<dyn Tool>>,
    /// Reasoning effort.
    pub effort: Option<Effort>,
    /// The least effort for a request whose conversation holds an image.
    pub image_effort: Option<Effort>,
    /// The output cap of each call.
    pub max_tokens: u32,
    /// Model calls per turn. The last is made with tools off, so the model answers.
    pub steps: u32,
}

/// What stops a turn from outside.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Control {
    /// Stop the output now. The history records what the owner heard, when the channel knows.
    Interrupt {
        /// The reply as far as the owner heard it.
        heard: Option<String>,
    },
    /// Cancel the turn.
    Stop,
}

/// What a turn reports as it runs.
#[derive(Clone, Debug, PartialEq)]
pub enum Progress {
    /// A model call went out; what it gives streams next.
    Asking,
    /// Streamed output. `seg` counts the tool batches before it, so a new segment is not an end.
    Delta {
        /// The segment.
        seg: u32,
        /// Text or thinking.
        kind: Kind,
        /// The new output.
        text: String,
    },
    /// A tool call starts.
    ToolStart {
        /// The call's id.
        call: String,
        /// The tool.
        name: String,
        /// The arguments, shortened for observers.
        brief: String,
    },
    /// A tool call ended.
    ToolEnd {
        /// The call's id.
        call: String,
        /// The tool.
        name: String,
        /// Whether it worked.
        outcome: Outcome,
        /// Whether its result shows an untrusted source's words.
        untrusted: bool,
    },
    /// A message joined the history, with the ids of the steers it includes.
    Message {
        /// The message.
        message: Message,
        /// The steers folded into it.
        steers: Vec<u64>,
    },
    /// The token counts of one call.
    Usage(Usage),
    /// A provider failure, retried after a wait.
    Retry {
        /// The model of the next attempt.
        model: String,
        /// The wait, in milliseconds.
        after_ms: u64,
        /// What failed.
        error: String,
    },
}

/// The kind of streamed output.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    /// Visible text.
    Text,
    /// Reasoning, for observers only.
    Thinking,
}

/// How a turn ended.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Reason {
    /// The model answered.
    Completed,
    /// The owner interrupted.
    Interrupted,
    /// The turn was stopped.
    Cancelled,
    /// The step cap was reached.
    Limit,
    /// The model's length limit cut the reply.
    Cut,
    /// The provider failed, after the slot's retries.
    Error(String),
    /// The context outgrew the model's window, as the provider said.
    Full(String),
}

/// The end of a turn.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Ended {
    /// Why it ended.
    pub reason: Reason,
    /// Everything the model said in it, for channels that do not stream.
    pub text: String,
}

/// Owner input that arrives mid-turn, injected after the current tool batch.
#[derive(Clone, Debug, PartialEq)]
pub struct Steer {
    /// The caller's id for it, reported back once it joins the history.
    pub id: u64,
    /// What to add to the next message.
    pub parts: Vec<Part>,
}

/// A turn's channels.
pub struct Io<'a> {
    /// Steers, injected after the current tool batch. Those left over when the turn ends were not used.
    pub steer: &'a mut mpsc::Receiver<Steer>,
    /// Interrupts and stops.
    pub control: &'a mut mpsc::Receiver<Control>,
    /// Called with each piece of progress as it happens, in order.
    pub progress: &'a mut (dyn FnMut(Progress) + Send),
}

impl Agent {
    /// Warms the provider for the next turn, on its own task: the connection, and the prefix's cache where
    /// the provider keeps one. A failure costs only the head start.
    pub fn warm(&self) {
        let request = self.request(vec![said("(warming up)")], ToolChoice::Auto, 0);
        let mut events = self.provider.stream(request, CancellationToken::new());
        tokio::spawn(async move { while events.recv().await.is_some() {} });
    }

    /// Runs one turn. `history` ends with what the turn answers; messages are appended as they happen,
    /// and each is also reported as `Progress::Message`. A history that ends with the model's reply is a
    /// turn a restart cut short: a complete reply only lacks its end, and calls without results get errors.
    pub async fn turn(&self, history: &mut Vec<Message>, mut io: Io<'_>) -> Ended {
        if let Some(last) = history.last().filter(|m| m.role == Role::Assistant) {
            let calls = calls_of(&last.parts);
            if calls.is_empty() {
                return ended(Reason::Completed, &[text_of(&last.parts)]);
            }
            // A change may have been made, a message sent, before the restart cut it off.
            let unrun = Output::error(
                "Unknown: the agent restarted while this ran; it may have taken effect.",
            );
            let parts = calls.iter().map(|c| result(c, &unrun)).collect();
            append(history, &mut io, Role::User, parts, Vec::new());
        }
        let (mut said, mut done) = (Vec::new(), Vec::new());
        // A reply that ends with "…" and no call is taken at its word once a turn, by what came before it.
        let (mut went_on, mut owing, mut before) = (false, ToolChoice::Auto, Before::Nothing);
        for step in 1..=self.steps {
            let (last, owed) = (step == self.steps, std::mem::take(&mut owing));
            let choice = if last { ToolChoice::Off } else { owed };
            let request = self.request(history.clone(), choice, self.max_tokens);
            let (reply, control) = self.call(request, step - 1, &mut io).await;
            let text = text_of(&reply.parts);
            // A line owed its call counts as said with it; one owed an answer is answered only in words.
            let spoke = says(&text) || owed == ToolChoice::Required;
            let more = more_follows(&text);
            if !text.is_empty() {
                said.push(text);
            }
            let calls = calls_of(&reply.parts);
            append(history, &mut io, Role::Assistant, reply.parts, Vec::new());
            let stop = reply.stop.unwrap_or(StopReason::Cancelled);
            let go_on = calls.is_empty() && more && !last && !went_on && before != Before::Handed;
            let ending = match (control, &stop) {
                (Some(control), _) => Some(ended_by(&control)),
                (None, StopReason::Error(e)) if e.kind == ErrorKind::Overflow => {
                    Some((Reason::Full(e.message.clone()), None))
                }
                (None, StopReason::Error(e)) => Some((Reason::Error(e.message.clone()), None)),
                (None, StopReason::Cancelled) => Some((Reason::Cancelled, None)),
                (None, StopReason::End) if go_on => {
                    let (note, choice) = match before {
                        Before::Looked => (ANSWER, ToolChoice::Off),
                        _ => (GO_ON, ToolChoice::Required),
                    };
                    (went_on, owing) = (true, choice);
                    append_steered(history, &mut io, vec![Part::Text { text: note.into() }]);
                    continue;
                }
                (None, StopReason::Length) if calls.is_empty() => {
                    Some((Reason::Cut, Some(CUT.into())))
                }
                (None, _) if last => Some((Reason::Limit, None)),
                (None, _) if calls.is_empty() => Some((Reason::Completed, None)),
                (None, _) => None,
            };
            if let Some((reason, note)) = ending {
                let unrun = Output::error("Not run: the turn ended first.");
                let mut parts: Vec<Part> = calls.iter().map(|c| result(c, &unrun)).collect();
                parts.extend(note.map(|text| Part::Text { text }));
                append(history, &mut io, Role::User, parts, Vec::new());
                return ended(reason, &said);
            }
            let (outputs, control) = self.run(&calls, &stop, &mut done, &mut io).await;
            let worked = outputs
                .iter()
                .all(|o| o.settled && o.outcome == Outcome::Ok);
            let results = calls.iter().zip(&outputs).map(|(c, o)| result(c, o));
            let mut parts: Vec<Part> = results.collect();
            parts.extend(outputs.into_iter().flat_map(|o| o.images));
            if let Some(control) = control {
                let (reason, note) = ended_by(&control);
                parts.extend(note.map(|text| Part::Text { text }));
                append(history, &mut io, Role::User, parts, Vec::new());
                return ended(reason, &said);
            }
            let steered = append_steered(history, &mut io, parts);
            // The reply said what is being done, and every call did it: nothing is left to say.
            if spoke && worked && !steered {
                return ended(Reason::Completed, &said);
            }
            before = match (steered, worked) {
                (true, _) => Before::Nothing,
                (false, true) => Before::Handed,
                (false, false) => Before::Looked,
            };
        }
        unreachable!("the last step forbids tools, so it returns")
    }

    /// A request as the turns on `live` make it, on `cut` then `ask`: the same prefix and effort, so it reads
    /// their cache, and the same cap, so its reasoning leaves room for the answer. The tools stay listed for the
    /// cache too; `ask` says not to call them.
    pub fn fork(&self, live: &[Message], mut cut: Vec<Message>, ask: &str) -> Request {
        cut.push(said(ask));
        let mut request = self.request(cut, ToolChoice::Auto, self.max_tokens);
        request.effort = self.effort_for(live);
        request
    }

    /// A request on `messages` with the turn's system prompt, tools and effort.
    fn request(&self, messages: Vec<Message>, tool_choice: ToolChoice, max_tokens: u32) -> Request {
        Request {
            model: String::new(),
            system: self.system.clone(),
            tools: self.tools.iter().map(|tool| tool.spec()).collect(),
            tool_choice,
            effort: self.effort_for(&messages),
            messages,
            max_tokens,
        }
    }

    /// The effort for a request on `history`: at least `image_effort` once it holds an image.
    fn effort_for(&self, history: &[Message]) -> Option<Effort> {
        let image = |m: &Message| m.parts.iter().any(|p| matches!(p, Part::Image { .. }));
        let image_effort = self.image_effort.filter(|_| history.iter().any(image));
        self.effort.max(image_effort)
    }

    /// One model call, streamed to observers, until it stops or a control arrives.
    async fn call(&self, request: Request, seg: u32, io: &mut Io<'_>) -> (Reply, Option<Control>) {
        let cancel = CancellationToken::new();
        let mut events = self.provider.stream(request, cancel.clone());
        (io.progress)(Progress::Asking);
        let mut reply = Reply::default();
        // The reply's start is held while it may copy an event header, and a copy is dropped.
        let (mut held, mut cut) = (String::new(), None);
        let streamed = |kind, text| Progress::Delta { seg, kind, text };
        let text = |text| streamed(Kind::Text, text);
        let control = loop {
            let event = tokio::select! {
                biased;
                Some(control) = io.control.recv() => {
                    cancel.cancel();
                    break Some(control);
                }
                event = events.recv() => event,
            };
            let Some(event) = event else { break None };
            let progress = match &event {
                Event::TextDelta { text: delta } if cut.is_some() => Some(text(delta.clone())),
                Event::TextDelta { text: delta } => {
                    held.push_str(delta);
                    cut = copied(&held, false);
                    let shown = cut.map(|n| held[n..].to_owned());
                    shown.filter(|shown| !shown.is_empty()).map(text)
                }
                Event::ThinkingDelta { text } => Some(streamed(Kind::Thinking, text.clone())),
                Event::Usage(usage) => Some(Progress::Usage(*usage)),
                Event::Retry {
                    model,
                    after_ms,
                    error,
                } => Some(Progress::Retry {
                    model: model.clone(),
                    after_ms: *after_ms,
                    error: error.clone(),
                }),
                _ => None,
            };
            if let Some(progress) = progress {
                (io.progress)(progress);
            }
            let stop = matches!(event, Event::Stop { .. });
            reply.push(event);
            if stop {
                break None;
            }
        };
        if cut.is_none() && control.is_none() {
            let n = copied(&held, true).unwrap_or_default();
            if held.len() > n {
                (io.progress)(text(held[n..].to_owned()));
            }
            cut = Some(n);
        }
        if let Some(n @ 1..) = cut {
            let first = reply.parts.iter_mut().find_map(|part| match part {
                Part::Text { text } => Some(text),
                _ => None,
            });
            if let Some(first) = first {
                first.drain(..n.min(first.len()));
            }
            reply
                .parts
                .retain(|part| !matches!(part, Part::Text { text } if text.is_empty()));
        }
        (reply, control)
    }

    /// Runs a batch: calls that look in parallel, calls that change in order, until all end or a control
    /// arrives. Calls that did not finish get an error result. A change that worked is not made again in
    /// the same turn with the same arguments: `done` keeps those, and a repeat gets the first result back.
    async fn run(
        &self,
        calls: &[ToolCall],
        stop: &StopReason,
        done: &mut Vec<(String, Value, String, bool)>,
        io: &mut Io<'_>,
    ) -> (Vec<Output>, Option<Control>) {
        let mut outputs = vec![Output::error(INTERRUPTED); calls.len()];
        let (mut looks, mut tasks, mut changes) = (JoinSet::new(), HashMap::new(), Vec::new());
        let cancel = CancellationToken::new();
        for (n, call) in calls.iter().enumerate() {
            (io.progress)(Progress::ToolStart {
                call: call.id.clone(),
                name: call.name.clone(),
                brief: clip(&call.args.to_string(), 80),
            });
            match self.tool(call, stop) {
                Err(output) => outputs[n] = output,
                Ok(tool) if tool.effect() == Effect::Look => {
                    let (args, cancel) = (call.args.clone(), cancel.clone());
                    let task = looks.spawn(async move { tool.call(args, cancel).await });
                    tasks.insert(task.id(), n);
                }
                Ok(tool) => changes.push((n, tool)),
            }
        }
        let work = async {
            for (n, tool) in changes {
                let (name, args) = (&calls[n].name, &calls[n].args);
                let made = done.iter().find(|made| made.0 == *name && made.1 == *args);
                // A repeat changes nothing, so it needs a word only if the first did.
                outputs[n] = match made {
                    Some((_, _, text, settled)) => Output {
                        settled: *settled,
                        ..Output::ok(format!(
                            "Not run again: this turn already made this call, which returned: {text}"
                        ))
                    },
                    None => {
                        let output = tool.call(args.clone(), cancel.clone()).await;
                        if output.outcome == Outcome::Ok {
                            let text = output.text.clone();
                            done.push((name.clone(), args.clone(), text, output.settled));
                        }
                        output
                    }
                };
            }
            let failed = |e: JoinError| (e.id(), Output::error(format!("The tool failed: {e}.")));
            while let Some(joined) = looks.join_next_with_id().await {
                let (id, output) = joined.unwrap_or_else(failed);
                outputs[tasks[&id]] = output;
            }
        };
        let control = tokio::select! {
            biased;
            Some(control) = io.control.recv() => Some(control),
            () = work => None,
        };
        cancel.cancel();
        for (call, output) in calls.iter().zip(&outputs) {
            (io.progress)(Progress::ToolEnd {
                call: call.id.clone(),
                name: call.name.clone(),
                outcome: output.outcome,
                untrusted: output.untrusted,
            });
        }
        (outputs, control)
    }

    /// The tool a call names, or the error the model reads instead.
    fn tool(&self, call: &ToolCall, stop: &StopReason) -> Result<Arc<dyn Tool>, Output> {
        if !call.args.is_object() {
            return Err(Output::error(if *stop == StopReason::Length {
                "This call was cut off at the output limit, so it did not run. Make it again, with shorter arguments if you can."
            } else {
                "The arguments were not a JSON object, so the call did not run."
            }));
        }
        if let Some(tool) = self.tools.iter().find(|tool| tool.spec().name == call.name) {
            return Ok(tool.clone());
        }
        let names: Vec<String> = self.tools.iter().map(|tool| tool.spec().name).collect();
        let (name, names) = (&call.name, names.join(", "));
        let error = format!("There is no tool named `{name}`. The tools are: {names}.");
        Err(Output::error(error))
    }
}

/// Whether words say anything outside `<…>`: a reply of only a mark, which no one sees or hears, says nothing.
fn says(text: &str) -> bool {
    let mut markup = false;
    text.chars().any(|c| {
        markup = (markup || c == '<') && c != '>';
        !markup && c != '>' && !c.is_whitespace()
    })
}

/// Whether words end by saying more follows, as a line that announces work does.
fn more_follows(text: &str) -> bool {
    let text = text.trim_end();
    text.ends_with('…') || text.ends_with("...")
}

/// Appends `parts` with the owner's input that arrived meanwhile, and says whether any did.
fn append_steered(history: &mut Vec<Message>, io: &mut Io<'_>, mut parts: Vec<Part>) -> bool {
    let mut ids = Vec::new();
    while let Ok(steer) = io.steer.try_recv() {
        ids.push(steer.id);
        parts.extend(steer.parts);
    }
    let steered = !ids.is_empty();
    append(history, io, Role::User, parts, ids);
    steered
}

/// A user message of plain text.
pub fn said(text: &str) -> Message {
    let text = text.to_owned();
    Message {
        role: Role::User,
        parts: vec![Part::Text { text }],
    }
}

/// Appends a message to the history, unless it is empty, and reports it with the ids of the steers it holds:
/// the daemon logs history from these reports.
fn append(to: &mut Vec<Message>, io: &mut Io<'_>, role: Role, parts: Vec<Part>, steers: Vec<u64>) {
    if !parts.is_empty() {
        let message = Message { role, parts };
        to.push(message.clone());
        (io.progress)(Progress::Message { message, steers });
    }
}

fn result(call: &ToolCall, output: &Output) -> Part {
    Part::ToolResult {
        call_id: call.id.clone(),
        text: truncate(&output.text, RESULT_MAX),
        outcome: output.outcome,
    }
}

fn calls_of(parts: &[Part]) -> Vec<ToolCall> {
    let calls = parts.iter().filter_map(|part| match part {
        Part::ToolCall(call) => Some(call.clone()),
        _ => None,
    });
    calls.collect()
}

/// The bytes at the start of a reply's text that copy an event header, such as
/// `[#9 Sun 2026-11-15 05:51 · cli · owner · speech]`, with the space after it; `None` while the text so far
/// may still turn out to be one, unless the reply is `done`. A weak model sometimes opens a reply with one.
fn copied(text: &str, done: bool) -> Option<usize> {
    let Some(rest) = text.strip_prefix("[#") else {
        let may = "[#".starts_with(text) && !done;
        return (!may).then_some(0);
    };
    let digits = rest.bytes().take_while(u8::is_ascii_digit).count();
    let body = &rest[digits..];
    if body.is_empty() && !done {
        return None;
    }
    if digits == 0 || !body.starts_with(' ') {
        return Some(0);
    }
    let Some(close) = body.find([']', '\n']) else {
        return (done || body.len() > 400).then_some(0);
    };
    if !body[close..].starts_with(']') || !body[..close].contains(" · ") {
        return Some(0);
    }
    let after = body[close + 1..].trim_start();
    if after.is_empty() && !done {
        return None;
    }
    Some(text.len() - after.len())
}

fn text_of(parts: &[Part]) -> String {
    let texts = parts.iter().filter_map(|part| match part {
        Part::Text { text } => Some(text.as_str()),
        _ => None,
    });
    texts.collect()
}

/// The end of a turn, with everything the model said in it.
fn ended(reason: Reason, said: &[String]) -> Ended {
    let text = said.join("\n\n");
    Ended { reason, text }
}

/// The reason for a control, and the note the history keeps.
fn ended_by(control: &Control) -> (Reason, Option<String>) {
    match control {
        Control::Interrupt { heard: Some(heard) } => (
            Reason::Interrupted,
            Some(format!("[interrupted; owner heard: \"{}\"]", tail(heard))),
        ),
        Control::Interrupt { heard: None } => (Reason::Interrupted, Some("[interrupted]".into())),
        Control::Stop => (Reason::Cancelled, Some("[stopped by the owner]".into())),
    }
}

/// The end of what was heard: the last words, or the last characters of a script written without spaces.
fn tail(heard: &str) -> String {
    let words: Vec<&str> = heard.split_whitespace().collect();
    if words.len() > HEARD_WORDS {
        return format!("…{}", words[words.len() - HEARD_WORDS..].join(" "));
    }
    let chars: Vec<char> = heard.trim().chars().collect();
    if words.len() <= 2 && chars.len() > HEARD_CHARS {
        let end: String = chars[chars.len() - HEARD_CHARS..].iter().collect();
        return format!("…{end}");
    }
    heard.trim().to_owned()
}
