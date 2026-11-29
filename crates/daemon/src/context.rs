//! How an input enters the context: an event header with the volatile facts, then what was said.

use std::path::Path;

use jiff::tz::TimeZone;
use llm::{Message, Part};

use crate::frame::{Input, Medium, Who, WirePart};
use crate::log::Event;

/// An input's reply route: its channel, or `channel:conv`.
pub fn route(channel: &str, who: &Who) -> String {
    match &who.conv {
        Some(conv) => format!("{channel}:{conv}"),
        None => channel.to_owned(),
    }
}

/// The channel a route belongs to.
pub fn channel_of(route: &str) -> &str {
    route.split_once(':').map_or(route, |(channel, _)| channel)
}

/// The owner's input as the model reads it: `[#12 Thu 2026-11-12 14:02 · cli · owner · chat]`, then its
/// parts; the header ends with the medium the reply goes out in. Rendered once, when the input joins the
/// context, and logged as rendered, so a replay sends the same bytes.
pub fn message(
    seq: u64,
    ts: &str,
    channel: &str,
    input: &Input,
    medium: Medium,
    home: &Path,
) -> Message {
    assert!(input.from.owner, "the hub passes on no one else's input");
    let (at, to, medium) = (local(ts), route(channel, &input.from), medium.name());
    let mut text = format!("[#{seq} {at} · {to} · owner · {medium}]");
    let mut parts = Vec::new();
    for part in &input.parts {
        match part {
            WirePart::Text(said) => text.push_str(&format!("\n{said}")),
            WirePart::Image { mime, path, .. } => {
                let Some(path) = path else { continue };
                text.push_str(&format!("\n[image {path}]"));
                let (mime, path) = (mime.clone(), home.join(path));
                parts.push(Part::Image { mime, path });
            }
        }
    }
    let mut message = agent::said(&text);
    message.parts.extend(parts);
    message
}

/// A subagent's event as the model reads it: `[#40 Thu 2026-11-12 14:09 · agent a7 "Tokyo flights" done ·
/// for telegram:dm · chat]`, then its result, question or failure. What the agent wrote arrives quoted.
pub fn agent(
    seq: u64,
    ts: &str,
    id: &str,
    title: &str,
    to: &str,
    event: &Event,
    medium: Medium,
) -> Message {
    let (what, body) = match event {
        Event::Asked { text, .. } => ("asks".to_owned(), text.as_str()),
        Event::Ended { stop, text, .. } if stop == "end_turn" => ("done".to_owned(), text.as_str()),
        Event::Ended { stop, text, .. } => (format!("stopped ({stop})"), text.as_str()),
        Event::Failed { reason } => ("failed".to_owned(), reason.as_str()),
        _ => (
            "is quiet".to_owned(),
            "It has sent nothing for a while: it may be deep in a long step, or stuck. Say what it was last \
             doing, as `ps` shows, and ask the owner whether to keep waiting or stop it.",
        ),
    };
    let (at, medium) = (local(ts), medium.name());
    agent::said(&format!(
        "[#{seq} {at} · agent {id} \"{title}\" {what} · for {to} · {medium}]\n{body}"
    ))
}

/// A job that wakes the main agent, as the model reads it.
pub fn job(seq: u64, ts: &str, name: &str, to: &str, text: &str, medium: Medium) -> Message {
    let (at, medium) = (local(ts), medium.name());
    agent::said(&format!(
        "[#{seq} {at} · job \"{name}\" is due · for {to} · {medium}]\n{text}"
    ))
}

/// The checkpoint a context opens with: what came before, summed up, then the notes not yet dreamt, copied as
/// written.
pub fn checkpoint(summary: &str, notes: &[String]) -> Message {
    let mut text = format!("<checkpoint>\n{summary}\n");
    if !notes.is_empty() {
        text += &format!("\nNotes not yet filed, as written:\n{}\n", notes.join("\n"));
    }
    agent::said(&(text + "</checkpoint>"))
}

/// Ends a message's header with `words`: ` · private` for what was said while incognito, or what a held mark
/// holds. The header ends at its first `]` that ends a line: a title may hold a line break of its own.
pub fn end_header(message: &mut Message, words: &str) {
    if let Some(Part::Text { text }) = message.parts.first_mut()
        && let Some(end) = text.find("]\n").or_else(|| text.rfind(']'))
    {
        text.insert_str(end, words);
    }
}

/// Adds a line under a message's header, such as the agents still running when a turn starts.
pub fn under_header(message: &mut Message, line: &str) {
    if let Some(Part::Text { text }) = message.parts.first_mut() {
        let at = text.find('\n').unwrap_or(text.len());
        text.insert_str(at, &format!("\n{line}"));
    }
}

/// What an agent wrote, quoted line by line so it reads as data.
pub fn quote(text: &str) -> String {
    let lines: Vec<String> = text.lines().map(|line| format!("> {line}")).collect();
    lines.join("\n")
}

/// A log timestamp in the local zone, with its weekday.
pub(crate) fn local(ts: &str) -> String {
    let Ok(at) = ts.parse::<jiff::Timestamp>() else {
        return ts.to_owned();
    };
    let zoned = at.to_zoned_datetime(TimeZone::system());
    zoned.strftime("%a %Y-%m-%d %H:%M").to_string()
}
