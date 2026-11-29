//! The checkpoint: a summary that takes the place of the older context, and its journal entry.

use std::path::Path;

use agent::Agent;
use llm::{Message, Part, Reply, Request, StopReason};
use serde_json::json;
use tokio_util::sync::CancellationToken;

use crate::forget::Forgotten;
use crate::log::{Meta, Replay};

/// What the fork asks after the context.
const ASK: &str = include_str!("../prompts/checkpoint.md");
/// The summary's cap, in tokens, kept at four bytes each: the call may write more, its reasoning included.
const SUMMARY: u32 = 1536;
/// Bytes per token, for sizes no provider has counted.
pub(crate) const BYTES: usize = 4;
/// What an image counts as, in tokens.
const IMAGE: usize = 1000;
/// The notes not yet dreamt copied under a summary, the newest kept.
const NOTES: usize = 50;
/// The bytes of the raw excerpt journaled when the summary fails.
const EXCERPT: usize = 4000;

/// About how much of the newest context a checkpoint keeps verbatim, in tokens.
pub const KEEP: usize = 8000;

/// What a checkpoint replaces: whole turns, so no tool call is parted from its result.
#[derive(Debug, PartialEq)]
pub struct Cut {
    /// The first seq it replaces.
    pub from: u64,
    /// The last seq it replaces.
    pub through: u64,
    /// How many messages of the context it replaces, the previous checkpoint included.
    pub replaced: usize,
    /// What the fork sends: those messages as the turns sent them, but for the private turns.
    pub messages: Vec<Message>,
}

/// A checkpoint made, waiting for a turn boundary to take its place.
#[derive(Debug)]
pub struct Made {
    /// What it replaces.
    pub cut: Cut,
    /// The summary, or the previous one and a raw excerpt when the model could not sum it up.
    pub summary: String,
    /// The notes not yet dreamt, copied as written.
    pub notes: Vec<String>,
    /// What the journal keeps: the summary, or the raw excerpt.
    pub journal: String,
}

/// Where to cut a context: after the newest turn that leaves at most `keep` tokens of whole turns after it.
/// A turn that has not ended stays, and a turn larger than `keep` goes with the rest; `None` when no turn
/// would go.
pub fn cut(history: &[Message], meta: &[Meta], keep: usize, open: Option<u64>) -> Option<Cut> {
    // Each turn: its id, where its messages end, whether it is private, and its size.
    let mut turns: Vec<(u64, usize, bool, usize)> = Vec::new();
    for (at, (message, meta)) in history.iter().zip(meta).enumerate() {
        match turns.last_mut() {
            _ if meta.turn == 0 => {}
            Some((turn, end, private, size)) if *turn == meta.turn => {
                (*end, *private, *size) =
                    (at + 1, *private || meta.private, *size + tokens(message));
            }
            _ => turns.push((meta.turn, at + 1, meta.private, tokens(message))),
        }
    }
    let mut size = 0;
    let kept = turns.iter().rev().take_while(|&&(turn, _, _, n)| {
        size += n;
        Some(turn) == open || size <= keep
    });
    let replaced = &turns[..turns.len() - kept.count()];
    let end = replaced.last()?.1;
    let private: Vec<u64> = replaced.iter().filter(|t| t.2).map(|t| t.0).collect();
    let sent = history.iter().zip(meta).take(end);
    let sent = sent.filter(|(_, m)| !private.contains(&m.turn));
    Some(Cut {
        from: meta[..end].iter().find(|m| m.turn != 0)?.seq,
        through: meta[end - 1].seq,
        replaced: end,
        messages: sent.map(|(message, _)| message.clone()).collect(),
    })
}

/// Makes a checkpoint of the context the log holds, keeping about `keep` tokens of its newest turns; `None`
/// when no turn would go.
pub async fn make(agent: &Agent, home: &Path, replay: Replay, keep: usize) -> Option<Made> {
    let open = replay.unfinished.as_ref().map(|u| u.turn);
    let cut = cut(&replay.history, &replay.meta, keep, open)?;
    let request = agent.fork(&replay.history, cut.messages.clone(), ASK);
    let (summary, journal) = match summarize(agent, request).await {
        // The journal keeps the lines the summary adds: those it carries over, an entry before holds.
        Ok(summary) => {
            let added: Vec<&str> = crate::dream::lacks(&summary, &replay.summary).collect();
            (summary.clone(), added.join("\n"))
        }
        Err(error) => {
            let (from, through) = (cut.from, cut.through);
            eprintln!("bot: the checkpoint of #{from} to #{through}: {error}");
            let raw = excerpt(&cut.messages, &Forgotten::of(home));
            let marker =
                format!("[#{from} to #{through} could not be summed up; how it ended, as said:]");
            let room = (SUMMARY as usize * BYTES).saturating_sub(EXCERPT + marker.len());
            let summary = format!("{}\n{marker}\n{raw}", head(&replay.summary, room));
            (summary.trim_start().to_owned(), raw)
        }
    };
    let made = Made {
        cut,
        summary,
        notes: Vec::new(),
        journal,
    };
    Some(settle(made, home))
}

