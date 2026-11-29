//! The `openai` dialect: Chat Completions over server-sent events.
//!
//! Provider fields the dialect does not know, such as Gemini's `extra_content` with its thought signature,
//! are kept verbatim as signatures and sent back unchanged.

#[cfg(test)]
mod tests;

use serde_json::{Value, json};
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

use crate::http::{self, Decode};
use crate::image::{self, Images};
use crate::{
    Effort, Event, Message, Part, Provider, Request, Role, StopReason, ToolCall, ToolChoice, Usage,
};

/// A Chat Completions endpoint under a base URL such as `https://api.openai.com/v1`: OpenAI, and the many
/// servers that copy its API.
pub(crate) struct OpenAi {
    pub(crate) base: String,
    pub(crate) api_key: String,
}

impl Provider for OpenAi {
    fn stream(&self, request: Request, cancel: CancellationToken) -> mpsc::Receiver<Event> {
        let client = match http::client() {
            Ok(client) => client,
            Err(reason) => return http::stopped(reason),
        };
        // These providers cache prefixes by themselves, so warming only opens the connection.
        if request.max_tokens == 0 {
            let models = client
                .get(format!("{}/models", self.base))
                .bearer_auth(&self.api_key);
            return http::spawn_once(models, |_| None, cancel);
        }
        let request = client
            .post(format!("{}/chat/completions", self.base))
            .bearer_auth(&self.api_key)
            .header("content-type", "application/json")
            .body(body(&request).to_string());
        http::spawn(request, Stream::default(), cancel)
    }
}

fn body(request: &Request) -> Value {
    let mut messages = Vec::new();
    if !request.system.is_empty() {
        messages.push(json!({"role": "system", "content": request.system}));
    }
    let mut images = image::inline(&request.messages, image::BUDGET);
    for message in &request.messages {
        match message.role {
            Role::User => user(message, &mut images, &mut messages),
            Role::Assistant => messages.extend(assistant(message)),
        }
    }
    let mut body = json!({
        "model": request.model,
        "messages": messages,
        "stream": true,
        "stream_options": {"include_usage": true},
        "max_completion_tokens": request.max_tokens,
    });
    if !request.tools.is_empty() && request.tool_choice != ToolChoice::Off {
        let tools = request.tools.iter().map(|tool| {
            json!({"type": "function", "function": {
                "name": tool.name,
                "description": tool.description,
                "parameters": tool.schema,
            }})
        });
        body["tools"] = tools.collect();
        if request.tool_choice == ToolChoice::Required {
            body["tool_choice"] = "required".into();
        }
    }
    if let Some(effort) = request.effort {
        body["reasoning_effort"] = json!(effort.min(Effort::Xhigh));
    }
    body
}

/// Tool results become `tool` messages, which must come first; the rest becomes one `user` message.
fn user(message: &Message, images: &mut Images, out: &mut Vec<Value>) {
    let mut content = Vec::new();
    for part in &message.parts {
        match part {
            Part::ToolResult { call_id, text, .. } => {
                out.push(json!({"role": "tool", "tool_call_id": call_id, "content": text}));
            }
            Part::Text { text } => content.push(json!({"type": "text", "text": text})),
            Part::Image { mime, path } => content.push(image::show(images, path, |data| {
                let url = format!("data:{mime};base64,{data}");
                json!({"type": "image_url", "image_url": {"url": url}})
            })),
            Part::Thinking { .. } | Part::Redacted { .. } | Part::ToolCall(_) => {}
        }
    }
    let content = match content.as_slice() {
        [] => return,
        [only] if only["type"] == "text" => only["text"].clone(),
        _ => content.into(),
    };
    out.push(json!({"role": "user", "content": content}));
}

/// Text is joined; reasoning is dropped, except a signature this dialect produced, which goes back as it came.
fn assistant(message: &Message) -> Option<Value> {
    let (mut text, mut calls, mut extra) = (String::new(), Vec::new(), None);
    for part in &message.parts {
        match part {
            Part::Text { text: t } => text.push_str(t),
            Part::ToolCall(call) => calls.push(tool_call(call)),
            Part::Thinking {
                signature: Some(signature),
                ..
            } => extra = serde_json::from_str::<Value>(signature).ok(),
            _ => {}
        }
    }
    // Nothing to say, as reasoning alone leaves it: left out, as the anthropic dialect does, for servers
    // refuse an assistant message with neither content nor calls.
    if text.is_empty() && calls.is_empty() {
        return None;
    }
    let content = (!text.is_empty()).then_some(text);
    let mut message = json!({"role": "assistant", "content": content});
    if !calls.is_empty() {
        message["tool_calls"] = calls.into();
    }
    if let Some(extra) = extra {
        message["extra_content"] = extra;
    }
    Some(message)
}

fn tool_call(call: &ToolCall) -> Value {
    let arguments = match &call.args {
        Value::String(unparsed) => unparsed.clone(),
        args => args.to_string(),
    };
    let mut value = json!({
        "id": call.id,
        "type": "function",
        "function": {"name": call.name, "arguments": arguments},
    });
    if let Some(Ok(extra)) = call.signature.as_deref().map(serde_json::from_str) {
        value["extra_content"] = extra;
    }
    value
}

/// The reading of one response.
#[derive(Debug, Default)]
struct Stream {
    calls: Vec<Pending>,
    usage: Option<Usage>,
    finish: Option<String>,
}

