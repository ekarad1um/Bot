//! What this client sends, and what it reads, against ACP's own JSON schema: `schema/v1/schema.json` at tag
//! `schema-v1.31.0` of github.com/agentclientprotocol/agent-client-protocol (sha256 e747a7be…ae21), under
//! the Apache License 2.0 in `schema/LICENSE`.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use acp::wire::{
    Content, Cost, Form, McpServer, Notification, PermissionRequest, Question, Step, StepStatus,
    ToolCall, ToolKind, ToolStatus, Update,
};
use acp::{Agent, Rpc};
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

fn schema() -> Value {
    serde_json::from_str(include_str!("schema/schema-v1.31.0.json")).expect("the schema is JSON")
}

/// Fails the test unless `value` satisfies the definition `name`.
#[track_caller]
fn valid(root: &Value, name: &str, value: &Value) {
    let definition = &root["$defs"][name];
    assert!(!definition.is_null(), "no definition {name}");
    if let Err(problem) = check(root, definition, value, name) {
        panic!("{problem}\nin {value:#}");
    }
}

/// [`valid`], and every key must be one the definition declares somewhere: a typo in what we send is not.
#[track_caller]
fn sent(root: &Value, name: &str, value: &Value) {
    valid(root, name, value);
    let mut stray = Vec::new();
    undeclared(root, &root["$defs"][name], value, name, &mut stray);
    assert!(stray.is_empty(), "undeclared {stray:?} in {value:#}");
}

/// The part of JSON Schema 2020-12 that ACP's schema uses. Annotations and `format` are not checked.
fn check(root: &Value, schema: &Value, value: &Value, at: &str) -> Result<(), String> {
    let fail = |why: String| Err(format!("{at}: {why}"));
    if let Some(target) = schema.get("$ref") {
        check(root, resolve(root, target), value, at)?;
    }
    if let Some(types) = schema.get("type") {
        let types: Vec<&str> = match types {
            Value::Array(types) => types.iter().filter_map(Value::as_str).collect(),
            one => one.as_str().into_iter().collect(),
        };
        if !types.iter().any(|t| is(t, value)) {
            return fail(format!("not {types:?}"));
        }
    }
    if schema.get("const").is_some_and(|c| c != value) {
        return fail(format!("not {}", schema["const"]));
    }
    if let Some(options) = schema["enum"].as_array().filter(|o| !o.contains(value)) {
        return fail(format!("not one of {options:?}"));
    }
    if let Some(object) = value.as_object() {
        let required = schema["required"].as_array().into_iter().flatten();
        if let Some(missing) = required
            .filter_map(Value::as_str)
            .find(|r| !object.contains_key(*r))
        {
            return fail(format!("`{missing}` is missing"));
        }
        for (key, item) in object {
            let at = format!("{at}.{key}");
            match (
                schema["properties"].get(key),
                schema.get("additionalProperties"),
            ) {
                (Some(property), _) => check(root, property, item, &at)?,
                (None, Some(Value::Bool(false))) => return Err(format!("{at}: not allowed")),
                (None, Some(extra @ Value::Object(_))) => check(root, extra, item, &at)?,
                (None, _) => {}
            }
        }
    }
    if let (Some(items), Some(array)) = (schema.get("items"), value.as_array()) {
        for (n, item) in array.iter().enumerate() {
            check(root, items, item, &format!("{at}[{n}]"))?;
        }
    }
    if let Some(n) = value.as_f64() {
        let below = schema["minimum"].as_f64().is_some_and(|min| n < min);
        if below || schema["maximum"].as_f64().is_some_and(|max| n > max) {
            return fail(format!("{n} is out of range"));
        }
    }
    if let (Some(min), Some(text)) = (schema["minLength"].as_u64(), value.as_str())
        && (text.chars().count() as u64) < min
    {
        return fail(format!("shorter than {min}"));
    }
    for branch in schema["allOf"].as_array().into_iter().flatten() {
        check(root, branch, value, at)?;
    }
    if let Some(branches) = schema["anyOf"].as_array() {
        let failures: Vec<String> = branches
            .iter()
            .filter_map(|b| check(root, b, value, at).err())
            .collect();
        if failures.len() == branches.len() {
            return fail(format!(
                "matches no branch of anyOf: {}",
                failures.join(" | ")
            ));
        }
    }
    if let Some(branches) = schema["oneOf"].as_array() {
        let matched = branches
            .iter()
            .filter(|b| check(root, b, value, at).is_ok())
            .count();
        if matched != 1 {
            return fail(format!("matches {matched} branches of oneOf"));
        }
    }
    if schema
        .get("not")
        .is_some_and(|not| check(root, not, value, at).is_ok())
    {
        return fail("matches `not`".to_owned());
    }
    Ok(())
}

