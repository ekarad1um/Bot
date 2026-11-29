// The page measures itself in a build made for it (scripts/measure.sh): how a talk of every kind of entry lines up,
// and how it fills a timeline of 10,000 entries, scrolls it and streams a long reply into it.

import { flushSync } from "svelte";

import { hub } from "./hub.svelte.ts";
import type { HubFrame, Shown } from "./protocol.ts";
import { apply, page } from "./timeline.ts";

/** The bars: frames a second while scrolling, and milliseconds a frame for the reply that streams. */
const BARS = { fps: 59, ms: 4 };

const frame = () => new Promise<number>((done) => requestAnimationFrame(done));
const rest = (ms: number) => new Promise((done) => setTimeout(done, ms));
const round = (n: number) => Math.round(n * 10) / 10;

/** The value a share `q` of `values` lie under. */
function under(values: number[], q: number): number {
  const sorted = [...values].sort((a, b) => a - b);
  return round(sorted[Math.min(sorted.length - 1, Math.floor(q * sorted.length))] ?? 0);
}

/** The usual and the worst of `values`. */
const spread = (values: number[]) => ({ p50: under(values, 0.5), worst: under(values, 1) });

const SAID = [
  (k: number) => `Answer ${k}: **item ${k}** is fine.`,
  (k: number) => `For ${k}, three things:\n\n1. the first\n2. the *second*\n3. the third, with \`code ${k}\`\n\nThat is all.`,
  (k: number) => `Here is the note on ${k}.\n\n> Quoted from the notebook.\n\n\`\`\`sh\ngrep -n "${k}" mind/notebook.md | head -3\n\`\`\`\n\nSee [the page](https://example.com/${k}).`,
  () => "Yes.",
  (k: number) => `| Day | Hours |\n|---|---|\n| Mon | ${k % 9} |\n| Tue | ${(k * 7) % 9} |\n\nA paragraph of some length follows the table, to wrap over two or three lines at a narrow width, number ${k}.`,
];

/** Exchange `k` of a talk as the hub's frames: an input and its reply, some with a thought and a call. */
function exchange(k: number): HubFrame[] {
  const [seq, ts] = [8 * k + 1, new Date(Date.UTC(2026, 0, 1) + k * 420_000).toISOString()];
  const channel = ["cli", "webui", "telegram:dm"][k % 3]!;
  const text = SAID[k % SAID.length]!(k);
  const step = (at: number, parts: Shown[]): HubFrame => ({ type: "step", seq: seq + at, turn: seq + 1, parts });
  const thought = k % 2 ? [{ thinking: `**Item ${k}**\n\nThe owner asks about item ${k}; the notebook has it.` }] : [];
  const call = { call: { id: "c1", name: "read", brief: `{"path":"mind/notes/${k}.md"}` } };
  const ended = { ended: { id: "c1", ok: k % 9 !== 0, brief: `Item ${k}: fine.` } };
  return [
    { type: "input", seq, ts, channel, id: `i${k}`, from: { owner: true }, parts: [{ text: `Question ${k}: what about item ${k}?` }] },
    { type: "turn", seq: seq + 1, ts, turn: seq + 1, cause: { kind: "input", ref: `i${k}` }, to: channel },
    { type: "joined", seq: seq + 2, turn: seq + 1, inputs: [seq] },
    ...(k % 3 ? [step(3, [...thought, { text }])] : [step(3, [...thought, call]), step(4, [ended]), step(5, [{ text }])]),
    { type: "done", seq: seq + 6, turn: seq + 1, reason: "completed", text },
  ];
}

