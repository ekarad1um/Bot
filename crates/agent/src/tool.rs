//! The tool interface: what the model sees, whether a tool only looks, and how one call runs.

use std::pin::Pin;

use llm::{Outcome, Part, ToolSpec};
use serde::de::DeserializeOwned;
use serde_json::Value;
use tokio_util::sync::CancellationToken;

/// A boxed future, as tools return them.
pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// Whether a tool only looks or also changes something. Calls that look run in parallel; calls that change run
/// one at a time, in order.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Effect {
    /// Reads, lists or searches.
    Look,
    /// Writes, sends, starts or stops something.
    Change,
}

/// A tool the model can call.
pub trait Tool: Send + Sync {
    /// The name, description and argument schema the model sees.
    fn spec(&self) -> ToolSpec;
    /// Whether it only looks.
    fn effect(&self) -> Effect;
    /// Runs one call. A failure is an output too, saying what went wrong and what to try instead.
    fn call(&self, args: Value, cancel: CancellationToken) -> BoxFuture<'_, Output>;
}

/// What one call gives the model.
#[derive(Clone, Debug, PartialEq)]
pub struct Output {
    /// Whether it worked.
    pub outcome: Outcome,
    /// The result, or the error to act on.
    pub text: String,
    /// Images shown to the model after the results.
    pub images: Vec<Part>,
    /// The owner need not hear of it: an effect that worked, such as an agent started. A batch of only
    /// these ends a turn whose reply already spoke, since a second line would repeat the first.
    pub settled: bool,
    /// It shows words an untrusted source wrote, such as an agent: they taint the rest of the turn.
    pub untrusted: bool,
}

impl Output {
    /// A result.
    pub fn ok(text: impl Into<String>) -> Self {
        Output {
            outcome: Outcome::Ok,
            text: text.into(),
            images: Vec::new(),
            settled: false,
            untrusted: false,
        }
    }

    /// The same, showing an untrusted source's words if `untrusted`.
    pub fn untrusted(self, untrusted: bool) -> Self {
        Output { untrusted, ..self }
    }

    /// A failure the model reads.
    pub fn error(text: impl Into<String>) -> Self {
        Output {
            outcome: Outcome::Error,
            ..Output::ok(text)
        }
    }
}

/// A call's arguments, or the error that tells the model what was wrong with them.
pub fn args<T: DeserializeOwned>(args: Value) -> Result<T, Output> {
    serde_json::from_value(args).map_err(|e| Output::error(format!("Invalid arguments: {e}.")))
}

/// A call's body, boxed as `Tool::call` returns it. Its error is an output too, so `?` can end it early.
pub fn boxed<'a>(
    body: impl Future<Output = Result<Output, Output>> + Send + 'a,
) -> BoxFuture<'a, Output> {
    Box::pin(async move { body.await.unwrap_or_else(|output| output) })
}

/// The head of `text` within `max` bytes, cut after a line where one is near, saying how much was left out.
pub fn truncate(text: &str, max: usize) -> String {
    if text.len() <= max {
        return text.to_owned();
    }
    let mut cut = text.floor_char_boundary(max);
    if let Some(line) = text[..cut].rfind('\n').filter(|&n| n >= max / 2) {
        cut = line + 1;
    }
    let (shown, rest) = text.split_at(cut);
    format!("{shown}[{} more bytes not shown]", rest.len())
}

/// At most `chars` characters of `text`, with `…` where it was cut.
pub fn clip(text: &str, chars: usize) -> String {
    match text.char_indices().nth(chars) {
        Some((cut, _)) => format!("{}…", &text[..cut]),
        None => text.to_owned(),
    }
}