/// A tool call whose arguments may still be arriving.
#[derive(Debug, Default)]
struct Pending {
    index: Option<u64>,
    id: String,
    name: String,
    args: String,
    extra: Option<Value>,
}

impl Decode for Stream {
    fn event(&mut self, data: &str, out: &mut Vec<Event>) -> Option<StopReason> {
        if data == "[DONE]" {
            return Some(self.finish(out));
        }
        let chunk = match http::parse(data, "chunk") {
            Ok(chunk) => chunk,
            Err(reason) => return Some(reason),
        };
        if let Some(error) = chunk.get("error") {
            return Some(stream_error(error));
        }
        if let Some(usage) = chunk.get("usage").filter(|u| u.is_object()) {
            self.usage = Some(usage_of(usage));
        }
        let choice = chunk["choices"].get(0)?;
        let delta = &choice["delta"];
        if let Some(text) = delta["content"].as_str().filter(|t| !t.is_empty()) {
            out.push(Event::TextDelta { text: text.into() });
        }
        // DeepSeek, Qwen and vLLM say `reasoning_content`; OpenRouter says `reasoning`, and newer vLLM both,
        // with the same text, so the first is taken.
        let said = |key: &str| delta[key].as_str().filter(|t| !t.is_empty());
        if let Some(text) = said("reasoning_content").or_else(|| said("reasoning")) {
            out.push(Event::ThinkingDelta { text: text.into() });
        }
        for call in delta["tool_calls"].as_array().into_iter().flatten() {
            self.call(call);
        }
        let signature = delta.get("extra_content").map(Value::to_string);
        out.extend(signature.map(|signature| Event::Signature { signature }));
        if let Some(reason) = choice["finish_reason"].as_str() {
            self.finish = Some(reason.into());
        }
        None
    }

    fn end(&mut self, out: &mut Vec<Event>) -> Option<StopReason> {
        // Some servers end with the finish reason and no `[DONE]`.
        self.finish.is_some().then(|| self.finish(out))
    }

    fn held(&mut self) -> Option<Usage> {
        self.usage.take()
    }
}

impl Stream {
    /// OpenAI streams a call's arguments in pieces under one `index`; Gemini sends whole calls without one.
    fn call(&mut self, call: &Value) {
        let index = call["index"].as_u64();
        let open = |p: &Pending| index.is_some() && p.index == index;
        let position = self.calls.iter().position(open).unwrap_or_else(|| {
            self.calls.push(Pending {
                index,
                ..Pending::default()
            });
            self.calls.len() - 1
        });
        let pending = &mut self.calls[position];
        if let Some(id) = call["id"].as_str() {
            id.clone_into(&mut pending.id);
        }
        let function = &call["function"];
        if pending.name.is_empty() {
            pending.name = function["name"].as_str().unwrap_or_default().into();
        }
        match &function["arguments"] {
            Value::String(piece) => pending.args.push_str(piece),
            Value::Null => {}
            whole => pending.args.push_str(&whole.to_string()),
        }
        if let Some(extra) = call.get("extra_content") {
            pending.extra = Some(extra.clone());
        }
    }

    /// Tool use is read from the calls: Gemini says `stop` after calling a tool.
    fn finish(&mut self, out: &mut Vec<Event>) -> StopReason {
        let called = !self.calls.is_empty();
        for (n, pending) in self.calls.drain(..).enumerate() {
            let id = match pending.id.as_str() {
                "" => format!("call_{n}"),
                _ => pending.id,
            };
            out.push(Event::ToolCall(ToolCall {
                id,
                name: pending.name,
                args: http::args(pending.args),
                signature: pending.extra.map(|extra| extra.to_string()),
            }));
        }
        out.extend(self.usage.take().map(Event::Usage));
        match self.finish.as_deref() {
            Some("length") => StopReason::Length,
            Some("content_filter") => StopReason::Refusal,
            _ if called => StopReason::ToolUse,
            _ => StopReason::End,
        }
    }
}

/// Usage in OpenAI's shape. Output is taken from the total where there is one, since Gemini leaves its
/// reasoning out of `completion_tokens`.
fn usage_of(usage: &Value) -> Usage {
    let count = |value: &Value| value.as_u64().unwrap_or(0);
    let prompt = count(&usage["prompt_tokens"]);
    let cached = count(&usage["prompt_tokens_details"]["cached_tokens"]);
    let completion = count(&usage["completion_tokens"]);
    let total = count(&usage["total_tokens"]);
    let output = total.saturating_sub(prompt).max(completion);
    let clamp = |n: u64| u32::try_from(n).unwrap_or(u32::MAX);
    Usage {
        input: clamp(prompt.saturating_sub(cached)),
        output: clamp(output),
        cache_read: clamp(cached),
        cache_write: 0,
    }
}

fn stream_error(error: &Value) -> StopReason {
    let code = error["code"]
        .as_u64()
        .or_else(|| error["code"].as_str()?.parse().ok())
        .unwrap_or(0);
    // OpenRouter names the kind in `code`, as a word.
    let busy = code == 429
        || code >= 500
        || matches!(
            error["type"].as_str().or(error["code"].as_str()),
            Some("server_error" | "rate_limit_error" | "overloaded_error")
        );
    let said = error["message"].as_str().map(str::to_owned);
    let message = said.unwrap_or_else(|| error.to_string());
    http::error(busy, format!("stream error: {message}"))
}