/** A talk with every kind of entry in it, as the hub's frames, numbered after the ten thousand to come. */
function talk(): HubFrame[] {
  const [seq, ts] = [90_000, new Date().toISOString()];
  const said = "A paragraph, then:\n\n1. a step\n   - a point in it\n2. another\n\n- [x] a task done\n- [ ] a task to do\n- a plain point\n\n```sh\necho one\n```\n\n```\nno language\n```\n\n| Day | Hours |\n|---|---|\n| Mon | 6 |";
  return [
    { type: "input", seq, ts, channel: "telegram:dm", id: "t1", from: { owner: true }, parts: [{ text: "A question that is long enough to take two lines of a bubble at any width the page is likely to have." }] },
    { type: "turn", seq: seq + 1, ts, turn: seq + 1, cause: { kind: "input", ref: "t1" }, to: "telegram:dm" },
    { type: "joined", seq: seq + 2, turn: seq + 1, inputs: [seq] },
    { type: "step", seq: seq + 3, turn: seq + 1, parts: [{ thinking: "**A thought**\n\nOf two paragraphs." }, { text: "Looking…" }, { call: { id: "c1", name: "note", brief: '{"text":"A note.","pin":false}' } }] },
    { type: "agent", seq: seq + 4, id: "a1", title: "An agent at work", state: "working", for: "telegram:dm", plan: [{ content: "A first step", status: "completed" }, { content: "A second", status: "in_progress" }] },
    { type: "step", seq: seq + 5, turn: seq + 1, parts: [{ ended: { id: "c1", ok: true, brief: "n1" } }, { text: said }] },
    { type: "done", seq: seq + 6, turn: seq + 1, reason: "error", text: `Looking…\n\n${said}` },
    { type: "input", seq: seq + 7, ts, channel: "telegram:group", id: "t2", from: { owner: false, user: "someone" }, parts: [{ text: "Words of someone else." }] },
    { type: "incognito", seq: seq + 8, on: true },
    { type: "message", seq: seq + 9, to: "webui", parts: [{ text: "A message." }] },
    { type: "incognito", seq: seq + 10, on: false },
  ];
}

/**
 * How far apart places are that should be one, in CSS pixels, with every row of the talk open: the worst of each
 * kind, and over how many pairs. `off` names what is more than half a pixel out.
 */
