//! Server-sent events, decoded incrementally from a response body's chunks.

#[cfg(test)]
mod tests;

/// What carries over between chunks: an unfinished line and an unfinished event's data.
#[derive(Debug, Default)]
pub(crate) struct Decoder {
    line: Vec<u8>,
    data: Option<String>,
}

impl Decoder {
    /// Takes the next chunk and returns the events it completed: each one's data lines, joined by newlines.
    pub(crate) fn feed(&mut self, chunk: &[u8]) -> Vec<String> {
        let mut done = Vec::new();
        for &byte in chunk {
            if byte != b'\n' {
                self.line.push(byte);
                continue;
            }
            let line = std::mem::take(&mut self.line);
            let line = line.strip_suffix(b"\r").unwrap_or(&line);
            self.line(&String::from_utf8_lossy(line), &mut done);
        }
        done
    }

    fn line(&mut self, line: &str, done: &mut Vec<String>) {
        if line.is_empty() {
            done.extend(self.data.take());
            return;
        }
        let (field, value) = match line.split_once(':') {
            Some((field, value)) => (field, value.strip_prefix(' ').unwrap_or(value)),
            None => (line, ""),
        };
        // Comments, `event`, `id` and `retry`: a model stream needs none of them; the JSON names its type.
        if field == "data" {
            let lines = self.data.take().map(|data| data + "\n");
            self.data = Some(lines.unwrap_or_default() + value);
        }
    }
}