fn resolve<'a>(root: &'a Value, target: &Value) -> &'a Value {
    let pointer = target.as_str().and_then(|t| t.strip_prefix('#'));
    let pointer = pointer.expect("only local references");
    root.pointer(pointer)
        .unwrap_or_else(|| panic!("no {pointer}"))
}

fn is(kind: &str, value: &Value) -> bool {
    match kind {
        "null" => value.is_null(),
        "boolean" => value.is_boolean(),
        "integer" => value.is_i64() || value.is_u64(),
        "number" => value.is_number(),
        "string" => value.is_string(),
        "array" => value.is_array(),
        "object" => value.is_object(),
        other => panic!("type {other}"),
    }
}

/// What a schema declares, through `$ref` and every branch: each property's schemas, the item schemas, and
/// whether it allows keys it does not name.
#[derive(Default)]
struct Declared {
    properties: BTreeMap<String, Vec<Value>>,
    items: Vec<Value>,
    open: bool,
}

fn declared(root: &Value, schema: &Value, into: &mut Declared) {
    if let Some(target) = schema.get("$ref") {
        declared(root, resolve(root, target), into);
    }
    for (name, property) in schema["properties"].as_object().into_iter().flatten() {
        into.properties
            .entry(name.clone())
            .or_default()
            .push(property.clone());
    }
    into.items.extend(schema.get("items").cloned());
    into.open |= matches!(
        schema.get("additionalProperties"),
        Some(Value::Object(_) | Value::Bool(true))
    );
    for key in ["allOf", "anyOf", "oneOf"] {
        for branch in schema[key].as_array().into_iter().flatten() {
            declared(root, branch, into);
        }
    }
}

fn undeclared(root: &Value, schema: &Value, value: &Value, at: &str, stray: &mut Vec<String>) {
    let mut known = Declared::default();
    declared(root, schema, &mut known);
    for (key, item) in value.as_object().into_iter().flatten() {
        match known.properties.get(key) {
            Some(schemas) => undeclared(
                root,
                &json!({"anyOf": schemas}),
                item,
                &format!("{at}.{key}"),
                stray,
            ),
            None if known.open || key == "_meta" => {}
            None => stray.push(format!("{at}.{key}")),
        }
    }
    for item in value.as_array().into_iter().flatten() {
        undeclared(
            root,
            &json!({"anyOf": known.items}),
            item,
            &format!("{at}[]"),
            stray,
        );
    }
}

#[test]
fn the_checker_refuses_what_the_schema_refuses() {
    let root = schema();
    let prompt = json!({"sessionId": "s1", "prompt": [{"type": "text", "text": "hi"}]});
    valid(&root, "PromptRequest", &prompt);
    let broken = [
        ("PromptRequest", json!({"sessionId": "s1"})),
        (
            "PromptRequest",
            json!({"sessionId": "s1", "prompt": [{"type": "txt", "text": "hi"}]}),
        ),
        ("ToolKind", json!("exec")),
        ("PromptResponse", json!({"stopReason": "done"})),
        ("ProtocolVersion", json!(70000)),
    ];
    for (name, value) in broken {
        assert!(
            check(&root, &root["$defs"][name], &value, name).is_err(),
            "{name} took {value}"
        );
    }
    let mut stray = Vec::new();
    let typo = json!({"sessionId": "s1", "prompt": [], "promt": []});
    undeclared(
        &root,
        &root["$defs"]["PromptRequest"],
        &typo,
        "PromptRequest",
        &mut stray,
    );
    assert_eq!(stray, ["PromptRequest.promt"]);
}

