// The timeline: what the hub's frames add up to for an observer. Plain data and functions: the store makes
// them reactive, and their tests need no browser.

import type { Cause, ClientFrame, HubFrame, Shown, Step, Who, WirePart } from "./protocol.ts";

/** A piece of a reply: what the model said or thought, or a call it made, with its result once it ended. */
export type Block =
  | { kind: "text" | "thinking"; text: string }
  | { kind: "tool"; id: string; name: string; brief: string; ok?: boolean; result?: string };

/** Something said to the agent, on any channel, and when. */
export type Input = { kind: "input"; at: number; ts: string; channel: string; from: Who; parts: WirePart[] };

/** A turn's reply. While the turn runs it is the timeline's `live`; its end gives it a place. */
export type Reply = {
  kind: "reply";
  at: number;
  turn: number;
  to: string;
  cause?: Cause;
  /** When its turn started. */
  ts?: string;
  /** The inputs it answers, by their numbers. */
  inputs: number[];
  blocks: Block[];
  /** How many of the blocks the log has shown, step by step. Those after them streamed in, and give way. */
  steady: number;
  /** The newest step taken: a resume may bring one again. */
  stepped: number;
  /** Why it ended, once it has. */
  reason?: string;
  /** What it waits on, such as a retry, and for how many milliseconds. */
  wait?: { kind: string; eta?: number };
};

/** A complete message: the agent's to another route, a subagent's to the owner, or a command's answer. */
export type Message = { kind: "message"; at: number; to: string; parts: WirePart[] };

/** A subagent's card, placed where the agent first appeared. */
export type Agent = {
  kind: "agent";
  at: number;
  /** The newest frame it shows. */
  seen: number;
  id: string;
  title: string;
  state: string;
  for: string;
  plan: Step[];
  tail: string;
};

/** Incognito going on or off. */
export type Mark = { kind: "incognito"; at: number; on: boolean };

export type Item = Input | Reply | Message | Agent | Mark;

export type Timeline = {
  /** What is shown, oldest first. */
  items: Item[];
  /** The reply of the turn under way, shown last. */
  live: Reply | null;
  turns: Record<number, Reply>;
  inputs: Record<number, Input>;
  agents: Record<string, Agent>;
  /** The newest durable frame held, which a resume asks from. */
  newest: number;
  /** The oldest frame held, which the next page of history ends before. */
  oldest: number | null;
  /** Whether history holds nothing older. */
  whole: boolean;
  /** Whether incognito is on now. */
  incognito: boolean;
  /** Whether an input waits behind another conversation's turn. */
  queued: boolean;
  /** What the hub last refused, in its words. */
  error?: string;
};

export function create(): Timeline {
  return {
    items: [],
    live: null,
    turns: {},
    inputs: {},
    agents: {},
    newest: 0,
    oldest: null,
    whole: false,
    incognito: false,
    queued: false,
  };
}

/** A turn's reply, made on first sight. */
function reply(t: Timeline, turn: number): Reply {
  t.turns[turn] ??= { kind: "reply", at: turn, turn, to: "", inputs: [], blocks: [], steady: 0, stepped: 0 };
  return t.turns[turn];
}

/** Adds words after the first `held` of `blocks`: to the last block if it is of their kind, else as a new one. */
function add(blocks: Block[], held: number, kind: "text" | "thinking", text: string): void {
  const last = blocks.length > held ? blocks.at(-1) : undefined;
  if (last?.kind === kind) last.text += text;
  else blocks.push({ kind, text });
}

/**
 * Takes a step: a message of the turn as the log holds it. What streamed in of it stays if it reads the same,
 * so that it is not drawn again; else the log's stands in its place.
 */
function step(r: Reply, parts: Shown[]): void {
  const fresh: Block[] = [];
  for (const part of parts) {
    if ("call" in part) {
      fresh.push({ kind: "tool", ...part.call });
    } else if ("ended" in part) {
      const { id, ok, brief } = part.ended;
      const begun = r.blocks.findLast((block) => block.kind === "tool" && block.id === id);
      if (begun?.kind === "tool") [begun.ok, begun.result] = [ok, brief];
    } else if ("text" in part) {
      add(fresh, 0, "text", part.text);
    } else {
      add(fresh, 0, "thinking", part.thinking);
    }
  }
  const streamed = r.blocks.slice(r.steady);
  const same = streamed.every((block, i) => {
    const logged = fresh[i];
    return block.kind !== "tool" && logged?.kind === block.kind && logged.text === block.text;
  });
  r.blocks.splice(same ? r.blocks.length : r.steady, Infinity, ...fresh.slice(same ? streamed.length : 0));
  r.steady = r.blocks.length;
}

