//! ACP v1 messages as this client reads them: only the fields the daemon uses. Anything else
//! an agent sends is ignored, and an update of a kind not used here stays only in the transcript.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

/// The protocol version this client speaks.
pub const VERSION: u16 = 1;

/// ACP's tool kinds, which permission requests carry. Strict, so a misspelt kind in a profile is an error.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ToolKind {
    /// Reading files or data.
    Read,
    /// Changing files.
    Edit,
    /// Removing files.
    Delete,
    /// Moving or renaming files.
    Move,
    /// Searching.
    Search,
    /// Running commands.
    Execute,
    /// Internal reasoning.
    Think,
    /// Retrieving from outside.
    Fetch,
    /// Changing the session's mode.
    SwitchMode,
    /// Anything else.
    Other,
}

/// A tool call's progress.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ToolStatus {
    /// Not started.
    Pending,
    /// Running.
    InProgress,
    /// Done.
    Completed,
    /// Done, and it failed.
    Failed,
}

/// A file a tool call touches.
#[derive(Clone, Debug, PartialEq, Deserialize)]
pub struct Location {
    /// Its absolute path.
    pub path: String,
}

/// A tool call, or a change to one: only the id is always there.
#[derive(Clone, Debug, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ToolCall {
    /// Its id within the session.
    pub tool_call_id: String,
    /// What it does, for people.
    pub title: Option<String>,
    /// Its kind.
    pub kind: Option<ToolKind>,
    /// Its progress.
    pub status: Option<ToolStatus>,
    /// The files it touches.
    pub locations: Option<Vec<Location>>,
}

/// A plan step's progress.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[serde(rename_all = "snake_case")]
pub enum StepStatus {
    /// Not started.
    Pending,
    /// Under way.
    InProgress,
    /// Done.
    Completed,
}

/// One step of an agent's plan.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub struct Step {
    /// What the step is.
    pub content: String,
    /// How far it is.
    pub status: StepStatus,
}

/// What a session has cost so far.
#[derive(Clone, Debug, PartialEq, Deserialize)]
pub struct Cost {
    /// The amount.
    pub amount: f64,
    /// Its ISO 4217 currency.
    pub currency: String,
}

/// A block of content. Text is read; images, audio and resources stay in the transcript.
#[derive(Clone, Debug, PartialEq, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Content {
    /// Text.
    Text {
        /// The text.
        text: String,
    },
    /// Anything else.
    #[serde(other)]
    Other,
}

/// What `session/update` reports.
#[derive(Clone, Debug, PartialEq, Deserialize)]
#[serde(tag = "sessionUpdate", rename_all = "snake_case")]
pub enum Update {
    /// Part of the agent's reply.
    AgentMessageChunk {
        /// The part.
        content: Content,
    },
    /// A new tool call.
    ToolCall(ToolCall),
    /// A change to a tool call.
    ToolCallUpdate(ToolCall),
    /// Its plan, whole.
    Plan {
        /// The steps.
        entries: Vec<Step>,
    },
    /// Its context window and spend.
    UsageUpdate {
        /// Tokens in the context window.
        used: u64,
        /// The window's size.
        size: u64,
        /// The session's cost so far.
        cost: Option<Cost>,
    },
    /// A kind the daemon does not use.
    #[serde(other)]
    Other,
}

/// A `session/update` notification.
#[derive(Clone, Debug, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Notification {
    /// The session.
    pub session_id: String,
    /// What happened.
    pub update: Update,
}

/// Why a prompt turn ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StopReason {
    /// The agent finished.
    EndTurn,
    /// Its model hit the token limit.
    MaxTokens,
    /// It hit its limit of model requests.
    MaxTurnRequests,
    /// Its model refused.
    Refusal,
    /// The client cancelled.
    Cancelled,
}

/// A choice offered with a permission request.
#[derive(Clone, Debug, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PermissionOption {
    /// What to send back to choose it.
    pub option_id: String,
    /// What it means.
    pub kind: PermissionKind,
}

/// What a permission option means.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PermissionKind {
    /// Allow this once.
    AllowOnce,
    /// Allow, and remember: never chosen, because the agent would write a rule into its own settings.
    AllowAlways,
    /// Reject this once.
    RejectOnce,
    /// Reject, and remember: never chosen.
    RejectAlways,
}

/// `session/request_permission`.
#[derive(Clone, Debug, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PermissionRequest {
    /// The session.
    pub session_id: String,
    /// The tool call that needs permission.
    pub tool_call: ToolCall,
    /// The choices.
    pub options: Vec<PermissionOption>,
}

/// `elicitation/create`: a question for the owner, which the agent waits on.
#[derive(Clone, Debug, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Question {
    /// `form`; this client offers no other mode.
    pub mode: String,
    /// The question.
    pub message: String,
    /// The fields the answer fills.
    #[serde(default)]
    pub requested_schema: Form,
}

