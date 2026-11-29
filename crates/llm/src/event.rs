//! What a call streams back. Errors are events too, so the stream itself never fails.

use serde::{Deserialize, Serialize};

/// One item of a call's output stream.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Event {
    /// Visible text.
    TextDelta {
        /// The new text.
        text: String,
    },
    /// Reasoning text.
    ThinkingDelta {
        /// The new text.
        text: String,
    },
    /// An opaque token closing the reasoning before it, or the reply when there was none: Anthropic's
    /// thinking signature, Gemini's thought signature. Sent back unchanged.
    Signature {
        /// The token.
        signature: String,
    },
    /// Reasoning the provider encrypted. Sent back unchanged.
    Redacted {
        /// The encrypted reasoning.
        data: String,
    },
    /// A complete tool call. Dialects assemble streamed arguments before emitting it.
    ToolCall(ToolCall),
    /// Token counts so far. The last one wins: some providers repeat usage on every chunk.
    Usage(Usage),
    /// An attempt failed before any text or call; the slot tries again, on the same model or its fallback.
    /// The reasoning streamed before it is void.
    Retry {
        /// The model of the next attempt.
        model: String,
        /// The wait before it, in milliseconds.
        after_ms: u64,
        /// What failed.
        error: String,
    },
    /// The end of the call. Exactly one, always last.
    Stop {
        /// Why it ended.
        reason: StopReason,
    },
}

/// A call the model made.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ToolCall {
    /// The provider's id for the call.
    pub id: String,
    /// The tool's name.
    pub name: String,
    /// The arguments, as parsed JSON.
    pub args: serde_json::Value,
    /// An opaque token that must be sent back with the call, such as Gemini's thought signature.
    pub signature: Option<String>,
}

/// Token counts for one call.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Usage {
    /// Input tokens not read from the cache.
    pub input: u32,
    /// Output tokens, reasoning included.
    pub output: u32,
    /// Input tokens read from the cache.
    pub cache_read: u32,
    /// Input tokens written to the cache.
    pub cache_write: u32,
}

/// Why a call ended.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StopReason {
    /// The model finished.
    End,
    /// The model called tools and waits for their results.
    ToolUse,
    /// The output cap cut the reply.
    Length,
    /// The model declined.
    Refusal,
    /// The caller cancelled.
    Cancelled,
    /// The provider or the transport failed.
    Error(ProviderError),
}

/// A failed call, typed by what the caller should do about it.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ProviderError {
    /// Whether to retry.
    pub kind: ErrorKind,
    /// What went wrong, for logs and the owner.
    pub message: String,
}

/// What the caller should do about an error.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ErrorKind {
    /// Try again, after the delay if the provider gave one.
    Retryable {
        /// The provider's `retry-after`, in milliseconds.
        after_ms: Option<u64>,
    },
    /// The request outgrew the model's window: it passes only with less in it.
    Overflow,
    /// Do not retry this request.
    Fatal,
}
