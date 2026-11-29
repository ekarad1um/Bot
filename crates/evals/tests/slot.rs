//! A slot retries its primary model before any output, honours the provider's delay, then falls back; and a
//! gate before a provider changes what it is asked.

use std::sync::Arc;
use std::time::Duration;

use evals::faux_provider::{FauxProvider, Reply};
use llm::{ErrorKind, Event, Provider, ProviderError, Request, Slot, StopReason, Target};
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

fn request() -> Request {
    Request {
        model: String::new(),
        system: String::new(),
        tools: vec![],
        tool_choice: Default::default(),
        messages: vec![llm::Message {
            role: llm::Role::User,
            parts: vec![llm::Part::Text { text: "hi".into() }],
        }],
        effort: None,
        max_tokens: 100,
    }
}

fn failure(kind: ErrorKind) -> Reply {
    Reply {
        events: vec![Event::Stop {
            reason: StopReason::Error(ProviderError {
                kind,
                message: "boom".into(),
            }),
        }],
        ..Reply::default()
    }
}

fn busy(after_ms: u64) -> Reply {
    failure(ErrorKind::Retryable {
        after_ms: Some(after_ms),
    })
}

fn target(provider: &Arc<FauxProvider>, model: &str) -> Target {
    Target {
        provider: provider.clone(),
        model: model.into(),
    }
}

async fn drain(mut rx: mpsc::Receiver<Event>) -> Vec<Event> {
    let mut events = Vec::new();
    while let Some(event) = rx.recv().await {
        events.push(event);
    }
    events
}

fn retry(model: &str, after_ms: u64) -> Event {
    Event::Retry {
        model: model.into(),
        after_ms,
        error: "boom".into(),
    }
}

fn text(text: &str) -> Event {
    Event::TextDelta { text: text.into() }
}

fn end() -> Event {
    Event::Stop {
        reason: StopReason::End,
    }
}

#[tokio::test]
async fn a_busy_provider_is_retried_after_its_delay() {
    let primary = Arc::new(FauxProvider::new([busy(5), Reply::text("hi")]));
    let slot = Slot::new(target(&primary, "a"), None);
    let events = drain(slot.stream(request(), CancellationToken::new())).await;
    assert_eq!(events, vec![retry("a", 5), text("hi"), end()]);
    let models: Vec<String> = primary.requests().into_iter().map(|r| r.model).collect();
    assert_eq!(models, ["a", "a"]);
}

#[tokio::test]
async fn three_failures_move_to_the_fallback() {
    let primary = Arc::new(FauxProvider::new([busy(1), busy(1), busy(1)]));
    let fallback = Arc::new(FauxProvider::new([Reply::text("hi")]));
    let slot = Slot::new(target(&primary, "a"), Some(target(&fallback, "b")));
    let events = drain(slot.stream(request(), CancellationToken::new())).await;
    assert_eq!(
        events,
        vec![
            retry("a", 1),
            retry("a", 1),
            retry("b", 0),
            text("hi"),
            end()
        ]
    );
    assert_eq!(fallback.requests()[0].model, "b");
}

#[tokio::test]
async fn a_fatal_error_skips_straight_to_the_fallback() {
    let primary = Arc::new(FauxProvider::new([failure(ErrorKind::Fatal)]));
    let fallback = Arc::new(FauxProvider::new([Reply::text("hi")]));
    let slot = Slot::new(target(&primary, "a"), Some(target(&fallback, "b")));
    let events = drain(slot.stream(request(), CancellationToken::new())).await;
    assert_eq!(events, vec![retry("b", 0), text("hi"), end()]);
    assert_eq!(primary.requests().len(), 1);
}

#[tokio::test]
async fn without_a_fallback_the_last_error_ends_the_call() {
    let primary = Arc::new(FauxProvider::new([failure(ErrorKind::Fatal)]));
    let slot = Slot::new(target(&primary, "a"), None);
    let events = drain(slot.stream(request(), CancellationToken::new())).await;
    let [
        Event::Stop {
            reason: StopReason::Error(error),
        },
    ] = events.as_slice()
    else {
        panic!("only the error: {events:?}");
    };
    assert_eq!(error.kind, ErrorKind::Fatal);
}