async function aligned() {
  const out: Record<string, { pairs: number; worst: number }> = {};
  const off: string[] = [];
  const box = (node: Element) => node.getBoundingClientRect();
  const mid = (r: DOMRect) => (r.top + r.bottom) / 2;
  /** The first line of words under `node`. */
  const line = (node: Element | null | undefined): DOMRect | undefined => {
    const walker = document.createTreeWalker(node ?? document.createElement("i"), NodeFilter.SHOW_TEXT);
    for (let text = walker.nextNode(); text; text = walker.nextNode()) {
      const range = document.createRange();
      range.selectNodeContents(text);
      const first = text.nodeValue?.trim() && [...range.getClientRects()].find((r) => r.width > 0);
      if (first) return first;
    }
    return undefined;
  };
  const check = (kind: string, what: string, a?: number, b?: number) => {
    if (a === undefined || b === undefined) return;
    const apart = Math.round(Math.abs(a - b) * 100) / 100;
    const k = (out[kind] ??= { pairs: 0, worst: 0 });
    [k.pairs, k.worst] = [k.pairs + 1, Math.max(k.worst, apart)];
    if (apart > 0.5) off.push(`${kind}, ${what}: ${apart}`);
  };
  const all = (query: string, under: ParentNode = document) => [...under.querySelectorAll(query)];
  const [area, title, lock] = [document.querySelector<HTMLTextAreaElement>('[name="message"]')!, box(document.querySelector("h1")!), box(document.querySelector('header [aria-label="Lock"] svg')!)];
  const field = box(area.closest(".field")!);
  for (const button of all("button", area.closest("footer")!)) check("composer", button.ariaLabel ?? "", mid(box(button)), mid(box(area)));
  // The header's icons, its signs shown too, a button's as a sign's: each on the name's line, and each in a round of
  // 32 px, 4 px from the next as the composer's are, so 20 px apart.
  const was = [hub.state, hub.timeline.incognito] as const;
  [hub.state, hub.timeline.incognito] = ["offline", true];
  await rest(100);
  const icons = all("header svg").map(box);
  check("header", "signs shown", icons.length, 4);
  for (const icon of icons) check("header", "icon on the name's line", mid(icon), mid(title));
  for (const [i, icon] of icons.entries()) if (i) check("header", "icons apart", icon.left - icons[i - 1]!.right, 20);
  [hub.state, hub.timeline.incognito] = was;
  await rest(100);
  check("column", "left", title.left, field.left);
  check("column", "right", lock.right, field.right);
  // The talk runs the window's height under the header, which takes none of it: from the top down to the composer.
  const scroller = document.querySelector("main")!.parentElement!;
  const [talk, header] = [box(scroller), box(document.querySelector("header")!)];
  check("layout", "talk from the top", talk.top, 0);
  check("layout", "header over the talk", header.top, talk.top);
  check("layout", "talk down to the composer", talk.bottom, box(area.closest("footer")!).top);
  // It fades into the composer over as much of it as it fades under the header: the header's last quarter, kept at
  // the foot as the talk scrolls.
  check("layout", "fade over the composer", parseFloat(getComputedStyle(scroller, "::before").height), header.height / 4);
  check("layout", "fade kept at the foot", getComputedStyle(scroller, "::before").position === "sticky" ? 1 : 0, 1);
  // The header comes first, so the keys reach it first, and stays at the top over a talk too short to fill the window.
  const list = document.querySelector("main")!;
  check("layout", "header first for the keys", document.querySelector("header")!.compareDocumentPosition(list) & Node.DOCUMENT_POSITION_FOLLOWING ? 1 : 0, 1);
  list.style.display = "none";
  const kept = document.head.appendChild(Object.assign(document.createElement("style"), { textContent: "::-webkit-scrollbar { width: 15px }" }));
  await rest(50);
  check("layout", "header at the top over a short talk", box(document.querySelector("header")!).top, 0);
  // A scroll bar that takes room has it kept however short the talk, as the editor keeps it.
  check("layout", "a scroll bar's room kept over a short talk", scroller.offsetWidth - scroller.clientWidth > 0 ? 1 : 0, 1);
  kept.remove();
  list.style.display = "";
  await rest(50);
  for (const entry of all(".entry")) {
    const [icon, said] = [entry.querySelector(":scope > .path"), entry.querySelector(":scope > div")!];
    const first = said.firstElementChild;
    // A row is as tall as its line; words are taken by their own first line.
    const beside = first?.matches("div.min-w-0, p.flex") ? box(first.querySelector("button") ?? first) : line(said);
    if (icon) check("icon beside first line", said.textContent.trim().slice(0, 20), mid(box(icon)), beside && mid(beside));
    if (icon) check("gutter", "icon", box(icon).left < box(said).left ? box(icon).left : box(icon).right, box(icon).left < box(said).left ? title.left : lock.right);
    check("content", "edge", said.matches(".justify-self-end") ? box(said).right : box(said).left, said.matches(".justify-self-end") ? lock.right - 22 : title.left + 22);
  }
  for (const row of all("button[aria-expanded]")) {
    for (const part of row.children) check("row", row.textContent.trim().slice(0, 20), mid(part.tagName === "SPAN" ? (line(part) ?? box(part)) : box(part)), mid(box(row)));
    const [body, words] = [row.nextElementSibling?.firstElementChild, row.querySelector("span")];
    if (body && words && !row.closest(".rounded-xl")) check("row's body", row.textContent.trim().slice(0, 20), box(body).left, box(words).left);
  }
  for (const pre of all(".md pre")) {
    const [first, button, label] = [line(pre.querySelector("code")), pre.querySelector("button.copy"), getComputedStyle(pre, "::before")];
    if (button) check("code", "button and first line", mid(box(button)), first && mid(first));
    if (button && pre.hasAttribute("data-lang")) check("code", "language and button", box(pre).top + parseFloat(label.top) + parseFloat(label.height) / 2, mid(box(button)));
  }
  for (const list of all(".md ul, .md ol")) {
    const starts = [...list.children].map((item) => line(item)?.left);
    for (const start of starts) check("list", "words", start, starts[0]);
  }
  for (const card of all(".entry .rounded-xl")) {
    const head = line(card.querySelector("button span"));
    for (const item of all("ol > li", card)) check("card", "line", line(item)?.left, head?.left);
  }
  // The editor: its row the header's, so nothing moves as it opens and closes, Apply and the way out where the
  // header's two buttons are; its text with no border, in the composer's column from 4 px under the row.
  document.querySelector<HTMLButtonElement>('header [aria-label="Settings"]')!.click();
  await rest(300);
  const dialog = document.querySelector("dialog")!;
  const text = dialog.querySelector("textarea")!;
  const style = getComputedStyle(text);
  for (const [mine, theirs] of [["Apply", "Settings"], ["Close", "Lock"]]) {
    const [at, was] = [box(dialog.querySelector(`[aria-label="${mine}"]`)!), box(document.querySelector(`header [aria-label="${theirs}"]`)!)];
    check("editor", `${mine} where ${theirs} is, across`, at.left, was.left);
    check("editor", `${mine} where ${theirs} is, down`, at.top, was.top);
    check("editor", `${mine} as big as ${theirs}`, at.width, was.width);
  }
  // And so beside a scroll bar that takes room, as most do with a mouse, at any width.
  const bar = document.head.appendChild(Object.assign(document.createElement("style"), { textContent: "::-webkit-scrollbar { width: 15px }" }));
  await rest(100);
  for (const [mine, theirs] of [["Apply", "Settings"], ["Close", "Lock"]]) {
    const [at, was] = [box(dialog.querySelector(`[aria-label="${mine}"]`)!), box(document.querySelector(`header [aria-label="${theirs}"]`)!)];
    check("editor", `${mine} where ${theirs} is beside a scroll bar`, at.left, was.left);
  }
  bar.remove();
  await rest(100);
  // Apply is a round as the header's buttons are: its icon keeps their rhythm to the way out's, and its round, filled
  // once there is a change to apply, stands 12 px from that icon.
  const [apply, door] = [dialog.querySelector('[aria-label="Apply"]')!, box(dialog.querySelector('[aria-label="Close"] svg')!)];
  check("editor", "Apply and the way out apart", door.left - box(apply.querySelector("svg")!).right, 20);
  check("editor", "Apply's round and the way out apart", door.left - box(apply).right, 12);
  // Blurred under a veil that lets it through, and not dimmed beneath it as a dialog's backdrop is by default.
  const [boxed, glass] = [text.parentElement!, getComputedStyle(dialog)];
  const through = [/blur\(/.test(glass.backdropFilter), /[,/] 0?\.\d+\)$/.test(glass.backgroundColor), getComputedStyle(dialog, "::backdrop").backgroundColor === "rgba(0, 0, 0, 0)"];
  check("editor", "over the page as frosted glass", through.filter(Boolean).length, 3);
  check("editor", "no border", parseFloat(getComputedStyle(boxed).borderTopWidth), 0);
  const code = box(boxed);
  check("editor", "text 4 px under its row", code.top, box(dialog.querySelector('[aria-label="Close"]')!.parentElement!).bottom + 4);
  check("editor", "text, left", code.left, field.left);
  check("editor", "text, right", code.right, field.right);
  // A text of two lines, then its first two lines of colors against the box's own: where each starts, and in what.
  text.value = "[hub]\nlisten = 1";
  text.dispatchEvent(new Event("input", { bubbles: true }));
  await rest(100);
  const [one, two] = all(".code > div", dialog);
  check("editor", "colors, left", one && box(one).left, box(text).left + parseFloat(style.paddingLeft));
  check("editor", "colors, top", one && box(one).top, box(text).top + parseFloat(style.paddingTop));
  check("editor", "colors, line", one && two && box(two).top - box(one).top, parseFloat(style.lineHeight));
  check("editor", "colors, font", one && (getComputedStyle(one).font === style.font ? 0 : 1), 0);
  // Where the text is cut, its colors fade out over the 16 px around them, down and across, each fade kept where the
  // other is whole: added, either would fill the other's in.
  const faded = getComputedStyle(dialog.querySelector(".code")!);
  check("editor", "colors fade over their room, down and across", (faded.maskImage.match(/ 16px, rgb\(0, 0, 0\) calc\(100% - 16px\)/g) ?? []).length, 2);
  check("editor", "each fade kept by the other", /^intersect(, intersect)*$/.test(faded.maskComposite) ? 1 : 0, 1);
  // However short the text, its box goes down to the window's foot, with what is said under it ending there, and
  // starting where the text's lines do.
  check("editor", "a short text down to the foot", box(boxed.parentElement!.lastElementChild!).bottom, innerHeight);
  check("editor", "words under the text", line(boxed.nextElementSibling)?.left, one && box(one).left);
  // A text longer than the window has room for: the box still ends at the foot, with what is said under it.
  text.value = "x\n".repeat(300);
  text.dispatchEvent(new Event("input", { bubbles: true }));
  await rest(100);
  check("editor", "a long text down to the foot", box(boxed.parentElement!.lastElementChild!).bottom, innerHeight);
  check("editor", "a long text scrolls in its box", text.scrollHeight > text.clientHeight ? 1 : 0, 1);
  // The draft is kept while the dialog is shut: left short, so what is counted afterwards is the page's.
  text.value = "[hub]\nlisten = 1";
  text.dispatchEvent(new Event("input", { bubbles: true }));
  dialog.close();
  // The rail of days, given days before the talk's: left of the column, two gutters short of where the name starts,
  // its ticks starting at its edge nearest the talk, in the middle of the talk's height under the header; a day
  // pointed at named on the talk's side, level with its tick, off the rail by a little. A phone has no room for it.
  const hour = Math.floor(Date.now() / 3_600_000);
  hub.hours = [[hour - 24 * 9, 1, 3], [hour - 24 * 5, 2, 12], [hour - 24 * 2, 3, 1]];
  await rest(100);
  const rail = document.querySelector('[aria-label="Go to a day"]')!;
  if (innerWidth < 768) check("rail", "hidden on a phone", rail.getClientRects().length, 0);
  else {
    const [bar, ticks] = [box(rail), all(":scope > span", rail).map(box)];
    check("rail", "two gutters short of the column", bar.right, title.left - 32);
    check("rail", "in the middle of the talk's height", mid(bar), (header.bottom + talk.bottom) / 2);
    for (const tick of ticks) check("rail", "ticks from its edge", tick.right, bar.right);
    rail.dispatchEvent(new PointerEvent("pointermove", { clientY: mid(ticks[1]!), bubbles: true }));
    await rest(50);
    const label = box(rail.querySelector(":scope > span.absolute")!);
    check("rail", "name level with its tick", mid(label), mid(ticks[1]!));
    check("rail", "name off the rail", label.left, bar.right + 8);
    rail.dispatchEvent(new PointerEvent("pointerleave"));
    // The day in view, today's, drawn dark and no other; and a day still marked once the view is away from the end,
    // with the way back to the end in the column's middle, over where the talk's foot is.
    const dark = () => all(":scope > span:not(.absolute)", rail).reduce((n, tick) => 2 * n + (tick.className.includes("bg-neutral-900") ? 1 : 0), 0);
    await rest(50);
    check("rail", "the day in view drawn dark", dark(), 1);
    const far = scroller.appendChild(document.createElement("div"));
    far.style.cssText = "height: 3000px; flex: none";
    scroller.scrollTo({ top: -700 });
    await rest(200);
    check("rail", "a day marked with the way back shown", document.querySelector('[aria-label="To the end"]') && dark() ? 1 : 0, 1);
    far.remove();
    scroller.scrollTo({ top: 0 });
    await rest(100);
  }
  hub.hours = [];
  // A box above the talk makes it longer than the window. Beside a scroll bar that takes room, the talk and the
  // composer stay under the header, and the way back stands in the column's middle, 12 px over the composer.
  const above = scroller.appendChild(document.createElement("div"));
  above.style.cssText = "height: 3000px; flex: none";
  const scrollbar = document.head.appendChild(Object.assign(document.createElement("style"), { textContent: "::-webkit-scrollbar { width: 15px }" }));
  await rest(100);
  const path = document.querySelector(".entry > .path:not(.col-start-3)");
  check("column", "talk under the header beside a scroll bar", path ? box(path).left : undefined, box(document.querySelector("h1")!).left);
  // The header is the talk's own and as wide as what it scrolls, so the bar is drawn beside it, never under it.
  check("layout", "header clear of a scroll bar", box(document.querySelector("header")!).width, scroller.clientWidth);
  scroller.scrollTo({ top: -1000 });
  await rest(200);
  const [back, across, beside] = [document.querySelector('[aria-label="To the end"]'), (r: DOMRect) => (r.left + r.right) / 2, box(area.closest(".field")!)];
  const [start, end] = [box(document.querySelector("h1")!).left, box(document.querySelector('header [aria-label="Lock"] svg')!).right];
  check("column", "composer under the header beside a scroll bar, left", beside.left, start);
  check("column", "composer under the header beside a scroll bar, right", beside.right, end);
  check("way back", "in the middle of the column beside a scroll bar", back ? across(box(back)) : undefined, (start + end) / 2);
  scrollbar.remove();
  await rest(100);
  check("way back", "shown", back ? 1 : 0, 1);
  check("way back", "in the middle of the column", back ? across(box(back)) : undefined, across(field));
  check("way back", "over the composer", back ? field.top - box(back).bottom : undefined, 12);
  above.remove();
  scroller.scrollTo({ top: 0 });
  await rest(100);
  return { ...out, off };
}

