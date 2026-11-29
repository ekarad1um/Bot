use serde_json::{Value, json};

use super::{Stream, body};
use crate::http::Decode;
use crate::sse::Decoder;
use crate::{
    Effort, ErrorKind, Event, Message, Outcome, Part, Reply, Request, Role, StopReason, ToolCall,
    ToolSpec, Usage,
};

const TOOL_CALL: &str = include_str!("../../tests/data/gemini-tool-call.sse");
const TEXT: &str = include_str!("../../tests/data/gemini-text.sse");
const TOOL_RESULT_REQUEST: &str = include_str!("../../tests/data/gemini-tool-result-request.json");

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

fn signature(text: &str) -> String {
    let start = text.find("thought_signature\":\"").expect("a signature") + 20;
    let end = start + text[start..].find('"').expect("its end");
    json!({"google": {"thought_signature": &text[start..end]}}).to_string()
}

fn user(text: &str) -> Message {
    Message {
        role: Role::User,
        parts: vec![Part::Text { text: text.into() }],
    }
}

#[test]
fn gemini_tool_call_arrives_whole_and_stops_as_tool_use() {
    let (events, reason) = decode(TOOL_CALL);
    let call = ToolCall {
        id: "call_17017270467248660946".into(),
        name: "read".into(),
        args: json!({"path": "notes.txt"}),
        signature: Some(signature(TOOL_CALL)),
    };
    let usage = Usage {
        input: 58,
        output: 16,
        ..Usage::default()
    };
    assert_eq!(events, vec![Event::ToolCall(call), Event::Usage(usage)]);
    assert_eq!(reason, StopReason::ToolUse);
}

#[test]
fn gemini_text_streams_and_keeps_the_reply_signature() {
    let (events, reason) = decode(TEXT);
    assert_eq!(
        events,
        vec![
            Event::TextDelta {
                text: "The file".into()
            },
            Event::TextDelta {
                text: " says:\n\n\"Buy milk. Call Mei on Friday.\"".into()
            },
            Event::Signature {
                signature: signature(TEXT)
            },
            Event::Usage(Usage {
                input: 93,
                output: 14,
                ..Usage::default()
            }),
        ]
    );
    assert_eq!(reason, StopReason::End);
}

#[test]
fn a_decoded_call_goes_back_as_gemini_accepted_it() {
    let mut reply = Reply::default();
    let (events, _) = decode(TOOL_CALL);
    events.into_iter().for_each(|e| reply.push(e));
    let Some(Part::ToolCall(call)) = reply.parts.first() else {
        panic!("a tool call: {reply:?}");
    };
    let request = Request {
        model: "gemini-flash-latest".into(),
        system: "You answer briefly.".into(),
        tools: vec![ToolSpec {
            name: "read".into(),
            description: "Read a text file.".into(),
            schema: json!({"type": "object", "properties": {"path": {"type": "string"}}, "required": ["path"]}),
        }],
        tool_choice: Default::default(),
        messages: vec![
            user("What does notes.txt say? Use the read tool."),
            Message {
                role: Role::Assistant,
                parts: reply.parts.clone(),
            },
            Message {
                role: Role::User,
                parts: vec![Part::ToolResult {
                    call_id: call.id.clone(),
                    text: "Buy milk. Call Mei on Friday.".into(),
                    outcome: Outcome::Ok,
                }],
            },
        ],
        effort: Some(Effort::Low),
        max_tokens: 1024,
    };
    let accepted: Value = serde_json::from_str(TOOL_RESULT_REQUEST).expect("valid JSON");
    assert_eq!(body(&request), accepted);
}

#[test]
fn the_reply_signature_goes_back_on_the_message() {
    let mut reply = Reply::default();
    decode(TEXT).0.into_iter().for_each(|e| reply.push(e));
    let request = Request {
        model: "m".into(),
        system: String::new(),
        tools: vec![],
        tool_choice: Default::default(),
        messages: vec![Message {
            role: Role::Assistant,
            parts: reply.parts,
        }],
        effort: None,
        max_tokens: 10,
    };
    let body = body(&request);
    let message = &body["messages"][0];
    assert_eq!(
        message["content"],
        "The file says:\n\n\"Buy milk. Call Mei on Friday.\""
    );
    assert_eq!(message["extra_content"].to_string(), signature(TEXT));
    assert!(body.get("tools").is_none() && body.get("reasoning_effort").is_none());
}

