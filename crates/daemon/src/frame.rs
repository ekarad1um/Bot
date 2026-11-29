//! The hub's WebSocket frames, protocol v1.

use serde::{Deserialize, Serialize};

#[cfg(test)]
mod tests;

/// A frame from a channel.
#[derive(Clone, Debug, PartialEq, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub enum ClientFrame {
    /// The first frame. The hub replays what the channel missed after `resume`.
    Hello {
        /// The last `seq` the channel saw.
        resume: Option<u64>,
        /// What the channel can do, such as `speech`.
        #[serde(default)]
        caps: Vec<String>,
        /// URI schemes it serves.
        #[serde(default)]
        mounts: Vec<String>,
    },
    /// Someone said something.
    Input(Input),
    /// Stop a turn's output now.
    Interrupt {
        /// The turn.
        turn: u64,
        /// What the owner heard before it stopped.
        heard: Option<Heard>,
    },
    /// A control-plane command, answered without the model.
    Command {
        /// Its name, such as `/stop`.
        name: String,
        /// Its arguments.
        #[serde(default)]
        args: String,
    },
    /// The owner is about to speak: typing, speech onset or the wake word. A hint to warm the cache.
    Presence {
        /// What they are doing.
        state: Activity,
    },
    /// What a held mark holds, from a program the mark names in `by`, such as a mood engine.
    Hold {
        /// The mark.
        mark: String,
        /// One of its values.
        value: String,
    },
}

/// What a `presence` frame says the owner is doing.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "snake_case")]
pub enum Activity {
    /// About to say something.
    Active,
}

/// An input, as a channel sends it.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(deny_unknown_fields)]
pub struct Input {
    /// The channel's id for it; a repeat within ten minutes is dropped.
    pub id: String,
    /// Who said it.
    #[serde(default)]
    pub from: Who,
    /// What was said.
    pub parts: Vec<WirePart>,
    /// The medium the reply goes out in, when it differs from the channel's.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub medium: Option<Medium>,
}

/// How a reply reaches the owner, which decides how it is written.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "snake_case")]
pub enum Medium {
    /// Spoken: short sentences, no markup.
    Speech,
    /// Chat: concise Markdown.
    #[default]
    Chat,
    /// Mail: complete sentences with a greeting and a sign-off.
    Mail,
}

/// What the main agent is doing in a turn, or `idle`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "snake_case")]
pub enum Phase {
    /// No turn runs.
    #[default]
    Idle,
    /// A model call is out, and nothing has come back.
    Waiting,
    /// Reasoning streams.
    Thinking,
    /// Words stream.
    Replying,
    /// Tools run.
    Acting,
}

/// Work of the main agent's that can overlap a turn.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "snake_case")]
pub enum Work {
    /// A checkpoint is made.
    Checkpoint,
    /// The dream runs.
    Dream,
}

impl Medium {
    /// Its name in event headers.
    pub fn name(self) -> &'static str {
        match self {
            Medium::Speech => "speech",
            Medium::Chat => "chat",
            Medium::Mail => "mail",
        }
    }
}

impl Input {
    /// Its text, without images.
    pub fn text(&self) -> String {
        let text = self.parts.iter().filter_map(|part| match part {
            WirePart::Text(text) => Some(text.as_str()),
            WirePart::Image { .. } => None,
        });
        text.collect::<Vec<_>>().join("\n")
    }
}

/// Who said something, as the channel reports it.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(deny_unknown_fields)]
pub struct Who {
    /// The conversation within the channel, such as a chat id.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub conv: Option<String>,
    /// The speaker, when it is not the owner.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub user: Option<String>,
    /// Whether the owner said it. What anyone else says is logged, and the model is not shown it.
    #[serde(default)]
    pub owner: bool,
}

/// What the owner heard before an interrupt.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(deny_unknown_fields)]
pub struct Heard {
    /// The text as far as it was heard.
    pub text: String,
    /// How much of the audio played, in milliseconds.
    #[serde(default)]
    pub ms: u64,
}

/// One piece of a message on the wire: `{"text": …}` or `{"image": {"mime": …, "data": …}}`. The hub keeps an
/// image in `inbox/`, and records and echoes it by `path` instead.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "snake_case")]
pub enum WirePart {
    /// Text.
    Text(String),
    /// An image.
    Image {
        /// Its media type.
        mime: String,
        /// Its bytes, base64, as a channel sends them; empty once kept.
        #[serde(default, skip_serializing_if = "String::is_empty")]
        data: String,
        /// Where the hub keeps it, under `$BOT_HOME`. Only the hub sets it.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        path: Option<String>,
    },
}