/**
 * What comes in is looked at a frame later, as a scroll is, and never in the task that put it in: there, Chrome
 * carries a view under a gesture up by each page that comes, from page to page to the talk's start. What is
 * not so, as `aligned` names it.
 */
async function looked(box: Element) {
  let reads = 0;
  const height = Object.getOwnPropertyDescriptor(Element.prototype, "scrollHeight")!;
  Object.defineProperty(box, "scrollHeight", { configurable: true, get: () => (reads++, height.get!.call(box)) });
  flushSync(() => apply(hub.timeline, { type: "input", seq: hub.timeline.newest + 1, ts: new Date().toISOString(), channel: "cli", id: "late", from: { owner: true }, parts: [{ text: "One more." }] }));
  const off = reads ? [`paging, an entry that comes looked at in its task: ${reads} reads`] : [];
  await frame();
  await frame();
  if (!reads) off.push("paging, an entry that comes not looked at a frame later");
  delete (box as { scrollHeight?: number }).scrollHeight;
  return off;
}

/**
 * The long talk jumped to its middle at once, among blocks of entries never drawn: the rail's mark in each frame
 * after is one day or two days side by side, never none and never every day from the first, as a block not drawn
 * yet reads as its last entry's day. What is not so, as `aligned` names it.
 */
async function jump(box: Element) {
  const rail = document.querySelector('[aria-label="Go to a day"]')!;
  const off: string[] = [];
  box.scrollTop = -box.scrollHeight / 2;
  for (let n = 0; n < 4; n++) {
    await frame();
    const lit = [...rail.querySelectorAll(":scope > span")].flatMap((tick, i) => (tick.className.includes("bg-neutral-900") ? [i] : []));
    if (!lit.length || lit.length > 2 || lit.at(-1)! - lit[0]! >= lit.length) off.push(`rail, after a jump, frame ${n}: ${lit.length ? `${lit[0]} to ${lit.at(-1)}` : "none"} marked`);
  }
  box.scrollTop = 0;
  await rest(300);
  return off;
}