#[test]
fn a_reply_with_nothing_to_say_is_left_out_as_servers_refuse_it() {
    // Reasoning alone, as an interrupt leaves it, or nothing, once a new prompt strips the reasoning.
    let thought = Part::Thinking {
        text: "Hmm.".into(),
        signature: None,
    };
    let silent = |parts| Message {
        role: Role::Assistant,
        parts,
    };
    let request = Request {
        model: "m".into(),
        system: String::new(),
        tools: vec![],
        tool_choice: Default::default(),
        messages: vec![
            user("hi"),
            silent(vec![thought]),
            silent(vec![]),
            user("again"),
        ],
        effort: None,
        max_tokens: 10,
    };
    let roles: Vec<Value> = body(&request)["messages"]
        .as_array()
        .unwrap()
        .iter()
        .map(|m| m["role"].clone())
        .collect();
    assert_eq!(roles, ["user", "user"]);
}

#[test]
fn openai_calls_stream_in_pieces_by_index() {
    let body = [
        r#"{"choices":[{"delta":{"content":"Let me look."}}]}"#,
        r#"{"choices":[{"delta":{"tool_calls":[{"index":0,"id":"a","function":{"name":"read","arguments":""}}]}}]}"#,
        r#"{"choices":[{"delta":{"tool_calls":[{"index":1,"id":"b","function":{"name":"ls","arguments":"{\"pa"}}]}}]}"#,
        r#"{"choices":[{"delta":{"tool_calls":[{"index":0,"function":{"arguments":"{\"path\":\"x\"}"}}]}}]}"#,
        r#"{"choices":[{"delta":{"tool_calls":[{"index":1,"function":{"arguments":"th\":\"/\"}"}}]}}]}"#,
        r#"{"choices":[{"delta":{},"finish_reason":"tool_calls"}]}"#,
        r#"{"choices":[],"usage":{"prompt_tokens":100,"completion_tokens":20,"total_tokens":120,"prompt_tokens_details":{"cached_tokens":64}}}"#,
        "[DONE]",
    ]
    .map(|data| format!("data: {data}\n\n"))
    .concat();
    let (events, reason) = decode(&body);
    let call = |id: &str, name: &str, args| {
        Event::ToolCall(ToolCall {
            id: id.into(),
            name: name.into(),
            args,
            signature: None,
        })
    };
    assert_eq!(
        events,
        vec![
            Event::TextDelta {
                text: "Let me look.".into()
            },
            call("a", "read", json!({"path": "x"})),
            call("b", "ls", json!({"path": "/"})),
            Event::Usage(Usage {
                input: 36,
                output: 20,
                cache_read: 64,
                cache_write: 0
            }),
        ]
    );
    assert_eq!(reason, StopReason::ToolUse);
}

#[test]
fn a_cut_call_keeps_its_raw_arguments() {
    let body = concat!(
        "data: {\"choices\":[{\"delta\":{\"tool_calls\":[{\"index\":0,\"id\":\"a\",\"function\":{\"name\":\"read\",\"arguments\":\"{\\\"path\\\": \\\"lo\"}}]}}]}\n\n",
        "data: {\"choices\":[{\"delta\":{},\"finish_reason\":\"length\"}]}\n\n",
        "data: [DONE]\n\n",
    );
    let (events, reason) = decode(body);
    let Some(Event::ToolCall(call)) = events.first() else {
        panic!("a call: {events:?}");
    };
    assert_eq!(call.args, Value::String("{\"path\": \"lo".into()));
    assert_eq!(reason, StopReason::Length);
}

#[test]
fn errors_in_the_stream_are_typed() {
    let busy = decode("data: {\"error\":{\"code\":429,\"message\":\"slow down\"}}\n\n").1;
    let StopReason::Error(busy) = busy else {
        panic!("an error")
    };
    assert_eq!(busy.kind, ErrorKind::Retryable { after_ms: None });
    let bad = decode("data: {\"error\":{\"code\":400,\"message\":\"no such model\"}}\n\n").1;
    let StopReason::Error(bad) = bad else {
        panic!("an error")
    };
    assert_eq!(bad.kind, ErrorKind::Fatal);
    assert!(bad.message.contains("no such model"));
    // OpenRouter names the kind in `code`, as a word.
    let gone =
        "data: {\"error\":{\"code\":\"server_error\",\"message\":\"Provider disconnected\"}}\n\n";
    let StopReason::Error(gone) = decode(gone).1 else {
        panic!("an error")
    };
    assert_eq!(gone.kind, ErrorKind::Retryable { after_ms: None });
}

