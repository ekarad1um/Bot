//! What the caller asks for, before a dialect turns it into a provider's wire format.

use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use crate::event::ToolCall;

/// One model call.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Request {
    /// The provider's model id.
    pub model: String,
    /// The system prompt: the frozen prefix.
    pub system: String,
    /// The tools offered, in a fixed order so the prefix stays cached.
    pub tools: Vec<ToolSpec>,
    /// Whether the model may call them.
    pub tool_choice: ToolChoice,
    /// The conversation so far.
    pub messages: Vec<Message>,
    /// How hard the model should think, where the provider supports it.
    pub effort: Option<Effort>,
    /// The output cap. Zero asks only to warm the cache.
    pub max_tokens: u32,
}

impl Request {
    /// Every text the request shows the model that the model did not write as a call: the system prompt,
    /// and each message's words and tool results.
    pub fn texts(&mut self) -> impl Iterator<Item = &mut String> {
        let parts = self.messages.iter_mut().flat_map(|m| &mut m.parts);
        let texts = parts.filter_map(|part| match part {
            Part::Text { text } | Part::ToolResult { text, .. } => Some(text),
            _ => None,
        });
        std::iter::once(&mut self.system).chain(texts)
    }
}

/// Whether the model may call the tools it is shown.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ToolChoice {
    /// The model decides.
    #[default]
    Auto,
    /// The model must call a tool.
    Required,
    /// The model must answer in text. Anthropic keeps the tools in the prompt with `tool_choice: none`; the
    /// `openai` dialect leaves them out, because Gemini does not always honour `none`.
    Off,
}

/// A tool the model may call.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ToolSpec {
    /// The name the model calls it by.
    pub name: String,
    /// What it does, for the model.
    pub description: String,
    /// JSON Schema for its arguments.
    pub schema: serde_json::Value,
}

/// One turn of the conversation.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Message {
    /// Who said it.
    pub role: Role,
    /// What was said, in order.
    pub parts: Vec<Part>,
}

/// The speaker of a message.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Role {
    /// Events, owner input and tool results.
    User,
    /// The model.
    Assistant,
}

/// One piece of a message.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Part {
    /// Plain text.
    Text {
        /// The text.
        text: String,
    },
    /// An image in a file, read when a request is sent.
    Image {
        /// Its media type.
        mime: String,
        /// Its file.
        path: PathBuf,
    },
    /// The model's reasoning, passed back unchanged. The text may be empty: some providers return only the signature.
    Thinking {
        /// The visible reasoning text.
        text: String,
        /// The provider's signature over it, if any.
        signature: Option<String>,
    },
    /// Reasoning the provider encrypted, passed back unchanged.
    Redacted {
        /// The encrypted reasoning.
        data: String,
    },
    /// A call the model made.
    ToolCall(ToolCall),
    /// The answer to a call.
    ToolResult {
        /// The call this answers.
        call_id: String,
        /// The result text, or the error the model should read.
        text: String,
        /// Whether the call failed.
        outcome: Outcome,
    },
}

/// Whether a tool call succeeded, as the model is told.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Outcome {
    /// The call did what it was asked.
    Ok,
    /// The call failed; the text says why.
    Error,
}

/// Reasoning effort, least first, mapped by each dialect to what its provider accepts.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Effort {
    /// No reasoning where the provider allows it; elsewhere its lowest level.
    None,
    /// Fastest with reasoning.
    Low,
    /// Balanced.
    Medium,
    /// Thorough.
    High,
    /// More thorough, where offered.
    Xhigh,
    /// The most the provider allows.
    Max,
}
