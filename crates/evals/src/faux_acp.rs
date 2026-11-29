//! The script of `faux-acp`, the scripted ACP agent, shared with the scenarios that carry one.

use serde::{Deserialize, Serialize};
use serde_json::Value;

/// What the agent does: one list of steps per prompt, in order.
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Script {
    /// The steps of each turn.
    pub turns: Vec<Vec<Step>>,
    /// Whether it advertises `_session/steering`; pi's adapter does not.
    #[serde(default = "yes")]
    pub steering: bool,
    /// Whether it takes a system prompt; pi's adapter does not.
    #[serde(default = "yes")]
    pub system_prompt: bool,
    /// Whether it offers a thinking level, as pi's and Claude's adapters do.
    #[serde(default = "yes")]
    pub thought_level: bool,
    /// Text sent as an agent message just after `session/new` answers, outside any turn, as pi's adapter does.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub banner: Option<String>,
    /// How long it takes to answer a steer during a turn, as an agent deep in a call may; none, at once.
    /// Late, it refuses one whose turn ended meanwhile.
    #[serde(default, skip_serializing_if = "none")]
    pub steer_after_ms: u64,
}

fn yes() -> bool {
    true
}

fn none(ms: &u64) -> bool {
    *ms == 0
}

/// One step of a turn.
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Step {
    /// Send `session/update` with this `update` object.
    Update(Value),
    /// Send this text as an agent message chunk.
    Say(String),
    /// Wait this many milliseconds.
    Sleep(u64),
    /// Ask permission for this `ToolCallUpdate`, offering all four option kinds, and wait for the answer.
    Permission(Value),
    /// Ask permission for `tool_call` and, only if it is allowed, run this shell command to its end: an agent
    /// that keeps to the answer, so what it did shows on the disk.
    Act {
        /// The `ToolCallUpdate` asked about.
        tool_call: Value,
        /// The command.
        run: String,
    },
    /// Send the value of this environment variable as an agent message chunk.
    SayEnv(String),
    /// Ask a form question (`message`, `requestedSchema`) and wait for the answer.
    Ask(Value),
    /// Wait until the client cancels.
    Hang,
    /// Start this shell command in the background, as an agent's tool would, and go on. It stays in the
    /// agent's process group, and outlives the agent unless that group is killed.
    Run(String),
    /// Write this line to stderr.
    Stderr(String),
    /// Exit at once with this status.
    Crash(i32),
    /// End the turn with a JSON-RPC error that carries this message.
    Fail(String),
    /// End the turn with this stop reason.
    Stop(String),
}
