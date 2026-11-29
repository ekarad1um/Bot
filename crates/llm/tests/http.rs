//! Both dialects over real HTTP against a loopback server: streaming, status codes, cancellation.

use std::time::Duration;

use llm::{Dialect, ErrorKind, Event, Request, StopReason, Usage};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::mpsc;
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;

const TEXT: &str = include_str!("data/gemini-text.sse");

fn request() -> Request {
    Request {
        model: "gemini-flash-latest".into(),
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

/// Serves one connection: reads the request, writes the response in pieces, then closes or holds the
/// connection open. Returns the base URL and, once served, the request.
async fn serve(response: String, piece: usize, hold: bool) -> (String, JoinHandle<String>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("a free port");
    let url = format!("http://{}/v1", listener.local_addr().expect("an address"));
    let served = tokio::spawn(async move {
        let (mut socket, _) = listener.accept().await.expect("a connection");
        let request = read_request(&mut socket).await;
        for chunk in response.as_bytes().chunks(piece) {
            if socket.write_all(chunk).await.is_err() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
        if hold {
            std::future::pending::<()>().await;
        }
        request
    });
    (url, served)
}

async fn read_request(socket: &mut TcpStream) -> String {
    let mut bytes = Vec::new();
    let mut buf = [0u8; 4096];
    loop {
        let n = socket.read(&mut buf).await.expect("a readable socket");
        bytes.extend_from_slice(&buf[..n]);
        let text = String::from_utf8_lossy(&bytes).to_string();
        if let Some(end) = text.find("\r\n\r\n") {
            let length = text[..end]
                .lines()
                .find_map(|l| {
                    l.to_lowercase()
                        .strip_prefix("content-length:")
                        .map(|v| v.trim().parse::<usize>().expect("a number"))
                })
                .unwrap_or(0);
            if bytes.len() >= end + 4 + length {
                return text;
            }
        }
        assert!(n > 0, "the client hung up mid-request");
    }
}

fn ok(body: &str) -> String {
    format!("HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\nconnection: close\r\n\r\n{body}")
}

fn status(line: &str, headers: &str, body: &str) -> String {
    format!(
        "HTTP/1.1 {line}\r\n{headers}content-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
        body.len()
    )
}

async fn drain(mut rx: mpsc::Receiver<Event>) -> (Vec<Event>, StopReason) {
    let mut events = Vec::new();
    while let Some(event) = rx.recv().await {
        events.push(event);
    }
    match events.pop() {
        Some(Event::Stop { reason }) => {
            assert!(
                !events.iter().any(|e| matches!(e, Event::Stop { .. })),
                "one stop"
            );
            (events, reason)
        }
        other => panic!("the stream must end with a stop, got {other:?}"),
    }
}

fn error(reason: StopReason) -> llm::ProviderError {
    match reason {
        StopReason::Error(error) => error,
        other => panic!("an error, got {other:?}"),
    }
}

#[tokio::test]
async fn a_recorded_reply_streams_in_small_pieces() {
    let (url, served) = serve(ok(TEXT), 7, false).await;
    let provider = llm::connect(Dialect::Openai, &url, "test-key".into());
    let (events, reason) = drain(provider.stream(request(), CancellationToken::new())).await;
    assert_eq!(reason, StopReason::End);
    let text: String = events
        .iter()
        .filter_map(|e| match e {
            Event::TextDelta { text } => Some(text.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(text, "The file says:\n\n\"Buy milk. Call Mei on Friday.\"");
    assert!(events.iter().any(|e| matches!(e, Event::Signature { .. })));
    let request = served.await.expect("served").to_lowercase();
    assert!(
        request.starts_with("post /v1/chat/completions http/1.1"),
        "{request}"
    );
    assert!(
        request.contains("authorization: bearer test-key"),
        "{request}"
    );
    assert!(request.contains("\"stream\":true"), "{request}");
}

#[tokio::test]
async fn busy_is_retryable_after_the_given_delay() {
    let body = r#"{"error":{"code":429,"message":"Resource exhausted"}}"#;
    let (url, _) = serve(
        status("429 Too Many Requests", "retry-after: 2\r\n", body),
        64,
        false,
    )
    .await;
    let provider = llm::connect(Dialect::Openai, &url, "k".into());
    let (events, reason) = drain(provider.stream(request(), CancellationToken::new())).await;
    assert!(events.is_empty());
    let error = error(reason);
    assert_eq!(
        error.kind,
        ErrorKind::Retryable {
            after_ms: Some(2000)
        }
    );
    assert!(error.message.starts_with("HTTP 429: "), "{}", error.message);
}

#[tokio::test]
async fn a_bad_request_is_fatal_and_says_why() {
    let body = r#"{"error":{"code":400,"message":"model not found"}}"#;
    let (url, _) = serve(status("400 Bad Request", "", body), 64, false).await;
    let provider = llm::connect(Dialect::Openai, &url, "k".into());
    let error = error(
        drain(provider.stream(request(), CancellationToken::new()))
            .await
            .1,
    );
    assert_eq!(error.kind, ErrorKind::Fatal);
    assert!(
        error.message.contains("model not found"),
        "{}",
        error.message
    );
}

/// What a refusal says, from its body: the provider's own words wherever its dialect or server puts them.
async fn refusal(line: &str, body: &str) -> llm::ProviderError {
    let (url, _) = serve(status(line, "", body), 64, false).await;
    let provider = llm::connect(Dialect::Openai, &url, "k".into());
    error(
        drain(provider.stream(request(), CancellationToken::new()))
            .await
            .1,
    )
}

#[tokio::test]
async fn a_refusal_says_what_the_provider_said_not_its_json() {
    let bodies = [
        // Anthropic, Gemini's list, vLLM's flat object and Ollama's string; a body that is not JSON stays.
        r#"{"type":"error","error":{"type":"authentication_error","message":"invalid x-api-key"},"request_id":"req_1"}"#,
        r#"[{"error":{"code":401,"message":"invalid x-api-key","status":"UNAUTHENTICATED"}}]"#,
        r#"{"object":"error","message":"invalid x-api-key","type":"AuthenticationError","code":401}"#,
        r#"{"error":"invalid x-api-key"}"#,
        "invalid x-api-key",
    ];
    for body in bodies {
        let said = refusal("401 Unauthorized", body).await.message;
        assert_eq!(said, "HTTP 401: invalid x-api-key", "{body}");
    }
}

#[tokio::test]
async fn a_refusal_that_says_the_window_is_full_is_an_overflow() {
    let bad = "400 Bad Request";
    let full = [
        // Anthropic, OpenAI, Gemini, then vLLM and OpenRouter, which word it alike.
        r#"{"type":"error","error":{"type":"invalid_request_error","message":"prompt is too long: 213462 tokens > 200000 maximum"}}"#,
        r#"{"error":{"message":"Your input exceeds the context window of this model.","type":"invalid_request_error","code":"context_length_exceeded"}}"#,
        r#"[{"error":{"code":400,"message":"The input token count (1196265) exceeds the maximum number of tokens allowed (1048575).","status":"INVALID_ARGUMENT"}}]"#,
        r#"{"object":"error","message":"This model's maximum context length is 32768 tokens. However, you requested 40000 tokens.","code":400}"#,
    ];
    for body in full {
        assert_eq!(refusal(bad, body).await.kind, ErrorKind::Overflow, "{body}");
    }
    let large = "<html><body>413 Request Entity Too Large</body></html>";
    let refused = refusal("413 Payload Too Large", large).await;
    assert_eq!(refused.kind, ErrorKind::Overflow);
    // A cap the request set too high is not the window, nor a tool's description, nor a busy provider's
    // count of tokens a minute.
    let cap = r#"{"error":{"message":"max_tokens is too large: 100000. This model supports at most 8192 completion tokens.","code":"invalid_value"}}"#;
    assert_eq!(refusal(bad, cap).await.kind, ErrorKind::Fatal);
    let tool = r#"{"error":{"message":"Invalid 'tools[0].function.description': string too long. Expected a string with maximum length 1024.","code":"string_above_max_length"}}"#;
    assert_eq!(refusal(bad, tool).await.kind, ErrorKind::Fatal);
    let busy = r#"{"error":{"message":"Rate limit reached for tokens per min (TPM). Too many tokens.","code":"rate_limit_exceeded"}}"#;
    let busy = refusal("429 Too Many Requests", busy).await;
    assert_eq!(busy.kind, ErrorKind::Retryable { after_ms: None });
}

#[tokio::test]
async fn cancelling_mid_stream_stops_at_once() {
    let first = "data: {\"choices\":[{\"delta\":{\"content\":\"Hel\"}}]}\n\n";
    let (url, _) = serve(ok(first), 1024, true).await;
    let provider = llm::connect(Dialect::Openai, &url, "k".into());
    let cancel = CancellationToken::new();
    let mut rx = provider.stream(request(), cancel.clone());
    assert_eq!(
        rx.recv().await,
        Some(Event::TextDelta { text: "Hel".into() })
    );
    cancel.cancel();
    let (events, reason) = tokio::time::timeout(Duration::from_secs(2), drain(rx))
        .await
        .expect("the stream ends promptly");
    assert!(events.is_empty());
    assert_eq!(reason, StopReason::Cancelled);
}

#[tokio::test]
async fn a_refused_connection_is_retryable() {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("a free port");
    let url = format!("http://{}/v1", listener.local_addr().expect("an address"));
    drop(listener);
    let provider = llm::connect(Dialect::Openai, &url, "k".into());
    let error = error(
        drain(provider.stream(request(), CancellationToken::new()))
            .await
            .1,
    );
    assert_eq!(error.kind, ErrorKind::Retryable { after_ms: None });
}

#[tokio::test]
async fn a_stream_cut_off_mid_reply_is_retryable_and_says_what_it_cost() {
    // Gemini tells the tokens on every chunk.
    let usage = r#""usage":{"prompt_tokens":7,"completion_tokens":1,"total_tokens":8}"#;
    let partial = format!(
        "data: {{\"choices\":[{{\"delta\":{{\"content\":\"Hel\"}}}}],{usage}}}\n\ndata: {{\"choi"
    );
    let (url, _) = serve(ok(&partial), 16, false).await;
    let provider = llm::connect(Dialect::Openai, &url, "k".into());
    let (events, reason) = drain(provider.stream(request(), CancellationToken::new())).await;
    let cost = Usage {
        input: 7,
        output: 1,
        ..Usage::default()
    };
    assert_eq!(
        events,
        vec![Event::TextDelta { text: "Hel".into() }, Event::Usage(cost)]
    );
    assert_eq!(error(reason).kind, ErrorKind::Retryable { after_ms: None });
}

#[tokio::test]
async fn zero_max_tokens_only_opens_the_connection() {
    let (url, served) = serve(status("200 OK", "", r#"{"data":[]}"#), 64, false).await;
    let provider = llm::connect(Dialect::Openai, &url, "k".into());
    let mut warm = request();
    warm.max_tokens = 0;
    let (events, reason) = drain(provider.stream(warm, CancellationToken::new())).await;
    assert!(events.is_empty());
    assert_eq!(reason, StopReason::End);
    let request = served.await.expect("served").to_lowercase();
    assert!(request.starts_with("get /v1/models http/1.1"), "{request}");
}

#[tokio::test]
async fn anthropic_sends_its_headers_and_streams() {
    let stream = include_str!("data/anthropic-thinking-tool.sse");
    let (url, served) = serve(ok(stream), 11, false).await;
    let provider = llm::connect(
        Dialect::Anthropic,
        url.trim_end_matches("/v1"),
        "test-key".into(),
    );
    let (events, reason) = drain(provider.stream(request(), CancellationToken::new())).await;
    assert_eq!(reason, StopReason::ToolUse);
    assert!(
        events
            .iter()
            .any(|e| matches!(e, Event::ToolCall(c) if c.args["path"] == "notes.txt"))
    );
    let request = served.await.expect("served").to_lowercase();
    assert!(
        request.starts_with("post /v1/messages http/1.1"),
        "{request}"
    );
    assert!(request.contains("x-api-key: test-key"), "{request}");
    assert!(
        request.contains("anthropic-version: 2026-10-21"),
        "{request}"
    );
    assert!(request.contains("\"stream\":true"), "{request}");
}

#[tokio::test]
async fn an_anthropic_warm_up_is_one_plain_request() {
    let body = r#"{"type":"message","content":[],"stop_reason":"max_tokens","usage":{"input_tokens":3,"cache_creation_input_tokens":2048,"cache_read_input_tokens":0,"output_tokens":0}}"#;
    let (url, served) = serve(status("200 OK", "", body), 64, false).await;
    let provider = llm::connect(Dialect::Anthropic, url.trim_end_matches("/v1"), "k".into());
    let mut warm = request();
    warm.max_tokens = 0;
    let (events, reason) = drain(provider.stream(warm, CancellationToken::new())).await;
    assert_eq!(reason, StopReason::End);
    assert_eq!(
        events,
        vec![Event::Usage(Usage {
            input: 3,
            cache_write: 2048,
            ..Usage::default()
        })]
    );
    let request = served.await.expect("served");
    assert!(
        request.contains("\"max_tokens\":0") && !request.contains("\"stream\""),
        "{request}"
    );
}