/**
 * Takes a durable frame, placing what it shows at the end of `into`. What is kept by number or id is read
 * back from there before it is placed, so a reactive timeline holds one object and not two.
 */
function record(t: Timeline, frame: HubFrame, into: Item[]): void {
  switch (frame.type) {
    case "input": {
      const { seq: at, ts, channel, from, parts } = frame;
      t.inputs[at] = { kind: "input", at, ts, channel, from, parts };
      into.push(t.inputs[at]);
      break;
    }
    case "turn": {
      const r = reply(t, frame.turn);
      [t.live, r.to, r.cause, r.ts] = [r, frame.to, frame.cause, frame.ts];
      break;
    }
    case "step": {
      const r = reply(t, frame.turn);
      if (frame.seq <= r.stepped) break;
      [r.stepped, r.wait] = [frame.seq, undefined];
      step(r, frame.parts);
      break;
    }
    case "joined": {
      const r = reply(t, frame.turn);
      r.inputs = [...new Set([...r.inputs, ...frame.inputs])].sort((a, b) => a - b);
      break;
    }
    case "done": {
      const r = reply(t, frame.turn);
      // Words the turn ended in that no step held, such as why it failed, come last. Space is not compared:
      // the end joins the steps' words its own way.
      const bare = (text: string) => text.replace(/\s+/g, "");
      const said = r.blocks.map((block) => (block.kind === "text" ? block.text : "")).join("");
      if (!bare(said).endsWith(bare(frame.text))) r.blocks.push({ kind: "text", text: frame.text });
      [r.at, r.reason, r.wait] = [frame.seq, frame.reason, undefined];
      into.push(r);
      if (t.live === r) t.live = null;
      break;
    }
    case "message":
      into.push({ kind: "message", at: frame.seq, to: frame.to, parts: frame.parts });
      break;
    case "incognito":
      into.push({ kind: "incognito", at: frame.seq, on: frame.on });
      break;
    case "agent": {
      const { seq, id, title, state } = frame;
      let card = t.agents[id];
      if (!card) {
        t.agents[id] = { kind: "agent", at: seq, seen: 0, id, title, state, for: frame.for, plan: [], tail: "" };
        card = t.agents[id];
        into.push(card);
      } else if (seq < card.at) {
        // An older page shows where it first appeared.
        t.items = t.items.filter((item) => item !== card);
        card.at = seq;
        into.push(card);
      }
      if (seq >= card.seen) {
        [card.seen, card.title, card.state] = [seq, title, state];
        card.plan = frame.plan ?? card.plan;
        card.tail = frame.tail ?? card.tail;
      }
      break;
    }
  }
}

/**
 * Whether each of `items` was said under incognito, given whether it is on `now`: read back from the end,
 * where a mark shows it turned on or off. The marks are part of the stretch they bound.
 */
export function under(items: Item[], now: boolean): boolean[] {
  // Of its full length from the start: filled from the end, a list that grows is slow to write and to read.
  const out = new Array<boolean>(items.length);
  for (let i = items.length - 1; i >= 0; i--) {
    const item = items[i]!;
    out[i] = now || item.kind === "incognito";
    if (item.kind === "incognito") now = !item.on;
  }
  return out;
}

/**
 * Where the last block of Markdown in `text` begins: after the last blank line that is outside a fenced
 * code block and has a line starting at the margin after it, since an indented one may go on with the block
 * before. What is before that point stays as it is while more streams in, and so is rendered only once.
 */