/**
 * The days in view are read twice after a scroll, at the header and the foot each time: counted, since a view the
 * browser moves as a block is drawn reads again by itself. What is not so, as `aligned` names it.
 */
async function twice(box: Element) {
  let reads = 0;
  const from = document.elementFromPoint.bind(document);
  document.elementFromPoint = (x: number, y: number) => (reads++, from(x, y));
  box.dispatchEvent(new Event("scroll"));
  for (let n = 0; n < 4; n++) await frame();
  delete (document as { elementFromPoint?: unknown }).elementFromPoint;
  return reads === 4 ? [] : [`rail, the days in view read ${reads} times after a scroll, not 4`];
}

/**
 * A glide to a day stops at a press, as at a wheel: on the scroll bar's thumb, a touch, a click in the talk. And a
 * way to a day stopped while it reads back moves nothing once its page comes, though another way runs by then. What
 * is not so, as `aligned` names it. The rail is a wide window's, so a phone has none of this.
 */
async function stops(box: Element) {
  const off: string[] = [];
  const rail = document.querySelector<HTMLButtonElement>('[aria-label="Go to a day"]');
  if (!rail || innerWidth < 768) return off;
  const days = [...new Set([...document.querySelectorAll("main li[data-day]")].map((li) => Number(li.getAttribute("data-day"))))].sort((a, b) => a - b);
  const top = () => Number(document.elementFromPoint(innerWidth / 2 + 32, 60)?.closest("[data-day]")?.getAttribute("data-day") ?? -1);
  const press = () => box.dispatchEvent(new PointerEvent("pointerdown", { bubbles: true }));
  // To the day `back` days before the newest, pointed at over its tick, then clicked: a page in the background has no
  // focus to give the rail, so its keys would start from no day.
  const to = (back: number) => {
    const [r, n] = [rail.getBoundingClientRect(), rail.querySelectorAll(":scope > span:not(.absolute)").length];
    rail.dispatchEvent(new PointerEvent("pointermove", { bubbles: true, clientY: r.top + ((n - 1 - back + 0.5) / n) * r.height }));
    rail.click();
  };
  box.scrollTop = 0;
  await rest(300);
  to(5);
  for (let n = 0; n < 3; n++) await frame();
  press();
  const at = box.scrollTop;
  for (let n = 0; n < 10; n++) await frame();
  if (Math.abs(box.scrollTop - at) >= 1) off.push(`glide, after a press: went on ${Math.round(Math.abs(box.scrollTop - at))} px`);
  // The talk's first day is a page back, which comes in 400 ms saying more is held; the way there is stopped, and one
  // to a day held runs. The stopped way asks for no page after.
  const [more, whole] = [hub.more, hub.timeline.whole];
  let asked = 0;
  [hub.more, hub.timeline.whole] = [() => new Promise<boolean>((done) => (asked++, setTimeout(() => done(true), 400))), false];
  to(days.length - 1);
  await frame();
  press();
  to(3);
  await rest(1500);
  if (top() !== days.at(-4)) off.push(`way to a day, stopped while it read: the view on day ${top()}, not ${days.at(-4)}`);
  if (asked !== 1) off.push(`way to a day, stopped while it read: asked for ${asked} pages, not 1`);
  [hub.more, hub.timeline.whole] = [more, whole];
  box.scrollTop = 0;
  await rest(300);
  return off;
}

