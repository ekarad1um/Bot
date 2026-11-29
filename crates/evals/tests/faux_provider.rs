//! The faux provider replays its script, records requests, honours cancellation and keeps the one-stop contract.

use evals::faux_provider::{FauxProvider, Reply};
use llm::{ErrorKind, Event, Provider, Request, StopReason};
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

fn request(text: &str) -> Request {
    Request {
        model: "faux".into(),
        system: String::new(),
        tools: vec![],
        tool_choice: Default::default(),
        messages: vec![llm::Message {
            role: llm::Role::User,
            parts: vec![llm::Part::Text { text: text.into() }],
        }],
        effort: None,
        max_tokens: 1024,
    }
}

async fn drain(mut rx: mpsc::Receiver<Event>) -> Vec<Event> {
    let mut events = Vec::new();
    while let Some(event) = rx.recv().await {
        events.push(event);
    }
    events
}

fn stop_reason(events: &[Event]) -> &StopReason {
    let stops = events
        .iter()
        .filter(|e| matches!(e, Event::Stop { .. }))
        .count();
    assert_eq!(stops, 1, "exactly one stop: {events:?}");
    match events.last() {
        Some(Event::Stop { reason }) => reason,
        other => panic!("the stop must come last, got {other:?}"),
    }
}

#[tokio::test]
async fn replays_in_order_and_records_requests() {
    let faux = FauxProvider::new([
        Reply::tool("c1", "read", serde_json::json!({"path": "a.md"})),
        Reply::text("done"),
    ]);
    let first = drain(faux.stream(request("one"), CancellationToken::new())).await;
    assert_eq!(stop_reason(&first), &StopReason::ToolUse);
    assert!(
        matches!(&first[0], Event::ToolCall(call) if call.name == "read" && call.args["path"] == "a.md")
    );
    let second = drain(faux.stream(request("two"), CancellationToken::new())).await;
    assert_eq!(
        second[0],
        Event::TextDelta {
            text: "done".into()
        }
    );
    assert_eq!(stop_reason(&second), &StopReason::End);
    let asked: Vec<_> = faux
        .requests()
        .into_iter()
        .map(|r| r.messages[0].parts[0].clone())
        .collect();
    assert_eq!(
        asked,
        [
            llm::Part::Text { text: "one".into() },
            llm::Part::Text { text: "two".into() }
        ]
    );
}

#[tokio::test]
async fn cancel_stops_a_hanging_stream() {
    let hanging = Reply {
        events: vec![Event::TextDelta { text: "par".into() }],
        delay_ms: 0,
        hang: true,
    };
    let faux = FauxProvider::new([hanging]);
    let cancel = CancellationToken::new();
    let mut rx = faux.stream(request("x"), cancel.clone());
    assert_eq!(
        rx.recv().await,
        Some(Event::TextDelta { text: "par".into() })
    );
    cancel.cancel();
    let rest = drain(rx).await;
    assert_eq!(
        rest,
        [Event::Stop {
            reason: StopReason::Cancelled
        }]
    );
}

#[tokio::test]
async fn cancel_interrupts_a_slow_stream() {
    let slow = Reply {
        delay_ms: 10_000,
        ..Reply::text("never")
    };
    let faux = FauxProvider::new([slow]);
    let cancel = CancellationToken::new();
    let rx = faux.stream(request("x"), cancel.clone());
    cancel.cancel();
    let events = tokio::time::timeout(std::time::Duration::from_secs(2), drain(rx))
        .await
        .expect("cancel is prompt");
    assert_eq!(
        events,
        [Event::Stop {
            reason: StopReason::Cancelled
        }]
    );
}

#[tokio::test]
async fn an_exhausted_script_is_a_fatal_error() {
    let faux = FauxProvider::new([]);
    let events = drain(faux.stream(request("x"), CancellationToken::new())).await;
    match stop_reason(&events) {
        StopReason::Error(error) => assert_eq!(error.kind, ErrorKind::Fatal),
        other => panic!("expected an error, got {other:?}"),
    }
}

#[tokio::test]
async fn scripts_parse_from_json() {
    let script = r#"[
        {"events": [
            {"type": "thinking_delta", "text": "hmm"},
            {"type": "text_delta", "text": "hi"},
            {"type": "usage", "input": 10, "output": 2, "cache_read": 0, "cache_write": 0},
            {"type": "stop", "reason": "length"}
        ], "delay_ms": 1},
        {"events": [
            {"type": "stop", "reason": {"error": {"kind": {"retryable": {"after_ms": 1000}}, "message": "429"}}}
        ]}
    ]"#;
    let replies: Vec<Reply> = serde_json::from_str(script).unwrap();
    let faux = FauxProvider::new(replies);
    let first = drain(faux.stream(request("x"), CancellationToken::new())).await;
    assert_eq!(first.len(), 4);
    assert_eq!(stop_reason(&first), &StopReason::Length);
    let second = drain(faux.stream(request("y"), CancellationToken::new())).await;
    match stop_reason(&second) {
        StopReason::Error(error) => assert_eq!(
            error.kind,
            ErrorKind::Retryable {
                after_ms: Some(1000)
            }
        ),
        other => panic!("expected a retryable error, got {other:?}"),
    }
}