#[test]
fn reasoning_sent_under_both_names_is_taken_once() {
    // vLLM says `reasoning` and keeps `reasoning_content` as a copy of it.
    let both = "data: {\"choices\":[{\"delta\":{\"reasoning\":\"p1\",\"reasoning_content\":\"p1\"}}]}\n\n\
                data: [DONE]\n\n";
    let thought: Vec<Event> = decode(both)
        .0
        .into_iter()
        .filter(|e| matches!(e, Event::ThinkingDelta { .. }))
        .collect();
    assert_eq!(thought, [Event::ThinkingDelta { text: "p1".into() }]);
}

#[test]
fn a_stream_that_stops_early_is_retryable() {
    let (events, reason) = decode("data: {\"choices\":[{\"delta\":{\"content\":\"Hal\"}}]}\n\n");
    assert_eq!(events.len(), 1);
    let StopReason::Error(error) = reason else {
        panic!("an error")
    };
    assert_eq!(error.kind, ErrorKind::Retryable { after_ms: None });
}

#[test]
fn tool_results_come_first_and_images_ride_along() {
    let request = Request {
        model: "m".into(),
        system: "s".into(),
        tools: vec![],
        tool_choice: Default::default(),
        messages: vec![Message {
            role: Role::User,
            parts: vec![
                Part::ToolResult {
                    call_id: "a".into(),
                    text: "no such file".into(),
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
                Part::Text {
                    text: "and this?".into(),
                },
            ],
        }],
        effort: Some(Effort::Max),
        max_tokens: 10,
    };
    let body = body(&request);
    assert_eq!(
        body["messages"],
        json!([
            {"role": "system", "content": "s"},
            {"role": "tool", "tool_call_id": "a", "content": "no such file"},
            {"role": "user", "content": [
                {"type": "image_url", "image_url": {"url": "data:image/png;base64,iVBO"}},
                {"type": "text", "text": "[image /gone.png not sent with this request; `read` it to see it again]"},
                {"type": "text", "text": format!("[image {}: the same as above]", png().display())},
                {"type": "text", "text": "and this?"},
            ]},
        ])
    );
    assert_eq!(body["reasoning_effort"], "xhigh");
}

#[test]
fn whole_calls_without_an_index_stay_apart() {
    let body = [
        r#"{"choices":[{"delta":{"tool_calls":[{"id":"a","type":"function","function":{"name":"read","arguments":"{\"path\":\"x\"}"}},{"id":"b","type":"function","function":{"name":"ls","arguments":"{}"}}]}}]}"#,
        r#"{"choices":[{"delta":{"tool_calls":[{"id":"c","type":"function","function":{"name":"grep","arguments":"{\"pattern\":\"y\"}"}}]},"finish_reason":"stop"}]}"#,
        "[DONE]",
    ]
    .map(|data| format!("data: {data}\n\n"))
    .concat();
    let (events, reason) = decode(&body);
    let calls: Vec<(&str, &str)> = events
        .iter()
        .filter_map(|e| match e {
            Event::ToolCall(call) => Some((call.id.as_str(), call.name.as_str())),
            _ => None,
        })
        .collect();
    assert_eq!(calls, [("a", "read"), ("b", "ls"), ("c", "grep")]);
    assert_eq!(reason, StopReason::ToolUse);
}

#[test]
fn tools_off_leaves_them_out() {
    let mut request = Request {
        model: "m".into(),
        system: String::new(),
        tools: vec![ToolSpec {
            name: "read".into(),
            description: "Read a file.".into(),
            schema: json!({"type": "object"}),
        }],
        tool_choice: crate::ToolChoice::Off,
        messages: vec![user("hi")],
        effort: None,
        max_tokens: 10,
    };
    let off = body(&request);
    assert!(
        off.get("tools").is_none() && off.get("tool_choice").is_none(),
        "{off}"
    );
    request.tool_choice = crate::ToolChoice::Auto;
    let auto = body(&request);
    assert_eq!(auto["tools"][0]["function"]["name"], "read");
    assert!(auto.get("tool_choice").is_none(), "{auto}");
    request.tool_choice = crate::ToolChoice::Required;
    let required = body(&request);
    assert_eq!(required["tools"][0]["function"]["name"], "read");
    assert_eq!(required["tool_choice"], "required");
}

#[test]
fn effort_none_turns_reasoning_off() {
    let request = Request {
        model: "m".into(),
        system: String::new(),
        tools: vec![],
        tool_choice: Default::default(),
        messages: vec![user("hi")],
        effort: Some(Effort::None),
        max_tokens: 10,
    };
    assert_eq!(body(&request)["reasoning_effort"], "none");
}

/// A file of the three bytes that are `iVBO` in base64.
fn png() -> std::path::PathBuf {
    let path = std::env::temp_dir().join(format!("llm-openai-{}.png", std::process::id()));
    std::fs::write(&path, [0x89, b'P', b'N']).unwrap();
    path
}
