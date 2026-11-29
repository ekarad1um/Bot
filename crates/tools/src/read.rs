//! `read`: a text file a page at a time, or an image as an image.

use std::io::{self, BufRead, BufReader, Read as _};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use agent::{BoxFuture, Effect, Output, Tool};
use llm::{Part, ToolSpec};
use serde::Deserialize;
use serde_json::{Value, json};
use tokio_util::sync::CancellationToken;

use crate::Roots;
use crate::fmt::size;
use crate::media::{self, image, keep};

/// Lines per page.
const LINES: usize = 2000;
/// Bytes per page: under what a call may return, so the note on where to go on is never cut.
const BYTES: usize = agent::RESULT_MAX - 1024;
/// The most bytes of an image read to be shown.
const IMAGE_READ: u64 = 32 << 20;

/// Reads a file under the read roots.
pub struct Read {
    roots: Arc<Roots>,
}

impl Read {
    /// The tool, over these roots.
    pub fn new(roots: Arc<Roots>) -> Self {
        Read { roots }
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Args {
    path: String,
    offset: Option<usize>,
    limit: Option<usize>,
}

impl Tool for Read {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "read".into(),
            description: "Read a file: text a page at a time (2000 lines or 50 KB), images as \
                images. Paths are relative to $BOT_HOME, or start with ~/ or /."
                .into(),
            schema: json!({
                "type": "object",
                "properties": {
                    "path": {"type": "string"},
                    "offset": {"type": "integer", "minimum": 1, "description": "First line to read, from 1."},
                    "limit": {"type": "integer", "minimum": 1, "description": "Most lines to read."},
                },
                "required": ["path"],
            }),
        }
    }

    fn effect(&self) -> Effect {
        Effect::Look
    }

    fn call(&self, args: Value, _: CancellationToken) -> BoxFuture<'_, Output> {
        agent::boxed(async move {
            let args: Args = agent::args(args)?;
            let real = self.roots.resolve(&args.path).map_err(Output::error)?;
            let (roots, untrusted) = (self.roots.clone(), self.roots.untrusted(&real));
            tokio::task::spawn_blocking(move || read(&roots, &real, &args).untrusted(untrusted))
                .await
                .map_err(|e| Output::error(format!("read failed: {e}")))
        })
    }
}

fn read(roots: &Roots, path: &Path, args: &Args) -> Output {
    if path.is_dir() {
        return Output::error(format!("{} is a directory; list it with ls.", args.path));
    }
    let mut file = match Roots::open(path) {
        Ok(file) => file,
        Err(e) => return Output::error(format!("Cannot open {}: {e}.", args.path)),
    };
    let mut head = Vec::with_capacity(8192);
    if let Err(e) = (&mut file).take(8192).read_to_end(&mut head) {
        return Output::error(format!("Cannot read {}: {e}.", args.path));
    }
    let length = file.metadata().map_or(0, |m| m.len());
    if let Some(mime) = image(&head) {
        if length > IMAGE_READ {
            let (name, length, max) = (&args.path, size(length), size(IMAGE_READ));
            return Output::error(format!(
                "{name} is an image of {length}, over the {max} that can be opened."
            ));
        }
        return match file.take(IMAGE_READ).read_to_end(&mut head) {
            Ok(_) => picture(roots, path, head, mime, &args.path),
            Err(e) => Output::error(format!("Cannot read {}: {e}.", args.path)),
        };
    }
    if head.contains(&0) {
        let (name, bytes) = (&args.path, size(length));
        return Output::error(format!("{name} is binary ({bytes}), not text or an image."));
    }
    let reader = BufReader::new(head.as_slice().chain(file));
    page(reader, args, |line| roots.veiled(path, line))
}

/// The page of a file's lines that `args` asks for. A line that is `veiled` keeps its place, without its words.
fn page(reader: impl BufRead, args: &Args, veiled: impl Fn(&str) -> bool) -> Output {
    let (start, name) = (args.offset.unwrap_or(1).max(1), &args.path);
    let limit = args.limit.unwrap_or(LINES).clamp(1, LINES);
    let (mut text, mut lines, mut next) = (String::new(), 0, None);
    for (n, line) in cut(reader, BYTES as u64).enumerate().skip(start - 1) {
        let line = match line.map(|line| String::from_utf8_lossy(&line).into_owned()) {
            Ok(line) if veiled(&line) => "[for the owner only]\n".to_owned(),
            Ok(line) => line + "\n",
            Err(e) => return Output::error(format!("Cannot read {name}: {e}.")),
        };
        if lines == limit || (lines > 0 && text.len() + line.len() > BYTES) {
            next = Some(n + 1);
            break;
        }
        text.push_str(&line);
        lines += 1;
    }
    if lines == 0 && start > 1 {
        return Output::error(format!("{name} has fewer than {start} lines."));
    } else if lines == 0 {
        return Output::ok(format!("{name} is empty."));
    }
    if let Some(next) = next {
        let end = start + lines - 1;
        text += &format!("[lines {start}-{end} shown; continue with offset={next}]");
    }
    Output::ok(text)
}

/// The lines of `reader` without their ends, each cut at `most` bytes: the rest of a longer one is passed over
/// unread, so a file of one long line is never held whole, and how much it was is said in its place.
fn cut(mut reader: impl BufRead, most: u64) -> impl Iterator<Item = io::Result<Vec<u8>>> {
    std::iter::from_fn(move || {
        let mut line = Vec::new();
        let read = reader.by_ref().take(most).read_until(b'\n', &mut line);
        let ended = line.pop_if(|byte| *byte == b'\n').is_some();
        match read {
            Ok(0) => None,
            // What is passed over counts the line's end.
            Ok(_) if !ended => Some(reader.skip_until(b'\n').map(|rest| {
                let more = format!("[{} more not shown]", size((rest as u64).saturating_sub(1)));
                [line, more.into_bytes()].concat()
            })),
            read => Some(read.map(|_| line)),
        }
    })
}

/// The image `bytes`, read at `path`, as the model is shown it: from where it is when it is the owner's and
/// fits; else from a copy kept by its content, made a smaller JPEG when it does not fit.
fn picture(roots: &Roots, path: &Path, bytes: Vec<u8>, mime: &'static str, name: &str) -> Output {
    let text = format!("{name}: {mime}, {}; shown below", size(bytes.len() as u64));
    let (text, bytes, mime) = match media::fit(&bytes, mime) {
        Ok(None) if !roots.untrusted(path) => return shown(text, path.to_path_buf(), mime),
        Ok(None) => (text, bytes, mime),
        Ok(Some((jpeg, (w, h)))) => (format!("{text} as a {w}×{h} JPEG"), jpeg, "image/jpeg"),
        Err(e) => return Output::error(format!("{name} cannot be shown: {e}.")),
    };
    // A copy kept by its content: a smaller JPEG has no file of its own, and what an agent or a channel wrote
    // may change after the turn it tainted, or become a link to anything.
    match keep(&roots.home, &bytes, mime) {
        Ok(kept) => shown(text, roots.home.join(kept), mime),
        Err(e) => Output::error(format!("Cannot keep {name}: {e}.")),
    }
}

/// `text`, with the image at `path` below it.
fn shown(text: String, path: PathBuf, mime: &str) -> Output {
    let (mut output, mime) = (Output::ok(text + "."), mime.into());
    output.images.push(Part::Image { mime, path });
    output
}
