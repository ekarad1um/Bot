//! The `anthropic` dialect: Messages over server-sent events, with cache breakpoints.

#[cfg(test)]
mod tests;

use serde_json::{Value, json};
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

use crate::http::{self, Decode};
use crate::image::{self, Images};
use crate::{
    Effort, Event, Message, Outcome, Part, Provider, Request, Role, StopReason, ToolCall,
    ToolChoice, Usage,
};

/// The API version sent with every request.
const VERSION: &str = "2026-10-21";

/// A Messages endpoint under a base URL such as `https://api.anthropic.com`: Anthropic, and servers that
/// copy its API.
pub(crate) struct Anthropic {
    pub(crate) base: String,
    pub(crate) api_key: String,
}

impl Provider for Anthropic {
    /// `max_tokens: 0` only writes the cache: the API runs the prefill and answers at once, without streaming.
    fn stream(&self, request: Request, cancel: CancellationToken) -> mpsc::Receiver<Event> {
        let client = match http::client() {
            Ok(client) => client,
            Err(reason) => return http::stopped(reason),
        };
        let warm = request.max_tokens == 0;
        let request = client
            .post(format!("{}/v1/messages", self.base))
            .header("x-api-key", &self.api_key)
            .header("anthropic-version", VERSION)
            .header("content-type", "application/json")
            .body(body(&request).to_string());
        if warm {
            http::spawn_once(request, |reply| usage_of(&reply["usage"]), cancel)
        } else {
            http::spawn(request, Stream::default(), cancel)
        }
    }
}

/// The request body. One breakpoint ends the frozen prefix, and the automatic one follows the tail.
fn body(request: &Request) -> Value {
    let mut body = json!({
        "model": request.model,
        "max_tokens": request.max_tokens,
        "messages": messages(&request.messages),
    });
    // A warm-up is not streamed, and the automatic breakpoint would cache its placeholder input too.
    if request.max_tokens > 0 {
        body["cache_control"] = json!({"type": "ephemeral"});
        body["stream"] = true.into();
    }
    if !request.system.is_empty() {
        body["system"] = json!([{
            "type": "text",
            "text": request.system,
            "cache_control": {"type": "ephemeral"},
        }]);
    }
    if !request.tools.is_empty() {
        let tools = request.tools.iter().map(|tool| {
            json!({"name": tool.name, "description": tool.description, "input_schema": tool.schema})
        });
        body["tools"] = tools.collect();
        // Current models refuse a forced choice while they think: a required call is asked for by
        // the note that goes with it.
        if request.tool_choice == ToolChoice::Off {
            body["tool_choice"] = json!({"type": "none"});
        }
    }
    if let Some(effort) = request.effort {
        // Messages has no effort without reasoning; `low` is its lowest.
        body["output_config"] = json!({ "effort": effort.max(Effort::Low) });
    }
    body
}

/// The messages' blocks. An empty message is left out: the API rejects it.
fn messages(messages: &[Message]) -> Vec<Value> {
    let mut images = image::inline(messages, image::BUDGET);
    let message = |message: &Message| {
        let (role, parts) = (message.role, message.parts.iter());
        let blocks = Vec::from_iter(parts.filter_map(|part| block(role, part, &mut images)));
        (!blocks.is_empty()).then(|| json!({"role": role, "content": blocks}))
    };
    messages.iter().filter_map(message).collect()
}

fn block(role: Role, part: &Part, images: &mut Images) -> Option<Value> {
    Some(match (role, part) {
        (_, Part::Text { text }) if !text.is_empty() => json!({"type": "text", "text": text}),
        (Role::User, Part::Image { mime, path }) => image::show(images, path, |data| {
            let source = json!({"type": "base64", "media_type": mime, "data": data});
            json!({"type": "image", "source": source})
        }),
        (
            Role::User,
            Part::ToolResult {
                call_id,
                text,
                outcome,
            },
        ) => json!({
            "type": "tool_result",
            "tool_use_id": call_id,
            "content": text,
            "is_error": *outcome == Outcome::Error,
        }),
        // Unsigned reasoning cannot go back, and a signature in JSON came from the `openai` dialect.
        (
            Role::Assistant,
            Part::Thinking {
                text,
                signature: Some(signature),
            },
        ) if !signature.starts_with('{') => {
            json!({"type": "thinking", "thinking": text, "signature": signature})
        }
        (Role::Assistant, Part::Redacted { data }) => {
            json!({"type": "redacted_thinking", "data": data})
        }
        // A cut call's raw arguments are not an object, which the API requires.
        (Role::Assistant, Part::ToolCall(call)) => json!({
            "type": "tool_use",
            "id": call.id,
            "name": call.name,
            "input": if call.args.is_object() { call.args.clone() } else { json!({}) },
        }),
        _ => return None,
    })
}

/// The reading of one response.
#[derive(Debug, Default)]
struct Stream {
    blocks: Vec<Block>,
    usage: Usage,
    stop: Option<String>,
}

/// An open content block, by its index.
#[derive(Debug)]
enum Block {
    Thinking(String),
    Tool {
        id: String,
        name: String,
        json: String,
    },
    Other,
}