/// A frame from the hub. Every one carries `seq`: durable events number themselves, and streamed
/// output carries the number of the last durable event, so replay never needs it.
// A field left out when empty is marked `default`, as a reader takes it: the WebUI's types then say optional.
#[derive(Clone, Debug, PartialEq, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum HubFrame {
    /// The answer to `hello`.
    Ready {
        /// The latest `seq`.
        seq: u64,
        /// The channel, as the hub knows it from its token.
        channel: String,
        /// The agent's name.
        agent: String,
        /// Whether incognito is on.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        incognito: bool,
    },
    /// Incognito went on or off, for observers' timelines.
    Incognito {
        /// Its number.
        seq: u64,
        /// Whether it is on now.
        on: bool,
    },
    /// An input from any channel, for observers.
    Input {
        /// Its number.
        seq: u64,
        /// When it was said, in RFC 3339 (UTC).
        ts: String,
        /// The channel it came from.
        channel: String,
        /// The input.
        #[serde(flatten)]
        input: Input,
    },
    /// A turn started.
    Turn {
        /// Its number, which is also its id.
        seq: u64,
        /// When it started, in RFC 3339 (UTC).
        ts: String,
        /// The turn.
        turn: u64,
        /// What started it.
        cause: Cause,
        /// Its reply route.
        to: String,
    },
    /// Inputs joined a turn: the ones it started with, then steers as they join, so a timeline can quote
    /// what its reply answers.
    Joined {
        /// The number of the message that carries them.
        seq: u64,
        /// The turn.
        turn: u64,
        /// The inputs' numbers.
        inputs: Vec<u64>,
    },
    /// Streamed output.
    Delta {
        /// The last durable number.
        seq: u64,
        /// The turn.
        turn: u64,
        /// Tool batches before it; a new segment is not an end.
        seg: u32,
        /// `text`, or `thinking` for observers.
        kind: &'static str,
        /// The new output.
        text: String,
    },
    /// A message of a turn as the log holds it, for observers: what the model thought, said and called, in
    /// order, or how its calls ended. What streamed of it gives way to this.
    Step {
        /// Its message's number.
        seq: u64,
        /// The turn.
        turn: u64,
        /// Its pieces.
        parts: Vec<Shown>,
    },
    /// A complete message: one the main agent sent with `message`, or a command's answer.
    Message {
        /// Its record's number, or the last durable number for an answer.
        seq: u64,
        /// The turn that sent it.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        turn: Option<u64>,
        /// Its route, or `*`.
        to: String,
        /// What it says.
        parts: Vec<WirePart>,
    },
    /// The end of a turn. Exactly one per turn.
    Done {
        /// Its number.
        seq: u64,
        /// The turn.
        turn: u64,
        /// `completed`, `interrupted`, `cancelled`, `limit` or `error`.
        reason: String,
        /// The whole reply, for channels that do not stream.
        text: String,
    },
    /// A subagent's digest, for observers.
    Agent {
        /// Its record's number, or the last durable number while it streams.
        seq: u64,
        /// Its id.
        id: String,
        /// Its title.
        title: String,
        /// `working`, `input_required`, `idle`, `closed` or `failed`.
        state: &'static str,
        /// The route its events go to.
        #[serde(rename = "for")]
        to: String,
        /// Its plan, when it reports one.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        plan: Vec<acp::wire::Step>,
        /// The end of what it is saying.
        #[serde(default, skip_serializing_if = "String::is_empty")]
        tail: String,
    },
    /// Liveness, so a channel can tell slow from stuck.
    Status {
        /// The last durable number.
        seq: u64,
        /// `retry` or `queued`.
        kind: &'static str,
        /// The turn, when there is one.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        turn: Option<u64>,
        /// Milliseconds until it moves on, when known.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        eta: Option<u64>,
    },
    /// What the main agent is doing, to every channel as it changes.
    State {
        /// The last durable number.
        seq: u64,
        /// The turn, while one runs.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        turn: Option<u64>,
        /// What it is doing in it.
        now: Phase,
        /// What runs beside any turn.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        background: Vec<Work>,
        /// What each held mark holds, such as the mood.
        #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
        held: std::collections::BTreeMap<String, String>,
    },
    /// A refused frame, or a broken connection.
    Error {
        /// The last durable number.
        seq: u64,
        /// A stable code, such as `bad_frame`.
        code: &'static str,
        /// What went wrong.
        message: String,
        /// Whether the hub closes the connection.
        fatal: bool,
    },
}

/// One piece of a `step`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "snake_case")]
pub enum Shown {
    /// What the model thought.
    Thinking(String),
    /// What it said.
    Text(String),
    /// A call it made.
    Call {
        /// The call's id.
        id: String,
        /// The tool.
        name: String,
        /// Its arguments, shortened.
        brief: String,
    },
    /// A call's end.
    Ended {
        /// The call's id.
        id: String,
        /// Whether it worked.
        ok: bool,
        /// Its result, shortened.
        brief: String,
    },
}

/// What started a turn.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct Cause {
    /// `input`, `agent` for an agent's event, or `resume` after a restart.
    pub kind: String,
    /// The input's id, the agent's id, or the resumed turn.
    #[serde(rename = "ref")]
    pub reference: String,
}