/** Fills the timeline as 200 pages of history would, newest first; how long a page took to come in. */
async function fill() {
  const costs: number[] = [];
  for (let p = 199; p >= 0; p--) {
    const frames = Array.from({ length: 25 }, (_, n) => exchange(p * 25 + n)).flat();
    const before = performance.now();
    page(hub.timeline, frames, frames.length);
    await frame();
    costs.push(performance.now() - before);
  }
  // No hub is behind this page to ask for more.
  hub.timeline.whole = true;
  return spread(costs);
}

/** Takes an input at the timeline's end, twenty times; how long until the page had it laid out. */
async function append() {
  const t = hub.timeline;
  const costs: number[] = [];
  for (let n = 0; n < 20; n++) {
    await frame();
    const before = performance.now();
    apply(t, { type: "input", seq: t.newest + 1, ts: new Date().toISOString(), channel: "cli", id: `e${n}`, from: { owner: true }, parts: [{ text: `One more, ${n}.` }] });
    await Promise.resolve();
    void document.body.offsetHeight;
    costs.push(performance.now() - before);
  }
  return spread(costs);
}

/**
 * How this machine runs one small piece of work in a frame that is otherwise quiet, and in one kept busy: a
 * thread with little to do is run slowly by some machines, and then a frame's cost says more of the machine
 * than of the page.
 */