/// A fake agent on an in-memory pipe: it records every message and answers each request from `answers`.
fn fake(answers: Vec<(&'static str, Value)>) -> (Rpc, Arc<Mutex<Vec<Value>>>) {
    let (client, agent) = tokio::io::duplex(1 << 16);
    let (read, write) = tokio::io::split(client);
    // This agent sends nothing on its own, so what would arrive unasked can be dropped.
    let (rpc, _) = Rpc::start(read, write);
    let seen = Arc::new(Mutex::new(Vec::new()));
    let record = seen.clone();
    tokio::spawn(async move {
        let (read, mut write) = tokio::io::split(agent);
        let mut lines = BufReader::new(read).lines();
        while let Ok(Some(line)) = lines.next_line().await {
            let message: Value = serde_json::from_str(&line).expect("the client sends JSON");
            record.lock().unwrap().push(message.clone());
            let (Some(id), Some(method)) = (message.get("id"), message["method"].as_str()) else {
                continue;
            };
            let answer = answers
                .iter()
                .find(|(m, _)| *m == method)
                .map(|(_, a)| a.clone());
            let reply = json!({"jsonrpc": "2.0", "id": id, "result": answer.unwrap_or(json!({}))});
            write
                .write_all(format!("{reply}\n").as_bytes())
                .await
                .unwrap();
        }
    });
    (rpc, seen)
}

#[tokio::test]
async fn what_we_send_matches_the_schema() {
    let root = schema();
    let hello = json!({
        "protocolVersion": 1,
        "agentCapabilities": {
            "mcpCapabilities": {"http": true},
            "sessionCapabilities": {"systemPrompt": {}, "close": {}},
        },
        "agentInfo": {"name": "fake", "version": "1.0"},
        "_meta": {"steering": {"supported": true}},
    });
    valid(&root, "InitializeResponse", &hello);
    let answers = vec![
        ("initialize", hello),
        ("session/new", json!({"sessionId": "s1"})),
        ("session/set_config_option", json!({"configOptions": []})),
        ("session/prompt", json!({"stopReason": "end_turn"})),
        ("_session/steering", json!({"outcome": "injected"})),
    ];
    let (rpc, seen) = fake(answers);
    let agent = Agent::initialize(rpc).await.unwrap();
    let mcp = [
        McpServer::Stdio {
            name: "calendar".into(),
            command: vec!["calendar-mcp".into(), "--read-only".into()],
            env: vec![("TOKEN".into(), "t".into())],
        },
        McpServer::Http {
            name: "search".into(),
            url: "http://127.0.0.1:9/mcp".into(),
        },
    ];
    let session = agent
        .new_session(Path::new("/w/a1"), &mcp, Some("End with the result."))
        .await
        .unwrap();
    assert_eq!(session.session_id, "s1");
    agent.set_option("s1", "mode", "default").await.unwrap();
    agent.prompt("s1", "Find flights.").await.unwrap();
    agent.steer("s1", "Only Haneda.").await.unwrap();
    agent.cancel("s1").await.unwrap();
    agent.close("s1").await.unwrap();
    let messages = loop {
        let messages = seen.lock().unwrap().clone();
        if messages.len() == 7 {
            break messages;
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    };
    let definitions = [
        ("initialize", "InitializeRequest"),
        ("session/new", "NewSessionRequest"),
        ("session/set_config_option", "SetSessionConfigOptionRequest"),
        ("session/prompt", "PromptRequest"),
        ("session/cancel", "CancelNotification"),
        ("session/close", "CloseSessionRequest"),
    ];
    for message in &messages {
        assert_eq!(message["jsonrpc"], "2.0");
        let method = message["method"].as_str().unwrap();
        match definitions.iter().find(|(m, _)| *m == method) {
            Some((_, definition)) => sent(&root, definition, &message["params"]),
            // An extension, so not in the schema.
            None => assert_eq!(method, "_session/steering"),
        }
    }
    assert_eq!(
        messages[0]["params"]["clientCapabilities"],
        json!({"elicitation": {"form": {}}})
    );
    assert_eq!(messages[1]["params"]["systemPrompt"]["mode"], "append");
    let steer = &messages[4]["params"];
    assert_eq!(steer["_meta"]["steering"]["idleBehavior"], "promptRequired");
}

#[tokio::test]
async fn an_agent_that_does_not_speak_v1_is_refused() {
    let (rpc, _) = fake(vec![("initialize", json!({"protocolVersion": 2}))]);
    let Err(error) = Agent::initialize(rpc).await else {
        panic!("a v2 agent was accepted");
    };
    assert!(error.message.contains("ACP 2"), "{error}");
}

#[tokio::test]
async fn instructions_wait_for_the_first_prompt_when_the_agent_takes_no_system_prompt() {
    let root = schema();
    let hello = json!({"protocolVersion": 1});
    let (rpc, seen) = fake(vec![
        ("initialize", hello),
        ("session/new", json!({"sessionId": "s1"})),
    ]);
    let agent = Agent::initialize(rpc).await.unwrap();
    assert!(!agent.can.system_prompt && !agent.can.steering && !agent.can.close);
    agent
        .new_session(Path::new("/w/a1"), &[], Some("End with the result."))
        .await
        .unwrap();
    let new = seen.lock().unwrap()[1].clone();
    sent(&root, "NewSessionRequest", &new["params"]);
    assert!(new["params"].get("systemPrompt").is_none(), "{new}");
}

#[test]
fn what_agents_send_parses() {
    let root = schema();
    let text = |text: &str| Content::Text { text: text.into() };
    let call = ToolCall {
        tool_call_id: "t1".into(),
        title: Some("Read notes".into()),
        kind: Some(ToolKind::Read),
        status: Some(ToolStatus::Pending),
        locations: Some(vec![acp::wire::Location {
            path: "/w/notes.txt".into(),
        }]),
    };
    let done = ToolCall {
        title: None,
        kind: None,
        status: Some(ToolStatus::Completed),
        locations: None,
        ..call.clone()
    };
    let samples = [
        (
            json!({"sessionUpdate": "agent_message_chunk", "content": {"type": "text", "text": "Hel"}}),
            Update::AgentMessageChunk {
                content: text("Hel"),
            },
        ),
        (
            json!({"sessionUpdate": "agent_thought_chunk", "content": {"type": "text", "text": "hmm"}}),
            Update::Other,
        ),
        (
            json!({"sessionUpdate": "agent_message_chunk",
                   "content": {"type": "image", "data": "AAAA", "mimeType": "image/png"}}),
            Update::AgentMessageChunk {
                content: Content::Other,
            },
        ),
        (
            json!({"sessionUpdate": "tool_call", "toolCallId": "t1", "title": "Read notes", "kind": "read",
                   "status": "pending", "locations": [{"path": "/w/notes.txt"}]}),
            Update::ToolCall(call),
        ),
        (
            json!({"sessionUpdate": "tool_call_update", "toolCallId": "t1", "status": "completed"}),
            Update::ToolCallUpdate(done),
        ),
        (
            json!({"sessionUpdate": "plan", "entries": [
                {"content": "Search", "priority": "high", "status": "completed"},
                {"content": "Book", "priority": "medium", "status": "pending"}]}),
            Update::Plan {
                entries: vec![
                    Step {
                        content: "Search".into(),
                        status: StepStatus::Completed,
                    },
                    Step {
                        content: "Book".into(),
                        status: StepStatus::Pending,
                    },
                ],
            },
        ),
        (
            json!({"sessionUpdate": "usage_update", "used": 12000, "size": 200000,
                   "cost": {"amount": 0.12, "currency": "USD"}}),
            Update::UsageUpdate {
                used: 12000,
                size: 200000,
                cost: Some(Cost {
                    amount: 0.12,
                    currency: "USD".into(),
                }),
            },
        ),
        (
            json!({"sessionUpdate": "session_info_update", "title": "Tokyo flights"}),
            Update::Other,
        ),
        (
            json!({"sessionUpdate": "available_commands_update", "availableCommands": []}),
            Update::Other,
        ),
    ];
    for (update, expected) in samples {
        let notification = json!({"sessionId": "s1", "update": update});
        valid(&root, "SessionNotification", &notification);
        let parsed: Notification = serde_json::from_value(notification).unwrap();
        assert_eq!(parsed.update, expected);
    }

    let permission = json!({
        "sessionId": "s1",
        "toolCall": {"toolCallId": "t2", "title": "Edit plan.md", "kind": "edit",
                     "locations": [{"path": "/w/plan.md", "line": 3}]},
        "options": [
            {"optionId": "a1", "name": "Allow", "kind": "allow_once"},
            {"optionId": "a2", "name": "Always", "kind": "allow_always"},
            {"optionId": "r1", "name": "Reject", "kind": "reject_once"},
        ],
    });
    valid(&root, "RequestPermissionRequest", &permission);
    let parsed: PermissionRequest = serde_json::from_value(permission).unwrap();
    assert_eq!(parsed.tool_call.kind, Some(ToolKind::Edit));
    assert_eq!(parsed.options.len(), 3);

    let question = json!({
        "sessionId": "s1", "mode": "form", "message": "Which airport?",
        "requestedSchema": {"type": "object", "properties": {
            "airport": {"type": "string", "oneOf": [{"const": "HND", "title": "Haneda"},
                                                    {"const": "NRT", "title": "Narita"}]}},
            "required": ["airport"]},
    });
    valid(&root, "CreateElicitationRequest", &question);
    let parsed: Question = serde_json::from_value(question).unwrap();
    assert_eq!(
        (parsed.mode.as_str(), parsed.message.as_str()),
        ("form", "Which airport?")
    );
}

#[test]
fn our_answers_match_the_schema() {
    let root = schema();
    let workspace = canonical_temp("schema-answers");
    let request: PermissionRequest = serde_json::from_value(json!({
        "sessionId": "s1",
        "toolCall": {"toolCallId": "t1", "kind": "read",
                     "locations": [{"path": workspace.join("notes.txt")}]},
        "options": [{"optionId": "a1", "name": "Allow", "kind": "allow_once"},
                    {"optionId": "r1", "name": "Reject", "kind": "reject_once"}],
    }))
    .unwrap();
    let answer = acp::answer(
        &request,
        &[ToolKind::Read],
        std::slice::from_ref(&workspace),
    );
    sent(&root, "RequestPermissionResponse", &answer);
    assert_eq!(answer["outcome"]["optionId"], "a1");

    let form: Form = serde_json::from_value(json!({"properties": {
        "airport": {"type": "string", "oneOf": [{"const": "HND", "title": "Haneda"}]}}}))
    .unwrap();
    let accepted = form.fill("haneda").unwrap();
    sent(&root, "CreateElicitationResponse", &accepted);
    assert_eq!(accepted["content"], json!({"airport": "HND"}));
    sent(&root, "CreateElicitationResponse", &Form::decline());
}

fn canonical_temp(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("acp-{name}-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    dir.canonicalize().unwrap()
}
