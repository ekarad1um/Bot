//! An assistant reply, folded from the events of one call.

use crate::{Event, Part, StopReason, Usage};

/// What one call produced.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Reply {
    /// The reply's parts, in the order the model produced them.
    pub parts: Vec<Part>,
    /// The call's token counts.
    pub usage: Usage,
    /// Why the call ended, once it has.
    pub stop: Option<StopReason>,
}

impl Reply {
    /// Folds in the next event.
    pub fn push(&mut self, event: Event) {
        match event {
            Event::TextDelta { text } => match self.parts.last_mut() {
                Some(Part::Text { text: open }) => open.push_str(&text),
                _ => self.parts.push(Part::Text { text }),
            },
            Event::ThinkingDelta { text } => match self.parts.last_mut() {
                Some(Part::Thinking {
                    text: open,
                    signature: None,
                }) => open.push_str(&text),
                _ => self.parts.push(Part::Thinking {
                    text,
                    signature: None,
                }),
            },
            Event::Signature { signature } => match self.parts.last_mut() {
                Some(Part::Thinking {
                    signature: open @ None,
                    ..
                }) => *open = Some(signature),
                _ => self.parts.push(Part::Thinking {
                    text: String::new(),
                    signature: Some(signature),
                }),
            },
            Event::Redacted { data } => self.parts.push(Part::Redacted { data }),
            Event::ToolCall(call) => self.parts.push(Part::ToolCall(call)),
            Event::Usage(usage) => self.usage = usage,
            // A retry comes before any text or call: what came before it is a failed attempt's reasoning.
            Event::Retry { .. } => self.parts.clear(),
            Event::Stop { reason } => self.stop = Some(reason),
        }
    }
}