async function clock() {
  const work = () => {
    let sum = 0;
    for (let i = 0; i < 200_000; i++) sum += Math.sqrt(i + sum);
    return sum;
  };
  const timed = async (busy: number) => {
    const costs: number[] = [];
    for (let n = 0; n < 90; n++) {
      await frame();
      for (const until = performance.now() + busy; performance.now() < until; ) work();
      const before = performance.now();
      work();
      costs.push(performance.now() - before);
    }
    return under(costs, 0.5);
  };
  return { quiet: await timed(0), busy: await timed(10) };
}

/**
 * Waits for the browser to clear up after so much at once. A few seconds after the page goes quiet it stops it
 * once, for longer the slower the machine: seen as one long frame, which should be past before frames count.
 */
async function settle() {
  await rest(3000);
  for (let last = await frame(), until = last + 20_000; last < until; ) {
    const now = await frame();
    if (now - last > 50) break;
    last = now;
  }
  await rest(1000);
}

/** Scrolls `by` pixels a frame for 360 frames, and says how the frames came. */
async function scroll(box: Element, by: number) {
  const gaps: number[] = [];
  for (let n = 0, last = await frame(); n < 360; n++) {
    box.scrollTop += by;
    const now = await frame();
    gaps.push(now - last);
    last = now;
  }
  const fps = round(1000 / (gaps.reduce((a, b) => a + b, 0) / gaps.length));
  return { fps, p95: under(gaps, 0.95), worst: under(gaps, 1), over20ms: gaps.filter((gap) => gap > 20).length };
}