impl Decode for Stream {
    fn event(&mut self, data: &str, out: &mut Vec<Event>) -> Option<StopReason> {
        let event = match http::parse(data, "event") {
            Ok(event) => event,
            Err(reason) => return Some(reason),
        };
        match event["type"].as_str().unwrap_or_default() {
            "message_start" => self.count(&event["message"]["usage"]),
            "content_block_start" => self.start(&event["content_block"], out),
            "content_block_delta" => self.delta(index(&event), &event["delta"], out),
            "content_block_stop" => self.stop(index(&event), out),
            "message_delta" => {
                if let Some(reason) = event["delta"]["stop_reason"].as_str() {
                    self.stop = Some(reason.into());
                }
                self.count(&event["usage"]);
            }
            "message_stop" => {
                out.push(Event::Usage(std::mem::take(&mut self.usage)));
                return Some(match self.stop.as_deref() {
                    Some("tool_use") => StopReason::ToolUse,
                    Some("max_tokens" | "model_context_window_exceeded") => StopReason::Length,
                    Some("refusal") => StopReason::Refusal,
                    _ => StopReason::End,
                });
            }
            "error" => return Some(stream_error(&event["error"])),
            _ => {}
        }
        None
    }

    fn held(&mut self) -> Option<Usage> {
        Some(std::mem::take(&mut self.usage)).filter(|usage| *usage != Usage::default())
    }
}

impl Stream {
    fn start(&mut self, block: &Value, out: &mut Vec<Event>) {
        let text = |key: &str| block[key].as_str().filter(|t| !t.is_empty());
        let open = match block["type"].as_str().unwrap_or_default() {
            "text" => {
                out.extend(text("text").map(|text| Event::TextDelta { text: text.into() }));
                Block::Other
            }
            "thinking" => {
                out.extend(text("thinking").map(|text| Event::ThinkingDelta { text: text.into() }));
                Block::Thinking(text("signature").unwrap_or_default().into())
            }
            "redacted_thinking" => {
                let data = text("data").unwrap_or_default().into();
                out.push(Event::Redacted { data });
                Block::Other
            }
            "tool_use" => Block::Tool {
                id: text("id").unwrap_or_default().into(),
                name: text("name").unwrap_or_default().into(),
                json: String::new(),
            },
            _ => Block::Other,
        };
        self.blocks.push(open);
    }

    fn delta(&mut self, index: usize, delta: &Value, out: &mut Vec<Event>) {
        let text = |key: &str| delta[key].as_str().unwrap_or_default();
        match (text("type"), self.blocks.get_mut(index)) {
            ("text_delta", _) => out.push(Event::TextDelta {
                text: text("text").into(),
            }),
            ("thinking_delta", _) => out.push(Event::ThinkingDelta {
                text: text("thinking").into(),
            }),
            ("signature_delta", Some(Block::Thinking(signature))) => {
                signature.push_str(text("signature"));
            }
            ("input_json_delta", Some(Block::Tool { json, .. })) => {
                json.push_str(text("partial_json"));
            }
            _ => {}
        }
    }

    fn stop(&mut self, index: usize, out: &mut Vec<Event>) {
        let Some(block) = self.blocks.get_mut(index) else {
            return;
        };
        match std::mem::replace(block, Block::Other) {
            Block::Thinking(signature) if !signature.is_empty() => {
                out.push(Event::Signature { signature });
            }
            Block::Tool { id, name, json } => out.push(Event::ToolCall(ToolCall {
                id,
                name,
                args: http::args(json),
                signature: None,
            })),
            Block::Thinking(_) | Block::Other => {}
        }
    }

    /// Usage fields arrive on `message_start` and again, as running totals, on `message_delta`.
    fn count(&mut self, usage: &Value) {
        if let Some(update) = usage_of(usage) {
            let take = |new: u32, old: u32| if new > 0 { new } else { old };
            self.usage = Usage {
                input: take(update.input, self.usage.input),
                output: take(update.output, self.usage.output),
                cache_read: take(update.cache_read, self.usage.cache_read),
                cache_write: take(update.cache_write, self.usage.cache_write),
            };
        }
    }
}

fn index(event: &Value) -> usize {
    let index = event["index"].as_u64().unwrap_or(u64::MAX);
    usize::try_from(index).unwrap_or(usize::MAX)
}

fn usage_of(usage: &Value) -> Option<Usage> {
    let count = |key: &str| u32::try_from(usage[key].as_u64().unwrap_or(0)).unwrap_or(u32::MAX);
    usage.is_object().then(|| Usage {
        input: count("input_tokens"),
        output: count("output_tokens"),
        cache_read: count("cache_read_input_tokens"),
        cache_write: count("cache_creation_input_tokens"),
    })
}

/// An error sent inside the stream, such as `overloaded_error` partway through a reply.
fn stream_error(error: &Value) -> StopReason {
    let busy = matches!(
        error["type"].as_str(),
        Some("overloaded_error" | "api_error" | "rate_limit_error")
    );
    let said = error["message"].as_str().map(str::to_owned);
    let message = said.unwrap_or_else(|| error.to_string());
    http::error(busy, format!("stream error: {message}"))
}
