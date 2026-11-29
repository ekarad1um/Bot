//! A three-call conversation with Gemini through its OpenAI-compatible endpoint, with signatures sent back.
//! Run by hand, sparingly: `GEMINI_API_KEY=… cargo test -p llm --test live -- --ignored`.

use llm::{
    Dialect, Effort, Event, Message, Outcome, Part, Provider, Reply, Request, Role, StopReason,
    ToolSpec,
};
use serde_json::json;
use tokio_util::sync::CancellationToken;

async fn call(provider: &dyn Provider, request: &Request) -> Reply {
    let started = std::time::Instant::now();
    let mut first = None;
    let mut reply = Reply::default();
    let mut events = provider.stream(request.clone(), CancellationToken::new());
    while let Some(event) = events.recv().await {
        if first.is_none() && !matches!(event, Event::Usage(_)) {
            first = Some(started.elapsed());
        }
        reply.push(event);
    }
    eprintln!(
        "first event {:?}, total {:?}, {:?}",
        first,
        started.elapsed(),
        reply.usage
    );
    if let Some(StopReason::Error(error)) = &reply.stop {
        panic!("{error:?}");
    }
    reply
}

fn text(reply: &Reply) -> String {
    reply
        .parts
        .iter()
        .filter_map(|p| match p {
            Part::Text { text } => Some(text.as_str()),
            _ => None,
        })
        .collect()
}

fn said(role: Role, text: &str) -> Message {
    Message {
        role,
        parts: vec![Part::Text { text: text.into() }],
    }
}

#[tokio::test]
#[ignore = "calls Gemini; needs GEMINI_API_KEY"]
async fn gemini_conversation_sends_its_signatures_back() {
    let key = std::env::var("GEMINI_API_KEY").expect("GEMINI_API_KEY is set");
    let base = "https://generativelanguage.googleapis.com/v1beta/openai";
    let provider = llm::connect(Dialect::Openai, base, key);
    let mut request = Request {
        model: "gemini-flash-latest".into(),
        system: "You answer briefly.".into(),
        tools: vec![ToolSpec {
            name: "read".into(),
            description: "Read a text file.".into(),
            schema: json!({"type": "object", "properties": {"path": {"type": "string"}}, "required": ["path"]}),
        }],
        tool_choice: Default::default(),
        messages: vec![said(
            Role::User,
            "What does notes.txt say? Use the read tool.",
        )],
        effort: Some(Effort::Low),
        max_tokens: 1024,
    };

    let reply = call(&*provider, &request).await;
    assert_eq!(reply.stop, Some(StopReason::ToolUse));
    let Some(Part::ToolCall(read)) = reply.parts.iter().find(|p| matches!(p, Part::ToolCall(_)))
    else {
        panic!("a tool call: {reply:?}");
    };
    assert!(read.signature.is_some(), "Gemini signs its calls");
    let result = Part::ToolResult {
        call_id: read.id.clone(),
        text: "Buy milk. Call Mei on Friday.".into(),
        outcome: Outcome::Ok,
    };
    request.messages.push(Message {
        role: Role::Assistant,
        parts: reply.parts.clone(),
    });
    request.messages.push(Message {
        role: Role::User,
        parts: vec![result],
    });

    let reply = call(&*provider, &request).await;
    assert_eq!(reply.stop, Some(StopReason::End));
    assert!(text(&reply).contains("milk"), "{reply:?}");
    request.messages.push(Message {
        role: Role::Assistant,
        parts: reply.parts.clone(),
    });
    request
        .messages
        .push(said(Role::User, "Thanks. Who do I need to call, and when?"));

    let reply = call(&*provider, &request).await;
    assert_eq!(reply.stop, Some(StopReason::End));
    assert!(text(&reply).contains("Mei"), "{reply:?}");
}
