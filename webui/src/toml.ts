// config.toml formatted as `bot init` writes it: white space only, and none inside a string.

/** Where a comment after a value starts, as `bot init` writes it; after a longer value, two spaces on. */
const COLUMN = 36;

/**
 * The text with each line's end cut, one blank line at most between lines and none at either end, and each comment
 * after a value at its column. A line that opens a multi-line string, or lies in one, stays as written: its spaces
 * are the string's.
 */
export function format(text: string): string {
  const lines: string[] = [];
  let open = "";
  for (const line of text.split("\n")) {
    const inside = open;
    const { hash, end } = scan(line, open);
    open = end;
    if (inside || open) {
      lines.push(line);
    } else if (!line.trim()) {
      if (lines.length && lines.at(-1) !== "") lines.push("");
    } else {
      const value = line.slice(0, hash).trimEnd();
      const aligned = hash !== undefined && value.trim() !== "";
      lines.push(aligned ? value.padEnd(Math.max(COLUMN, value.length + 2)) + line.slice(hash).trimEnd() : line.trimEnd());
    }
  }
  while (lines.at(-1) === "") lines.pop();
  return lines.length ? `${lines.join("\n")}\n` : "";
}

/** Where a line's comment starts, if it has one, and the quotes of a multi-line string still open at its end. */
function scan(line: string, open: string): { hash?: number; end: string } {
  for (let i = 0; i < line.length; i++) {
    const c = line[i]!;
    if (open) {
      // A string may end in one or two of its own quotes, just before the three that close it.
      if (c === "\\" && open === '"""') i++;
      else if (line.startsWith(open, i)) for ([i, open] = [i + 2, ""]; line[i + 1] === c; i++);
    } else if (c === "#") {
      return { hash: i, end: "" };
    } else if (line.startsWith('"""', i) || line.startsWith("'''", i)) {
      [i, open] = [i + 2, c.repeat(3)];
    } else if (c === '"' || c === "'") {
      for (i++; i < line.length && line[i] !== c; i++) if (c === '"' && line[i] === "\\") i++;
    }
  }
  return { end: open };
}