/// A checkpoint as things stand now: without what a forget named, and with the newest notes not yet dreamt.
/// Applied again as it takes its place, for a forget made while it was being made.
pub fn settle(mut made: Made, home: &Path) -> Made {
    let forgotten = Forgotten::of(home);
    (made.summary, made.journal) = (forgotten.keep(&made.summary), forgotten.keep(&made.journal));
    let notes = crate::dream::waiting(home).unwrap_or_default();
    made.notes = notes[notes.len().saturating_sub(NOTES)..].to_vec();
    made
}

/// Appends a checkpoint to `mind/journal.jsonl`.
pub fn journal(home: &Path, made: &Made) -> std::io::Result<()> {
    let (from, to) = (made.cut.from, made.cut.through);
    let entry = json!({"seq_from": from, "seq_to": to, "text": made.journal});
    crate::dream::append(home, "journal.jsonl", entry)
}

/// The model's summary, within its cap.
async fn summarize(agent: &Agent, request: Request) -> Result<String, String> {
    let mut events = agent.provider.stream(request, CancellationToken::new());
    let mut reply = Reply::default();
    while let Some(event) = events.recv().await {
        reply.push(event);
    }
    let cut = matches!(reply.stop, Some(StopReason::Length));
    if let Some(StopReason::Error(error)) = reply.stop {
        return Err(error.message);
    }
    let text: String = reply.parts.iter().filter_map(text).collect();
    // The length limit leaves the last line unfinished, and it goes.
    let end = cut.then(|| text.rfind('\n').unwrap_or(0));
    match text[..end.unwrap_or(text.len())].trim() {
        "" => Err("the model answered with no text".into()),
        text => {
            let kept = head(text, SUMMARY as usize * BYTES);
            if cut || kept.len() < text.len() {
                eprintln!("bot: a checkpoint's summary ran past its cap and was cut at a line");
            }
            Ok(kept.to_owned())
        }
    }
}

/// The end of what was said in the messages, within the excerpt's bytes.
fn excerpt(messages: &[Message], forgotten: &Forgotten) -> String {
    // A message that cites what was forgotten goes whole: only its header cites it, its words follow.
    let cites = |m: &&Message| m.parts.iter().filter_map(text).any(|t| forgotten.hides(t));
    let said = messages.iter().filter(|m| !cites(m)).flat_map(|m| &m.parts);
    let said = said.filter_map(text).collect::<Vec<_>>().join("\n");
    let start = said.ceil_char_boundary(said.len().saturating_sub(EXCERPT));
    said[start..].to_owned()
}

/// The whole lines of `text` within `max` bytes.
fn head(text: &str, max: usize) -> &str {
    if text.len() <= max {
        return text;
    }
    let cut = &text[..text.floor_char_boundary(max)];
    cut.rfind('\n').map_or(cut, |line| &text[..line])
}

fn text(part: &Part) -> Option<&str> {
    match part {
        Part::Text { text } | Part::ToolResult { text, .. } => Some(text),
        _ => None,
    }
}

/// A message's size in tokens, estimated from its bytes. Reasoning counts, its signatures too: it goes back
/// to the provider, which counts it as input, and on Gemini it can outweigh the words several times over.
pub(crate) fn tokens(message: &Message) -> usize {
    let signed = |signature: &Option<String>| signature.as_ref().map_or(0, String::len);
    let size = |part: &Part| match part {
        Part::Text { text } | Part::ToolResult { text, .. } => text.len() / BYTES,
        Part::Thinking { text, signature } => (text.len() + signed(signature)) / BYTES,
        Part::Redacted { data } => data.len() / BYTES,
        Part::ToolCall(call) => (call.args.to_string().len() + signed(&call.signature)) / BYTES,
        Part::Image { .. } => IMAGE,
    };
    message.parts.iter().map(size).sum()
}
