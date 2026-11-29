use serde_json::json;

use super::{Stream, body};
use crate::http::Decode;
use crate::sse::Decoder;
use crate::{
    Effort, ErrorKind, Event, Message, Outcome, Part, Reply, Request, Role, StopReason, ToolCall,
    ToolSpec, Usage,
};

const THINKING_TOOL: &str = include_str!("../../tests/data/anthropic-thinking-tool.sse");

fn decode(body: &str) -> (Vec<Event>, StopReason) {
    let mut sse = Decoder::default();
    let mut stream = Stream::default();
    let mut out = Vec::new();
    for event in sse.feed(body.as_bytes()) {
        if let Some(reason) = stream.event(&event, &mut out) {
            return (out, reason);
        }
    }
    let cut = || crate::http::error(true, "the stream ended before the reply did".into());
    let reason = stream.end(&mut out).unwrap_or_else(cut);
    (out, reason)
}

fn stream(events: &[&str]) -> String {
    events
        .iter()
        .map(|data| format!("data: {data}\n\n"))
        .collect()
}

fn read_call() -> ToolCall {
    ToolCall {
        id: "toolu_01".into(),
        name: "read".into(),
        args: json!({"path": "notes.txt"}),
        signature: None,
    }
}

fn request(messages: Vec<Message>) -> Request {
    Request {
        model: "claude-haiku-5-5".into(),
        system: String::new(),
        tools: vec![],
        tool_choice: Default::default(),
        messages,
        effort: None,
        max_tokens: 1000,
    }
}

#[test]
fn thinking_text_and_a_streamed_call_decode_in_order() {
    let (events, reason) = decode(THINKING_TOOL);
    assert_eq!(
        events,
        vec![
            Event::ThinkingDelta {
                text: "The owner wants ".into()
            },
            Event::ThinkingDelta {
                text: "the notes.".into()
            },
            Event::Signature {
                signature: "EqQBCkYIBhgCKkBz".into()
            },
            Event::TextDelta {
                text: "Let me ".into()
            },
            Event::TextDelta {
                text: "look.".into()
            },
            Event::ToolCall(read_call()),
            Event::Usage(Usage {
                input: 12,
                output: 42,
                cache_read: 0,
                cache_write: 1500
            }),
        ]
    );
    assert_eq!(reason, StopReason::ToolUse);
}

#[test]
fn the_reply_goes_back_block_for_block() {
    let mut reply = Reply::default();
    decode(THINKING_TOOL)
        .0
        .into_iter()
        .for_each(|e| reply.push(e));
    let body = body(&request(vec![Message {
        role: Role::Assistant,
        parts: reply.parts,
    }]));
    assert_eq!(
        body["messages"],
        json!([{"role": "assistant", "content": [
            {"type": "thinking", "thinking": "The owner wants the notes.", "signature": "EqQBCkYIBhgCKkBz"},
            {"type": "text", "text": "Let me look."},
            {"type": "tool_use", "id": "toolu_01", "name": "read", "input": {"path": "notes.txt"}},
        ]}])
    );
}

#[test]
fn redacted_reasoning_and_the_output_cap() {
    let body = stream(&[
        r#"{"type":"message_start","message":{"usage":{"input_tokens":5,"output_tokens":1}}}"#,
        r#"{"type":"content_block_start","index":0,"content_block":{"type":"redacted_thinking","data":"EmwKAhgB"}}"#,
        r#"{"type":"content_block_stop","index":0}"#,
        r#"{"type":"content_block_start","index":1,"content_block":{"type":"text","text":""}}"#,
        r#"{"type":"content_block_delta","index":1,"delta":{"type":"text_delta","text":"Partial"}}"#,
        r#"{"type":"content_block_stop","index":1}"#,
        r#"{"type":"message_delta","delta":{"stop_reason":"max_tokens"},"usage":{"output_tokens":10}}"#,
        r#"{"type":"message_stop"}"#,
    ]);
    let (events, reason) = decode(&body);
    assert_eq!(
        events,
        vec![
            Event::Redacted {
                data: "EmwKAhgB".into()
            },
            Event::TextDelta {
                text: "Partial".into()
            },
            Event::Usage(Usage {
                input: 5,
                output: 10,
                ..Usage::default()
            }),
        ]
    );
    assert_eq!(reason, StopReason::Length);
}

