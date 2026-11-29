//! What `ps` and observers see of a subagent: its state, plan, latest tool calls and words.

use std::collections::VecDeque;
use std::fmt::Write;
use std::time::Instant;

use acp::wire::{Step, StepStatus, ToolCall, ToolStatus, Update};

use crate::frame::HubFrame;
use crate::log::State;

/// Tool calls a digest keeps.
const CALLS: usize = 3;
/// Characters of the agent's latest words a digest keeps.
const TAIL: usize = 400;
/// Characters of each part of an agent's progress in the `ps` list.
const BRIEF: usize = 160;
/// What `ps` says in place of a `quarantine` profile's steps, calls and words.
const PRIVATE: &str = "its steps, tool calls and words go to the owner only";

/// One subagent's digest, kept current by its session.
#[derive(Debug)]
pub struct Digest {
    /// Where it is in its life.
    pub state: State,
    /// When the state last changed.
    pub changed: Instant,
    /// The profile it runs under.
    pub profile: String,
    agent: String,
    title: String,
    to: String,
    since: jiff::Timestamp,
    plan: Vec<Step>,
    calls: VecDeque<ToolCall>,
    tail: String,
    /// Whether `tail` lost the start of what the agent said.
    cut: bool,
    usage: String,
    quarantine: bool,
}

impl Digest {
    /// A new agent's digest, before it has a task. A `quarantine` profile's words reach only the owner.
    pub fn new(profile: &str, agent: &str, quarantine: bool) -> Self {
        Digest {
            state: State::Working,
            changed: Instant::now(),
            profile: profile.to_owned(),
            agent: agent.to_owned(),
            title: String::new(),
            to: String::new(),
            since: jiff::Timestamp::now(),
            plan: Vec::new(),
            calls: VecDeque::new(),
            tail: String::new(),
            cut: false,
            usage: String::new(),
            quarantine,
        }
    }

    /// Gives it a task: its title, and the route its events go to.
    pub fn task(&mut self, title: &str, to: &str) {
        (self.title, self.to) = (title.to_owned(), to.to_owned());
        self.since = jiff::Timestamp::now();
        self.set(State::Working);
    }

    /// Whether it has a task, and so records its events.
    pub fn tasked(&self) -> bool {
        !self.to.is_empty()
    }

    /// Its title and route.
    pub fn meta(&self) -> (String, String) {
        (self.title.clone(), self.to.clone())
    }

    /// Moves it to another state.
    pub fn set(&mut self, state: State) {
        (self.state, self.changed) = (state, Instant::now());
    }

    /// Takes an update; `said` is all the agent said this turn.
    pub fn update(&mut self, update: &Update, said: &str) {
        match update {
            Update::Plan { entries } => self.plan.clone_from(entries),
            Update::ToolCall(call) => crate::push(&mut self.calls, call.clone(), CALLS),
            Update::ToolCallUpdate(change) => {
                let id = &change.tool_call_id;
                if let Some(call) = self.calls.iter_mut().find(|c| &c.tool_call_id == id) {
                    call.title = change.title.clone().or(call.title.take());
                    call.status = change.status.or(call.status);
                }
            }
            Update::UsageUpdate { used, size, cost } => {
                self.usage = format!(" · context {used} of {size} tokens");
                if let Some(cost) = cost {
                    let _ = write!(self.usage, " · cost {:.2} {}", cost.amount, cost.currency);
                }
            }
            _ => {}
        }
        // From the end: walking all it said at each chunk would take the square of its length.
        let from = said.char_indices().nth_back(TAIL - 1).map_or(0, |c| c.0);
        (self.tail, self.cut) = (said[from..].to_owned(), from > 0);
    }

    /// Whether a tool call it reported still runs, so silence is not a stall.
    pub fn busy(&self) -> bool {
        let running = |s| matches!(s, None | Some(ToolStatus::Pending | ToolStatus::InProgress));
        self.calls.iter().any(|c| running(c.status))
    }