#[tokio::test]
async fn a_failure_after_output_is_not_retried() {
    let mut cut = busy(1);
    cut.events.insert(0, text("Hel"));
    let primary = Arc::new(FauxProvider::new([cut, Reply::text("never")]));
    let slot = Slot::new(target(&primary, "a"), None);
    let events = drain(slot.stream(request(), CancellationToken::new())).await;
    assert_eq!(events.len(), 2, "{events:?}");
    assert_eq!(events[0], text("Hel"));
    assert!(matches!(
        &events[1],
        Event::Stop {
            reason: StopReason::Error(_)
        }
    ));
    assert_eq!(primary.requests().len(), 1);
}

#[tokio::test]
async fn a_failure_while_only_thinking_is_retried() {
    let thought = Event::ThinkingDelta {
        text: "Let me".into(),
    };
    let mut cut = busy(1);
    cut.events.insert(0, thought.clone());
    let primary = Arc::new(FauxProvider::new([cut, Reply::text("hi")]));
    let slot = Slot::new(target(&primary, "a"), None);
    let events = drain(slot.stream(request(), CancellationToken::new())).await;
    assert_eq!(events, vec![thought, retry("a", 1), text("hi"), end()]);
}

#[tokio::test]
async fn a_long_delay_moves_on_rather_than_holding_the_turn() {
    let primary = Arc::new(FauxProvider::new([busy(600_000)]));
    let fallback = Arc::new(FauxProvider::new([Reply::text("hi")]));
    let slot = Slot::new(target(&primary, "a"), Some(target(&fallback, "b")));
    let events = tokio::time::timeout(
        Duration::from_secs(2),
        drain(slot.stream(request(), CancellationToken::new())),
    )
    .await
    .expect("no long wait");
    assert_eq!(events, vec![retry("b", 0), text("hi"), end()]);
}

#[tokio::test]
async fn cancelling_during_the_wait_stops_the_call() {
    let primary = Arc::new(FauxProvider::new([busy(10_000), Reply::text("never")]));
    let slot = Slot::new(target(&primary, "a"), None);
    let cancel = CancellationToken::new();
    let mut rx = slot.stream(request(), cancel.clone());
    assert_eq!(rx.recv().await, Some(retry("a", 10_000)));
    cancel.cancel();
    let rest = tokio::time::timeout(Duration::from_secs(2), drain(rx))
        .await
        .expect("prompt");
    assert_eq!(
        rest,
        vec![Event::Stop {
            reason: StopReason::Cancelled
        }]
    );
}

#[tokio::test]
async fn a_gate_changes_what_a_model_is_shown() {
    use llm::{Message, Part, Role};
    let provider = Arc::new(FauxProvider::new(vec![Reply::text("ok")]));
    let call = llm::ToolCall {
        id: "c1".into(),
        name: "read".into(),
        args: serde_json::json!({"path": "the key"}),
        signature: None,
    };
    let mut asked = request();
    asked.system = "the key".into();
    asked.messages.push(Message {
        role: Role::Assistant,
        parts: vec![
            Part::Thinking {
                text: "the key".into(),
                signature: None,
            },
            Part::ToolCall(call),
        ],
    });
    asked.messages.push(Message {
        role: Role::User,
        parts: vec![
            Part::ToolResult {
                call_id: "c1".into(),
                text: "the key".into(),
                outcome: llm::Outcome::Ok,
            },
            Part::Text {
                text: "the key".into(),
            },
        ],
    });
    // The prompt, the words and the results are a request's texts; a call and a thought are the model's own.
    let strike: llm::Check = Box::new(|request| {
        request
            .texts()
            .for_each(|text| *text = text.replace("the key", "[secret]"))
    });
    let gate = llm::gated(provider.clone(), strike);
    drain(gate.stream(asked.clone(), CancellationToken::new())).await;
    let mut shown = asked;
    shown.system = "[secret]".into();
    shown.messages[2].parts = vec![
        Part::ToolResult {
            call_id: "c1".into(),
            text: "[secret]".into(),
            outcome: llm::Outcome::Ok,
        },
        Part::Text {
            text: "[secret]".into(),
        },
    ];
    assert_eq!(provider.requests(), [shown]);
}