#[test]
fn an_overload_mid_stream_is_retryable_and_a_cut_stream_too() {
    let overloaded = stream(&[
        r#"{"type":"message_start","message":{"usage":{"input_tokens":5}}}"#,
        r#"{"type":"error","error":{"type":"overloaded_error","message":"Overloaded"}}"#,
    ]);
    let StopReason::Error(error) = decode(&overloaded).1 else {
        panic!("an error")
    };
    assert_eq!(error.kind, ErrorKind::Retryable { after_ms: None });
    assert!(error.message.contains("Overloaded"));
    let cut = stream(&[r#"{"type":"message_start","message":{"usage":{}}}"#]);
    let StopReason::Error(error) = decode(&cut).1 else {
        panic!("an error")
    };
    assert_eq!(error.kind, ErrorKind::Retryable { after_ms: None });
}

#[test]
fn the_body_marks_the_prefix_and_follows_the_tail() {
    let mut request = request(vec![
        Message {
            role: Role::User,
            parts: vec![Part::Text {
                text: "What do my notes say?".into(),
            }],
        },
        Message {
            role: Role::Assistant,
            parts: vec![
                Part::Thinking {
                    text: String::new(),
                    signature: Some("EqQB".into()),
                },
                Part::Thinking {
                    text: "from Gemini".into(),
                    signature: Some(r#"{"google":{"thought_signature":"x"}}"#.into()),
                },
                Part::Thinking {
                    text: "unsigned".into(),
                    signature: None,
                },
                Part::Redacted {
                    data: "EmwK".into(),
                },
                Part::Text {
                    text: String::new(),
                },
                Part::ToolCall(read_call()),
                Part::ToolCall(ToolCall {
                    id: "toolu_02".into(),
                    name: "read".into(),
                    args: json!("{\"path\": \"lo"),
                    signature: None,
                }),
            ],
        },
        Message {
            role: Role::User,
            parts: vec![
                Part::ToolResult {
                    call_id: "toolu_01".into(),
                    text: "Buy milk.".into(),
                    outcome: Outcome::Ok,
                },
                Part::ToolResult {
                    call_id: "toolu_02".into(),
                    text: "The call was cut off.".into(),
                    outcome: Outcome::Error,
                },
                Part::Image {
                    mime: "image/png".into(),
                    path: png(),
                },
                Part::Image {
                    mime: "image/png".into(),
                    path: "/gone.png".into(),
                },
                Part::Image {
                    mime: "image/png".into(),
                    path: png(),
                },
            ],
        },
        Message {
            role: Role::Assistant,
            parts: vec![Part::Thinking {
                text: "dropped".into(),
                signature: None,
            }],
        },
    ]);
    request.system = "You are bot.".into();
    request.tools = vec![ToolSpec {
        name: "read".into(),
        description: "Read a file.".into(),
        schema: json!({"type": "object"}),
    }];
    request.effort = Some(Effort::Xhigh);
    assert_eq!(
        body(&request),
        json!({
            "model": "claude-haiku-5-5",
            "max_tokens": 1000,
            "cache_control": {"type": "ephemeral"},
            "stream": true,
            "system": [{"type": "text", "text": "You are bot.", "cache_control": {"type": "ephemeral"}}],
            "tools": [{"name": "read", "description": "Read a file.", "input_schema": {"type": "object"}}],
            "output_config": {"effort": "xhigh"},
            "messages": [
                {"role": "user", "content": [{"type": "text", "text": "What do my notes say?"}]},
                {"role": "assistant", "content": [
                    {"type": "thinking", "thinking": "", "signature": "EqQB"},
                    {"type": "redacted_thinking", "data": "EmwK"},
                    {"type": "tool_use", "id": "toolu_01", "name": "read", "input": {"path": "notes.txt"}},
                    {"type": "tool_use", "id": "toolu_02", "name": "read", "input": {}},
                ]},
                {"role": "user", "content": [
                    {"type": "tool_result", "tool_use_id": "toolu_01", "content": "Buy milk.", "is_error": false},
                    {"type": "tool_result", "tool_use_id": "toolu_02", "content": "The call was cut off.", "is_error": true},
                    {"type": "image", "source": {"type": "base64", "media_type": "image/png", "data": "iVBO"}},
                    {"type": "text", "text": "[image /gone.png not sent with this request; `read` it to see it again]"},
                    {"type": "text", "text": format!("[image {}: the same as above]", png().display())},
                ]},
            ],
        })
    );
}

#[test]
fn a_thinking_block_without_a_signature_adds_none() {
    let body = stream(&[
        r#"{"type":"message_start","message":{"usage":{"input_tokens":1}}}"#,
        r#"{"type":"content_block_start","index":0,"content_block":{"type":"thinking","thinking":"","signature":""}}"#,
        r#"{"type":"content_block_delta","index":0,"delta":{"type":"thinking_delta","thinking":"hm"}}"#,
        r#"{"type":"content_block_stop","index":0}"#,
        r#"{"type":"message_delta","delta":{"stop_reason":"end_turn"},"usage":{"output_tokens":2}}"#,
        r#"{"type":"message_stop"}"#,
    ]);
    let (events, reason) = decode(&body);
    assert!(
        !events.iter().any(|e| matches!(e, Event::Signature { .. })),
        "{events:?}"
    );
    assert_eq!(reason, StopReason::End);
}

#[test]
fn tools_off_keeps_them_shown_but_forbids_calls() {
    let mut request = request(vec![]);
    request.tools = vec![ToolSpec {
        name: "read".into(),
        description: "Read a file.".into(),
        schema: json!({"type": "object"}),
    }];
    request.tool_choice = crate::ToolChoice::Off;
    assert_eq!(body(&request)["tool_choice"], json!({"type": "none"}));
    request.tool_choice = crate::ToolChoice::Auto;
    assert!(body(&request).get("tool_choice").is_none());
    // Current models refuse `any` while they think, so a required call goes as `auto`.
    request.tool_choice = crate::ToolChoice::Required;
    assert!(body(&request).get("tool_choice").is_none());
}

#[test]
fn effort_none_is_the_lowest_effort() {
    let mut request = request(vec![]);
    request.effort = Some(Effort::None);
    assert_eq!(body(&request)["output_config"], json!({"effort": "low"}));
}

/// A file of the three bytes that are `iVBO` in base64.
fn png() -> std::path::PathBuf {
    let path = std::env::temp_dir().join(format!("llm-anthropic-{}.png", std::process::id()));
    std::fs::write(&path, [0x89, b'P', b'N']).unwrap();
    path
}
