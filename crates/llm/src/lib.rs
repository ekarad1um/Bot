//! Model calls: one provider-neutral request in, one stream of events out.

mod anthropic;
mod event;
mod gate;
mod http;
mod image;
mod openai;
mod provider;
mod reply;
mod request;
mod slot;
mod sse;

pub use event::{ErrorKind, Event, ProviderError, StopReason, ToolCall, Usage};
pub use gate::{Check, gated};
pub use provider::{Provider, STREAM_CAPACITY};
pub use reply::Reply;
pub use request::{Effort, Message, Outcome, Part, Request, Role, ToolChoice, ToolSpec};
pub use slot::{Slot, Target};

use std::sync::Arc;

/// The wire formats we implement.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Dialect {
    /// Chat Completions, under a base URL that ends in its version, such as `…/v1`.
    Openai,
    /// Messages, under a base URL without one, such as `https://api.anthropic.com`.
    Anthropic,
}

/// The provider at `base_url` that speaks `dialect`.
pub fn connect(dialect: Dialect, base_url: &str, api_key: String) -> Arc<dyn Provider> {
    let base = base_url.trim_end_matches('/').to_owned();
    match dialect {
        Dialect::Openai => Arc::new(openai::OpenAi { base, api_key }),
        Dialect::Anthropic => Arc::new(anthropic::Anthropic { base, api_key }),
    }
}