export function settled(text: string): number {
  let [cut, fenced] = [0, false];
  for (const found of text.matchAll(/^ {0,3}(?:```|~~~).*$|\n\n+(?=\S)/gm)) {
    if (!found[0].startsWith("\n")) fenced = !fenced;
    else if (!fenced) cut = found.index + found[0].length;
  }
  return cut;
}

/**
 * What a tool was called with, without the JSON around it: the text among its arguments, as far as the hub
 * kept them.
 */
export function gist(brief: string): string {
  // Every string, the one the hub cut short too; a colon after it makes it a key.
  const strings = [...brief.matchAll(/"((?:[^"\\]|\\.)*)(?:"|$)(\s*:)?/g)];
  const texts = strings.filter((found) => !found[2]).map((found) => found[1] ?? "");
  return texts.map((text) => text.replace(/\\n/g, " ").replace(/\\(.)/g, "$1")).join(" · ") || brief;
}

/**
 * A call's arguments by name, for one who opens it: text as it is, anything else as JSON. What the hub cut short
 * is no JSON any more, and is shown as the text in it.
 */
export function args(brief: string): [string, string][] {
  try {
    const given: unknown = JSON.parse(brief);
    if (given && typeof given === "object" && !Array.isArray(given)) {
      const text = (value: unknown) => (typeof value === "string" ? value : JSON.stringify(value));
      return Object.entries(given).map(([name, value]) => [name, text(value)]);
    }
  } catch {
    // Cut short.
  }
  return [["", gist(brief)]];
}

/** A thought on one line, without its marks: the first line that says something, or with `last` the latest. */
export function line(text: string, last = false): string {
  const lines = text.split("\n").map((line) => line.replace(/[*_`#>]+/g, "").trim());
  return (last ? lines.findLast(Boolean) : lines.find(Boolean)) ?? "";
}

/** Whether an input is a command, which the hub answers and never shows back. */
export function command(frame: ClientFrame): boolean {
  const [part, ...rest] = frame.type === "input" ? frame.parts : [];
  return !rest.length && part !== undefined && "text" in part && part.text.startsWith("/");
}

/**
 * Takes a durable frame at the timeline's end. The list is made anew, here and wherever it changes, and never
 * changed in place: a reactive timeline then watches the list as one thing, and each entry by itself.
 */
function append(t: Timeline, frame: HubFrame): void {
  const placed: Item[] = [];
  record(t, frame, placed);
  if (placed.length) t.items = [...t.items, ...placed];
}

/** Takes a frame as the socket brings it. */
export function apply(t: Timeline, frame: HubFrame): void {
  switch (frame.type) {
    case "ready":
      t.incognito = frame.incognito ?? false;
      // A resume brings again what the log holds after `newest`. A message from after it is dropped: the log's
      // come back, and a command's answer, which the log never held, goes as it would with the page.
      t.items = t.items.filter((item) => item.kind !== "message" || item.at <= t.newest);
      break;
    case "input":
    case "turn":
    case "done":
    case "incognito":
      // Read from the log during a resume, a frame can come twice.
      if (frame.seq <= t.newest) break;
      t.newest = frame.seq;
      if (frame.type === "incognito") t.incognito = frame.on;
      if (frame.type === "turn") t.queued = false;
      append(t, frame);
      break;
    // A `joined` shares its number with the `step` of the same record, so a resume must not start after it.
    case "joined":
    case "step":
    case "message":
    case "agent":
      append(t, frame);
      break;
    case "delta": {
      const r = reply(t, frame.turn);
      if (r.reason !== undefined) break;
      [t.live, r.wait] = [r, undefined];
      add(r.blocks, r.steady, frame.kind === "thinking" ? "thinking" : "text", frame.text);
      break;
    }
    case "status":
      if (frame.turn == null) t.queued = true;
      else reply(t, frame.turn).wait = { kind: frame.kind, eta: frame.eta ?? undefined };
      break;
    case "error":
      t.error = frame.message;
      break;
  }
}

/**
 * Lets go of the oldest entries, down to the newest `keep`, or a few more where one that would go shows
 * something later than one that stays begins. History then ends before what is kept, and a page of it brings
 * back what went.
 */
export function trim(t: Timeline, keep: number): void {
  // Where each entry begins: a reply with its turn, any other where it stands.
  const begins = (item: Item) => (item.kind === "reply" ? item.turn : item.at);
  let [cut, late, early] = [0, -Infinity, t.live?.turn ?? Infinity];
  // The latest thing shown before each place; then, from the end, the earliest begun at or after it.
  const before = t.items.map((item) => {
    const was = late;
    late = Math.max(late, item.at);
    return was;
  });
  for (let at = t.items.length - 1; at > 0 && !cut; at--) {
    early = Math.min(early, begins(t.items[at]!));
    if (at <= t.items.length - keep && before[at]! < early) cut = at;
  }
  if (!cut) return;
  for (const item of t.items.slice(0, cut)) {
    if (item.kind === "input") delete t.inputs[item.at];
    if (item.kind === "reply") delete t.turns[item.turn];
    // A card stays known, out of place: its next frame puts it at the end, and a page where it began.
    if (item.kind === "agent") item.at = Infinity;
  }
  [t.items, t.oldest, t.whole] = [t.items.slice(cut), early, false];
}

/** Takes a page of history, which ends before everything held; `limit` is how many frames were asked for. */
export function page(t: Timeline, frames: HubFrame[], limit: number): void {
  const [older, live]: [Item[], Reply | null] = [[], t.live];
  for (const frame of frames) record(t, frame, older);
  // Only the newest page can end in a turn under way.
  t.live = live ?? t.live;
  t.items = [...older, ...t.items];
  t.newest = Math.max(t.newest, frames.at(-1)?.seq ?? 0);
  t.oldest = frames[0]?.seq ?? t.oldest;
  t.whole = frames.length < limit;
}