    /// Its line in `ps`.
    pub fn line(&self, n: u64) -> String {
        let seconds = jiff::Timestamp::now().as_second() - self.since.as_second();
        let age = match seconds.max(0) {
            s if s < 120 => format!("{s}s"),
            s if s < 7200 => format!("{}m", s / 60),
            s => format!("{}h", s / 3600),
        };
        let (title, state, plan) = (&self.title, self.state.name(), &self.plan);
        let mut line = format!("a{n} \"{title}\" {state} {age}");
        if !plan.is_empty() {
            let done = plan.iter().filter(|s| s.status == StepStatus::Completed);
            let _ = write!(line, " plan {}/{}", done.count(), plan.len());
        }
        let _ = write!(line, " · for {}", self.to);
        line
    }

    /// Where it is while it works or waits for an answer, for the `ps` list: the step of its plan it is on, its
    /// latest tool call and the end of what it said.
    pub fn progress(&self) -> Option<String> {
        if !matches!(self.state, State::Working | State::InputRequired) {
            return None;
        }
        if self.quarantine {
            return Some(PRIVATE.into());
        }
        let (mut parts, plan) = (Vec::new(), &self.plan);
        if let Some(step) = plan.iter().find(|s| s.status == StepStatus::InProgress) {
            parts.push(format!("step: {}", brief(&step.content, false)));
        }
        if let Some(call) = self.calls.back() {
            let title = brief(call.title.as_deref().unwrap_or("a tool call"), false);
            parts.push(format!("tool: {title} ({})", status(call)));
        }
        if !self.tail.trim().is_empty() {
            parts.push(format!("said: \"{}\"", brief(&self.tail, true)));
        }
        (!parts.is_empty()).then(|| parts.join(" · "))
    }

    /// Everything `ps(id)` shows of agent `n`; `result` says whether a turn of it has left its result file.
    pub fn detail(&self, n: u64, result: bool) -> String {
        let (line, profile, agent) = (self.line(n), &self.profile, &self.agent);
        let mut text = format!("{line}\nprofile {profile}, agent {agent}{}", self.usage);
        if self.quarantine {
            return format!("{text}\n{PRIVATE}");
        }
        for step in &self.plan {
            let mark = match step.status {
                StepStatus::Completed => "x",
                StepStatus::InProgress => ">",
                StepStatus::Pending => " ",
            };
            let _ = write!(text, "\n[{mark}] {}", step.content);
        }
        for call in &self.calls {
            let title = call.title.as_deref().unwrap_or("a tool call");
            let _ = write!(text, "\ntool: {title} ({})", status(call));
        }
        if !self.tail.is_empty() {
            let mark = if self.cut { "…" } else { "" };
            let _ = write!(text, "\nlast words: {mark}{}", self.tail);
        }
        let _ = write!(text, "\ntranscript log/agents/a{n}.jsonl");
        // Only files that exist: a path to a result not yet written was read, and failed, before an answer.
        if result {
            let _ = write!(text, ", last result log/agents/a{n}.result.md");
        }
        let _ = write!(text, ", working directory workspace/a{n}/");
        text
    }

    /// Its frame for observers.
    pub fn frame(&self, seq: u64, n: u64) -> HubFrame {
        HubFrame::Agent {
            seq,
            id: format!("a{n}"),
            title: self.title.clone(),
            state: self.state.name(),
            to: self.to.clone(),
            plan: self.plan.clone(),
            tail: self.tail.clone(),
        }
    }
}

/// A call's state as `ps` names it.
fn status(call: &ToolCall) -> &'static str {
    match call.status {
        None | Some(ToolStatus::Pending) => "pending",
        Some(ToolStatus::InProgress) => "running",
        Some(ToolStatus::Completed) => "completed",
        Some(ToolStatus::Failed) => "failed",
    }
}

/// Text on one line within `BRIEF` characters: its start, or with `end` its end.
fn brief(text: &str, end: bool) -> String {
    let line = text.split_whitespace().collect::<Vec<_>>().join(" ");
    let count = line.chars().count();
    if count <= BRIEF {
        return line;
    }
    match end {
        true => format!("…{}", line.chars().skip(count - BRIEF).collect::<String>()),
        false => format!("{}…", line.chars().take(BRIEF).collect::<String>()),
    }
}