/** Streams a long reply in at 14 characters a frame, and times each frame's work on it. */
async function stream() {
  const t = hub.timeline;
  const text = Array.from({ length: 14 }, (_, n) => `Paragraph ${n}: the week had **several** things in it, some with \`code\`, and a [link](https://example.com/${n}).\n\n- a first point about item ${n}\n- a second, somewhat longer point, that wraps over the line at a narrow width\n\n${n % 3 ? "" : "```sh\ngrep -c item mind/notebook.md\n```\n\n"}`).join("");
  const [seq, ts] = [t.newest + 1, new Date().toISOString()];
  apply(t, { type: "input", seq, ts, channel: "webui", id: "m", from: { owner: true }, parts: [{ text: "Summarise the week, at length." }] });
  apply(t, { type: "turn", seq: seq + 1, ts, turn: seq + 1, cause: { kind: "input", ref: "m" }, to: "webui" });
  const [costs, laid]: [number[], number[]] = [[], []];
  for (let at = 0; at < text.length; at += 14) {
    // From the frame's start, through the render the delta asked for, to the layout that follows it.
    const began = frame().then(() => performance.now());
    apply(t, { type: "delta", seq: seq + 1, turn: seq + 1, seg: 0, kind: "text", text: text.slice(at, at + 14) });
    await Promise.resolve();
    await frame();
    const drawn = performance.now();
    void document.body.offsetHeight;
    costs.push(performance.now() - (await began));
    laid.push(performance.now() - drawn);
  }
  apply(t, { type: "done", seq: seq + 2, turn: seq + 1, reason: "completed", text });
  // `layout` is the part of each frame that was style and layout, not script.
  return { chars: text.length, frames: costs.length, p50: under(costs, 0.5), p95: under(costs, 0.95), worst: under(costs, 1), layout: under(laid, 0.5) };
}

/** Runs the measures and shows them, as text to read and to copy. */
export async function run(): Promise<void> {
  // Each measure can be taken again from the console, under a trace; `?idle` leaves them all to the console.
  Object.assign(window, { measure: { talk, aligned, fill, scroll, stream, append, clock, hub, page, apply } });
  // What is measured is a timeline as long as one read far back: nothing of it is let go at the end.
  hub.most = Infinity;
  if (location.search.includes("idle")) return;
  const out = document.createElement("pre");
  out.style.cssText = "position:fixed;inset:auto 8px 80px auto;z-index:9;max-width:92vw;max-height:70vh;overflow:auto;padding:12px;border-radius:12px;background:#111;color:#eee;font:12px/1.5 ui-monospace,monospace;white-space:pre-wrap";
  document.body.append(out);
  const say = (text: string) => (out.textContent = text);
  say("looking at how things line up…");
  page(hub.timeline, talk(), 0);
  await rest(300);
  for (const row of document.querySelectorAll<HTMLElement>('button[aria-expanded="false"]')) row.click();
  await rest(300);
  const lined = await aligned();
  lined.off.push(...(await looked(document.querySelector("main")!.parentElement!)), ...(await twice(document.querySelector("main")!.parentElement!)));
  // The timings are taken on a timeline of their own: the page forgets the talk, as it does when it is locked.
  hub.forget();
  say("filling 10,000 entries…");
  await rest(500);
  const paged = await fill();
  const box = document.querySelector(".overflow-y-auto")!;
  say("waiting for the browser to clear up…");
  await settle();
  say("scrolling…");
  // Up through entries never yet laid out, then down and up again through ones that were.
  const scrolled = [await scroll(box, -90), await scroll(box, 90), await scroll(box, -90)];
  box.scrollTop = 0;
  await rest(500);
  say("streaming…");
  const streamed = [await stream(), await stream()];
  const [appended, machine] = [await append(), await clock()];
  lined.off.push(...(await jump(box)), ...(await stops(box)));
  const fps = Math.min(...scrolled.map((pass) => pass.fps));
  // Where the browser tells: the memory this tab's script holds, the tab having shown nothing else before.
  const heap = (performance as { memory?: { usedJSHeapSize: number } }).memory?.usedJSHeapSize;
  const result = {
    scroll: fps >= BARS.fps ? "met" : "NOT MET",
    stream: streamed[0]!.p95 <= BARS.ms ? "met" : "NOT MET",
    aligned: lined.off.length ? "NOT WITHIN HALF A PIXEL" : "within half a pixel",
    bars: `at least ${BARS.fps} frames a second in each scroll; at most ${BARS.ms} ms a frame at the 95th in a hundred of a first long reply`,
    scrolled,
    streamed,
    lined,
    entries: hub.timeline.items.length,
    nodes: document.querySelectorAll("*").length,
    heapMB: heap && Math.round(heap / 2 ** 20),
    pageMs: paged,
    appendMs: appended,
    hidden: document.hidden ? "the tab was not in front: measure again" : undefined,
    machine: { ...machine, cores: navigator.hardwareConcurrency, pixels: `${innerWidth}x${innerHeight} @${devicePixelRatio}`, agent: navigator.userAgent },
  };
  say(JSON.stringify(result, null, 1));
}