/// The fields a form asks for.
#[derive(Clone, Debug, Default, PartialEq, Deserialize)]
pub struct Form {
    /// Each field's schema, by name.
    #[serde(default)]
    pub properties: BTreeMap<String, Value>,
}

impl Form {
    /// The `elicitation/create` result that accepts an answer.
    pub fn fill(&self, text: &str) -> Result<Value, String> {
        Ok(json!({"action": "accept", "content": self.content(text)?}))
    }

    /// The result that declines to answer.
    pub fn decline() -> Value {
        json!({"action": "decline"})
    }

    /// One field takes the text, as the option it names if it names one; several take a JSON object.
    fn content(&self, text: &str) -> Result<Value, String> {
        let mut fields = self.properties.iter();
        let (Some((name, field)), None) = (fields.next(), fields.next()) else {
            let names: Vec<&str> = self.properties.keys().map(String::as_str).collect();
            return match serde_json::from_str::<Value>(text) {
                Ok(object) if object.is_object() => Ok(object),
                _ if names.is_empty() => Ok(json!({})),
                _ => Err(format!(
                    "This form has several fields; answer with a JSON object of {}.",
                    names.join(", ")
                )),
            };
        };
        let said = text.trim();
        let value = match field["type"].as_str() {
            Some("boolean") => match said.to_lowercase().as_str() {
                "yes" | "true" | "y" => json!(true),
                "no" | "false" | "n" => json!(false),
                _ => return Err(format!("`{name}` takes yes or no.")),
            },
            Some("number" | "integer") => {
                serde_json::from_str(said).map_err(|_| format!("`{name}` takes a number."))?
            }
            Some("array") => {
                let picks = said.split(',').map(str::trim).filter(|s| !s.is_empty());
                Value::from_iter(picks.map(|s| option(&field["items"], s).unwrap_or(s)))
            }
            _ => json!(option(field, said).unwrap_or(said)),
        };
        Ok(json!({ name: value }))
    }
}

/// The option a field offers that the text names, by value or by title.
fn option<'a>(field: &'a Value, said: &str) -> Option<&'a str> {
    let named = |v: &Value| v.as_str().is_some_and(|c| c.eq_ignore_ascii_case(said));
    let list = |key: &str| field[key].as_array().into_iter().flatten();
    let titled = ["oneOf", "anyOf"].into_iter().flat_map(list);
    let value = list("enum").find(|v| named(v)).and_then(Value::as_str);
    value.or_else(|| {
        titled
            .filter(|o| named(&o["const"]) || named(&o["title"]))
            .find_map(|o| o["const"].as_str())
    })
}

/// The answer to `session/new`.
#[derive(Clone, Debug, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NewSession {
    /// The session's id.
    pub session_id: String,
    /// The settings it offers through `session/set_config_option`.
    pub config_options: Option<Vec<ConfigOption>>,
}

/// A setting a session offers.
#[derive(Clone, Debug, PartialEq, Deserialize)]
pub struct ConfigOption {
    /// Its id.
    pub id: String,
    /// `mode`, `model`, `thought_level` or another.
    pub category: Option<String>,
}

/// What a steer did (the `_session/steering` extension).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Steered {
    /// It joined the running turn.
    Injected,
    /// No turn was running and the agent started one. Not expected: we ask for `promptRequired`.
    StartedNewTurn,
    /// No turn was running; the text was not used.
    PromptRequired,
    /// It could not be applied.
    Failed,
}

/// An MCP server for the agent to run in a session.
#[derive(Clone, Debug, PartialEq)]
pub enum McpServer {
    /// A program speaking MCP on stdio.
    Stdio {
        /// Its name in the session.
        name: String,
        /// Program and arguments; never empty, which config refuses.
        command: Vec<String>,
        /// Its environment.
        env: Vec<(String, String)>,
    },
    /// A server at a URL, for agents that advertise `mcpCapabilities.http`.
    Http {
        /// Its name in the session.
        name: String,
        /// Its URL.
        url: String,
    },
}

impl McpServer {
    /// As `session/new` takes it.
    pub(crate) fn to_json(&self) -> Value {
        let pair = |(name, value): &(String, String)| json!({"name": name, "value": value});
        match self {
            McpServer::Stdio { name, command, env } => {
                let (program, args) = command
                    .split_first()
                    .expect("config refuses an empty command");
                let env: Vec<Value> = env.iter().map(pair).collect();
                json!({"name": name, "command": program, "args": args, "env": env})
            }
            McpServer::Http { name, url } => {
                json!({"type": "http", "name": name, "url": url, "headers": []})
            }
        }
    }
}
