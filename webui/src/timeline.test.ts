import assert from "node:assert/strict";
import { readdirSync, readFileSync } from "node:fs";
import { test } from "node:test";

import { escaped, frames, trace } from "./frames.ts";
import { paint } from "./highlight.ts";
import type { ClientFrame, HubFrame, Shown } from "./protocol.ts";
import { apply, args, command, create, gist, line, page, settled, trim, under, type Item, type Timeline } from "./timeline.ts";
import { group } from "./runs.ts";
import { transcript } from "./transcript.ts";
import { days, moment, named, stamp } from "./when.ts";

/** A time `seq` minutes into a day. */
const when = (seq: number) => `2026-11-17T08:${String(seq).padStart(2, "0")}:00Z`;
const input = (seq: number, text: string, channel = "cli"): HubFrame => ({
  type: "input",
  seq,
  ts: when(seq),
  channel,
  id: `i${seq}`,
  from: { owner: true },
  parts: [{ text }],
});
const turn = (seq: number, to = "cli"): HubFrame => ({
  type: "turn",
  seq,
  ts: when(seq),
  turn: seq,
  cause: { kind: "input", ref: `i${seq - 1}` },
  to,
});
const joined = (seq: number, turn: number, ...inputs: number[]): HubFrame => ({ type: "joined", seq, turn, inputs });
const delta = (seq: number, turn: number, seg: number, text: string, kind = "text"): HubFrame => ({
  type: "delta",
  seq,
  turn,
  seg,
  kind,
  text,
});
const step = (seq: number, turn: number, ...parts: Shown[]): HubFrame => ({ type: "step", seq, turn, parts });
const noting = { call: { id: "c1", name: "note", brief: '{"text":"Likes tea."}' } };
const noted = { ended: { id: "c1", ok: true, brief: "Noted." } };
const done = (seq: number, turn: number, text: string, reason = "completed"): HubFrame => ({
  type: "done",
  seq,
  turn,
  reason,
  text,
});
const message = (seq: number, text: string, to = "webui"): HubFrame => ({ type: "message", seq, to, parts: [{ text }] });
const agent = (seq: number, state: string, more: object = {}): HubFrame => ({
  type: "agent",
  seq,
  id: "a1",
  title: "Book a table",
  state,
  for: "cli",
  ...more,
});

/** A timeline that has taken these frames from the socket. */
function after(...frames: HubFrame[]): Timeline {
  const t = create();
  for (const frame of frames) apply(t, frame);
  return t;
}

/** The blocks of the reply under way. */
const blocks = (t: Timeline) => t.live?.blocks ?? [];

/** Each item as its kind and place. */
const shown = (t: Timeline) => t.items.map((item) => `${item.kind} ${item.at}`);

/** The item at a place, as the kind the test expects. */
function at<K extends Item["kind"]>(t: Timeline, kind: K, place: number): Extract<Item, { kind: K }> {
  const item = t.items.find((item) => item.kind === kind && item.at === place);
  assert.ok(item, `no ${kind} at ${place} in ${shown(t)}`);
  return item as Extract<Item, { kind: K }>;
}

test("a reply streams last, and its end gives it its place after what it answers", () => {
  const t = after(input(1, "Note that I like tea."), turn(2), joined(3, 2, 1));
  assert.deepEqual(shown(t), ["input 1"]);
  const fresh = { kind: "reply", at: 2, turn: 2, to: "cli", cause: { kind: "input", ref: "i1" }, ts: when(2) };
  assert.deepEqual(t.live, { ...fresh, inputs: [1], blocks: [], steady: 0, stepped: 0 });

  for (const frame of [delta(3, 2, 0, "She likes tea.", "thinking"), delta(3, 2, 0, "Noting"), delta(3, 2, 0, " that…")]) {
    apply(t, frame);
  }
  const streamed = [...t.live!.blocks];
  assert.deepEqual(streamed, [
    { kind: "thinking", text: "She likes tea." },
    { kind: "text", text: "Noting that…" },
  ]);
  // The log's message of it says the same and adds the call; then the call's end, and the next message.
  apply(t, step(4, 2, { thinking: "She likes tea." }, { text: "Noting that…" }, noting));
  const call = blocks(t)[2];
  assert.ok(call?.kind === "tool" && call.ok === undefined, "a call still under way");
  for (const frame of [step(5, 2, noted), delta(5, 2, 1, "Noted."), step(6, 2, { text: "Noted." })]) apply(t, frame);
  assert.deepEqual(t.live?.blocks, [
    ...streamed,
    { kind: "tool", id: "c1", name: "note", brief: '{"text":"Likes tea."}', ok: true, result: "Noted." },
    { kind: "text", text: "Noted." },
  ]);
  assert.ok(streamed.every((block, i) => t.live?.blocks[i] === block), "what streamed stays the block it was");

  // An input that waited comes before the reply's end, and so before the reply.
  apply(t, input(7, "And coffee.", "webui"));
  apply(t, done(8, 2, "Noting that…\n\nNoted."));
  assert.equal(t.live, null);
  assert.deepEqual(shown(t), ["input 1", "input 7", "reply 8"]);
  const reply = at(t, "reply", 8);
  assert.deepEqual([reply.reason, reply.blocks.length], ["completed", 4]);
  assert.deepEqual([t.newest, at(t, "input", 7).ts], [8, when(7)]);
});

test("a step stands in place of what streamed of it where the two differ", () => {
  // The stream was joined late, so only the end of the first message was seen.
  const t = after(turn(2), delta(2, 2, 0, "tea.", "thinking"), delta(2, 2, 0, " that…"));
  apply(t, step(3, 2, { thinking: "She likes tea." }, { text: "Noting that…" }, noting));
  assert.deepEqual(t.live?.blocks.map((block) => (block.kind === "tool" ? block.name : block.text)), [
    "She likes tea.",
    "Noting that…",
    "note",
  ]);
  // Words of the next message never go on from a block the log has shown.
  apply(t, step(4, 2, noted));
  apply(t, delta(4, 2, 1, "Not"));
  apply(t, delta(4, 2, 1, "ed."));
  assert.deepEqual(t.live?.blocks.at(-1), { kind: "text", text: "Noted." });
  assert.equal(t.live?.blocks.length, 4);
  // A message that said more than streamed, in pieces with a thought between, and one that said less.
  apply(t, step(5, 2, { text: "Not" }, { text: "ed, " }, { thinking: "Hm." }, { text: "twice." }));
  assert.deepEqual(t.live?.blocks.slice(3), [
    { kind: "text", text: "Noted, " },
    { kind: "thinking", text: "Hm." },
    { kind: "text", text: "twice." },
  ]);
  apply(t, delta(5, 2, 2, "A long goodbye"));
  apply(t, delta(5, 2, 2, "Hm", "thinking"));
  apply(t, step(6, 2, { text: "A long goodbye" }));
  assert.deepEqual(t.live?.blocks.slice(6), [{ kind: "text", text: "A long goodbye" }]);
  // Words that go on with no call between are the next message's: they do not grow the block before.
  apply(t, delta(6, 2, 3, "Again"));
  assert.deepEqual(t.live?.blocks.slice(6), [
    { kind: "text", text: "A long goodbye" },
    { kind: "text", text: "Again" },
  ]);
  // The same words, thought as they streamed and said as the log has them.
  for (const frame of [step(7, 2, { text: "Again" }), delta(7, 2, 4, "Once more", "thinking")]) apply(t, frame);
  apply(t, step(8, 2, { text: "Once more" }));
  assert.deepEqual(t.live?.blocks.slice(8), [{ kind: "text", text: "Once more" }]);
});

test("a step the log repeats during a resume is taken once, and a call ends once it is known", () => {
  const frames = [turn(2), step(3, 2, { text: "Noting that…" }, noting), step(4, 2, noted)];
  const t = after(...frames, ...frames.slice(1));
  assert.deepEqual(t.live?.blocks, [
    { kind: "text", text: "Noting that…" },
    { kind: "tool", id: "c1", name: "note", brief: '{"text":"Likes tea."}', ok: true, result: "Noted." },
  ]);
  assert.deepEqual([t.live?.steady, t.live?.stepped, t.newest], [2, 4, 2]);
  // The end of a call that was never shown changes nothing; a call that failed says why.
  apply(t, step(5, 2, { ended: { id: "c9", ok: true, brief: "?" } }, { ended: { id: "c1", ok: false, brief: "No room." } }));
  assert.deepEqual(t.live?.blocks.length, 2);
  const call = t.live?.blocks[1];
  assert.deepEqual(call?.kind === "tool" && [call.ok, call.result], [false, "No room."]);
  // A provider that numbers its calls anew in each message gives two calls of a turn one id: an end is the
  // last one's.
  for (const frame of [step(6, 2, noting), step(7, 2, noted)]) apply(t, frame);
  assert.deepEqual(
    blocks(t).map((block) => block.kind === "tool" && block.ok),
    [false, false, true],
  );
});

test("a reply's end adds the words no step held, and none that were said", () => {
  // The model could not be reached after it had said something: what was said stays, and why it ended follows.
  const failed = after(turn(2), step(3, 2, { thinking: "Let me think" }, { text: "The answer is" }, noting));
  apply(failed, done(4, 2, "Sorry, I could not reach the model: timeout", "error"));
  assert.deepEqual(at(failed, "reply", 4).blocks.map((block) => block.kind === "text" && block.text), [
    false,
    "The answer is",
    false,
    "Sorry, I could not reach the model: timeout",
  ]);

  // The end joins the steps' words with blank lines; said after a restart, it holds only the last of them.
  const said = [turn(2), step(3, 2, { text: "Looking…" }, noting), step(4, 2, { text: "Found" }, { text: " it." })];
  for (const text of ["Looking…\n\nFound it.", "Found it.", ""]) {
    const t = after(...said, done(5, 2, text));
    assert.equal(at(t, "reply", 5).blocks.length, 3, JSON.stringify(text));
  }
  // A turn that said nothing, and one that ended at its limit with a line of the hub's, which it had only
  // thought.
  const limit = "I ran out of steps.";
  const quiet = after(turn(2), done(3, 2, ""), turn(4), step(5, 4, { thinking: limit }, noting), done(6, 4, limit));
  assert.deepEqual(at(quiet, "reply", 3).blocks, []);
  assert.deepEqual(at(quiet, "reply", 6).blocks.at(-1), { kind: "text", text: limit });
});

test("a frame the log repeats during a resume is taken once", () => {
  const frames = [input(1, "Hi"), turn(2), joined(3, 2, 1), step(4, 2, { text: "Hello." }), done(5, 2, "Hello.")];
  const t = after(...frames, ...frames);
  assert.deepEqual(shown(t), ["input 1", "reply 5"]);
  assert.deepEqual(at(t, "reply", 5).inputs, [1]);
  // What streams in late for an ended turn changes nothing.
  apply(t, delta(5, 2, 0, " More."));
  assert.deepEqual(at(t, "reply", 5).blocks, [{ kind: "text", text: "Hello." }]);
  assert.equal(t.live, null);
});

test("a resume after inputs joined at a step brings that step back", () => {
  // A steer that joins with a batch's results is one record: its `joined` and its `step` share a number.
  const t = after(input(1, "Plan a trip"), turn(2), input(3, "by train"), joined(4, 2, 3));
  assert.equal(t.newest, 3, "the connection ended between the two frames of record 4");
  for (const frame of [joined(4, 2, 3), step(4, 2, noting, noted)]) apply(t, frame);
  assert.deepEqual(t.live?.inputs, [3]);
  assert.equal(t.live?.stepped, 4);
});

test("inputs that steer a turn join the ones it started with", () => {
  // A turn may take the owner's input before one that came first; a reply quotes them as they came.
  const said = [input(1, "Plan a trip"), input(2, "to Kyoto"), turn(3), joined(4, 3, 2, 1)];
  const t = after(...said, input(5, "by train"), joined(6, 3, 5, 2));
  assert.deepEqual(t.live?.inputs, [1, 2, 5]);
});

test("a resume drops the messages after the newest durable frame, and the log's come back", () => {
  const t = after(input(1, "Hi"), turn(2), done(3, 2, "Hello."));
  // A command's answer carries the last number; then a subagent's message with its own.
  apply(t, message(3, "Nothing is running."));
  apply(t, agent(4, "closed"));
  apply(t, message(5, "The table is booked."));
  assert.deepEqual(shown(t), ["input 1", "reply 3", "message 3", "agent 4", "message 5"]);
  assert.equal(t.newest, 3, "a message may be an answer, so a resume does not start after it");

  // The log brings its message and the agent's change again; the card takes it as nothing new.
  apply(t, { type: "ready", seq: 5, channel: "webui", agent: "bot" });
  assert.deepEqual(shown(t), ["input 1", "reply 3", "message 3", "agent 4"]);
  for (const frame of [agent(4, "closed"), message(5, "The table is booked.")]) apply(t, frame);
  assert.deepEqual(shown(t), ["input 1", "reply 3", "message 3", "agent 4", "message 5"]);
});

test("a page of history goes before what is held, whole turns at a time", () => {
  const t = create();
  // The newest page: an exchange, then a turn under way that has made a call.
  const trip = [input(12, "Plan a trip"), turn(13), joined(14, 13, 12), step(15, 13, { text: "Kyoto it is." })];
  const hotel = [input(18, "And the hotel?"), turn(19), joined(20, 19, 18), step(21, 19, { text: "Looking…" }, noting)];
  page(t, [...trip, done(16, 13, "Kyoto it is."), ...hotel], 9);
  assert.deepEqual(shown(t), ["input 12", "reply 16", "input 18"]);
  assert.deepEqual([t.newest, t.oldest, t.whole], [21, 12, false]);
  assert.deepEqual([t.live?.turn, t.live?.inputs, t.live?.blocks.length], [19, [18], 2]);
  // The socket may bring the last step again, and then what streams after it.
  apply(t, step(21, 19, { text: "Looking…" }, noting));
  apply(t, delta(21, 19, 1, "Found"));
  assert.equal(t.live?.blocks.length, 3);

  // The page before it, which is the first there is.
  page(t, [input(7, "Hi"), turn(8, "webui"), joined(9, 8, 7), step(10, 8, { text: "Hello." }), done(11, 8, "Hello.")], 100);
  assert.deepEqual(shown(t), ["input 7", "reply 11", "input 12", "reply 16", "input 18"]);
  assert.deepEqual([t.newest, t.oldest, t.whole], [21, 7, true]);
  assert.deepEqual([at(t, "reply", 11).to, at(t, "reply", 11).blocks], ["webui", [{ kind: "text", text: "Hello." }]]);
  assert.deepEqual([t.live?.turn, t.live?.blocks.length], [19, 3], "the turn under way stays the one that streams");
  assert.equal(t.inputs[7]?.parts.length, 1);

  // Nothing older: the page comes back empty.
  page(t, [], 100);
  assert.deepEqual([t.oldest, t.whole, t.items.length], [7, true, 5]);
});

test("an agent has one card, where it first appeared, showing the newest of it", () => {
  const plan = [{ content: "Call the restaurant", status: "in_progress" as const }];
  const t = after(input(1, "Book a table"), agent(3, "working"), input(4, "Thanks"));
  // What streams between its changes carries the last number, again and again.
  apply(t, agent(4, "working", { plan, tail: "Dial" }));
  apply(t, agent(4, "working", { tail: "Dialling…" }));
  assert.deepEqual(shown(t), ["input 1", "agent 3", "input 4"]);
  assert.deepEqual(at(t, "agent", 3).plan, plan);

  // A change of state says nothing of the plan, which stays; a frame from before changes nothing.
  apply(t, agent(6, "input_required"));
  apply(t, agent(3, "working"));
  const card = at(t, "agent", 3);
  assert.deepEqual([card.state, card.seen, card.plan, card.tail], ["input_required", 6, plan, "Dialling…"]);
  assert.equal(t.items.filter((item) => item.kind === "agent").length, 1);
});

test("an older page moves an agent's card to where it began, with what it shows now", () => {
  const t = create();
  page(t, [input(7, "Any news?"), agent(8, "closed")], 2);
  page(t, [input(1, "Book a table"), agent(2, "working"), agent(5, "input_required")], 100);
  assert.deepEqual(shown(t), ["input 1", "agent 2", "input 7"]);
  assert.deepEqual([t.agents.a1?.state, t.agents.a1?.seen], ["closed", 8]);
});

test("incognito is marked where it turned, and known now", () => {
  const t = after({ type: "ready", seq: 4, channel: "webui", agent: "bot", incognito: true });
  assert.equal(t.incognito, true);
  // A hub that says nothing of it has it off, whatever held before.
  apply(t, { type: "ready", seq: 4, channel: "webui", agent: "bot" });
  assert.equal(t.incognito, false);
  apply(t, { type: "incognito", seq: 5, on: true });
  assert.equal(t.incognito, true);
  apply(t, input(6, "My PIN is 1234"));
  apply(t, { type: "incognito", seq: 7, on: false });
  assert.equal(t.incognito, false);
  assert.deepEqual(shown(t), ["incognito 5", "input 6", "incognito 7"]);
  assert.deepEqual([at(t, "incognito", 5).on, at(t, "incognito", 7).on], [true, false]);
  // A page's marks are history: they do not say what holds now.
  page(t, [{ type: "incognito", seq: 2, on: true }], 100);
  assert.equal(t.incognito, false);
  assert.deepEqual(shown(t), ["incognito 2", "incognito 5", "input 6", "incognito 7"]);
});

test("a turn that waits says so until it goes on, and an input queued until its turn starts", () => {
  const t = after(turn(2), { type: "status", seq: 2, kind: "retry", turn: 2, eta: 1500 });
  assert.deepEqual(t.live?.wait, { kind: "retry", eta: 1500 });
  apply(t, delta(2, 2, 0, "Here"));
  assert.equal(t.live?.wait, undefined);
  // A retried call that only calls a tool goes on with a step, and no word streams first.
  apply(t, { type: "status", seq: 2, kind: "retry", turn: 2, eta: 3000 });
  apply(t, step(3, 2, noting));
  assert.equal(t.live?.wait, undefined);

  apply(t, { type: "status", seq: 2, kind: "queued" });
  assert.equal(t.queued, true);
  apply(t, { type: "status", seq: 2, kind: "retry", turn: 2, eta: 3000 });
  apply(t, done(3, 2, "Here"));
  assert.equal(at(t, "reply", 3).wait, undefined);
  assert.equal(t.queued, true);
  apply(t, turn(5));
  assert.equal(t.queued, false);
});

test("what the hub refuses is kept in its words", () => {
  const t = after({ type: "error", seq: 0, code: "bad_frame", message: "unknown field `x`", fatal: false });
  assert.equal(t.error, "unknown field `x`");
});

test("a talk the hub's own tests recorded shows alike as it streamed and from history", () => {
  // Written by crates/daemon/tests/hub.rs from what an observer got, and from `/history` afterwards.
  const file = readFileSync(new URL("./talk.json", import.meta.url), "utf8");
  const talk = JSON.parse(file) as { live: HubFrame[]; history: HubFrame[] };
  const live = after(...talk.live);
  const kept = create();
  page(kept, talk.history, 100);

  const places = ["input 1", "reply 6", "input 7", "reply 13", "incognito 14", "message 14", "incognito 15", "message 15"];
  assert.deepEqual(shown(live), places);
  // A command's answer is not in the log, so history has none.
  assert.deepEqual(shown(kept), places.filter((place) => !place.startsWith("message")));
  assert.deepEqual([live.live, live.newest, live.incognito], [null, 15, false]);
  assert.deepEqual([kept.live, kept.newest, kept.oldest, kept.whole], [null, 15, 1, true]);

  // The photo is named by where the hub keeps it, and its bytes are not sent again.
  const [words, photo] = at(live, "input", 1).parts;
  assert.deepEqual(words, { text: "What is this?" });
  assert.ok(photo && "image" in photo && /^inbox\/[0-9a-f]{32}\.png$/.test(photo.image.path ?? ""), JSON.stringify(photo));
  assert.ok(!("data" in photo.image));

  assert.deepEqual(at(live, "reply", 6).blocks, [
    { kind: "thinking", text: "A photo of a fern." },
    { kind: "text", text: "A fern." },
  ]);
  const missing = "Cannot open old-notes.txt: no such file or directory.";
  assert.deepEqual(at(live, "reply", 13).blocks, [
    { kind: "thinking", text: "Two files may hold them." },
    { kind: "text", text: "Reading your notes…" },
    { kind: "tool", id: "c1", name: "read", brief: '{"path":"notes.txt"}', ok: true, result: "Buy milk.\n" },
    { kind: "tool", id: "c2", name: "read", brief: '{"path":"old-notes.txt"}', ok: false, result: missing },
    { kind: "text", text: "They say: buy milk." },
  ]);
  // From history a reply is what it was as it streamed: the log gives every step of it.
  assert.deepEqual(kept.turns, live.turns);
  assert.deepEqual(kept.inputs, live.inputs);
  assert.deepEqual([at(live, "incognito", 14).on, at(live, "incognito", 15).on], [true, false]);
  assert.equal(at(live, "message", 14).to, "webui");
});

test("a page loaded anew at any moment of a talk ends up showing what one that watched it all shows", () => {
  const file = readFileSync(new URL("./talk.json", import.meta.url), "utf8");
  const talk = JSON.parse(file) as { live: HubFrame[]; history: HubFrame[] };
  const watched = after(...talk.live);
  const logged = new Set(talk.history.map((frame) => `${frame.type} ${frame.seq}`));
  for (let cut = 0; cut <= talk.live.length; cut++) {
    // What the log held by then comes as a page; the socket brings the rest, the log's frames from where the
    // page ended, some of them again.
    const [before, rest] = [talk.live.slice(0, cut), talk.live.slice(cut)];
    const held = before.filter((frame) => logged.has(`${frame.type} ${frame.seq}`));
    const t = create();
    page(t, held, 100);
    apply(t, { type: "ready", seq: before.at(-1)?.seq ?? 0, channel: "webui", agent: "bot" });
    for (const frame of [...held.slice(-3), ...rest]) apply(t, frame);
    assert.deepEqual(t.turns, watched.turns, `loaded after ${cut} frames`);
    assert.deepEqual(t.inputs, watched.inputs, `loaded after ${cut} frames`);
    assert.deepEqual([t.live, t.incognito], [null, false]);
  }
});

test("entries lie in runs by their numbers, each run with what its entries show besides themselves", () => {
  const at = (day: number, hour: number, minute = 0) => new Date(2026, 10, day, hour, minute);
  const said = (seq: number, when: Date): Item => ({ kind: "input", at: seq, ts: when.toISOString(), channel: "cli", from: { owner: true }, parts: [] });
  const mark = (seq: number, on: boolean): Item => ({ kind: "incognito", at: seq, on });
  const now = at(19, 15).getTime();
  const items = [said(1, at(19, 10)), said(100, at(19, 10, 5)), mark(127, true), said(128, at(19, 10, 10)), said(300, at(19, 12)), mark(301, false), said(302, at(19, 12, 1))];
  // The reply under way has its turn's number, and comes last all the same.
  const live: Item = { kind: "reply", at: 5, turn: 5, to: "cli", ts: at(19, 14).toISOString(), inputs: [], blocks: [], steady: 0, stepped: 0 };
  const runs = group([...items, live], false, [], now, "en-GB");
  const places = (list: typeof runs) => list.map((run) => [run.key, ...run.items.map((item) => item.at)]);
  assert.deepEqual(places(runs), [[0, 1, 100, 127], [1, 128], [2, 300, 301, 302, 5]]);
  assert.deepEqual(runs.map((run) => run.before?.at), [undefined, 127, 128]);
  // The band lies from one mark to the other; the time stands at the day's first entry and after a long quiet,
  // and an entry that tells no time, as a mark, changes nothing of that.
  assert.deepEqual(runs.map((run) => run.band), [[false, false, true], [true], [true, true, false, false]]);
  assert.deepEqual(runs.map((run) => run.times), [["today 10:00", undefined, undefined], [undefined], ["12:00", undefined, undefined, "14:00"]]);

  // A run that holds what it held is the very run it was.
  const kept = (list: typeof runs) => list.map((run) => runs.includes(run));
  assert.deepEqual(kept(group([...items, live], false, runs, now, "en-GB")), [true, true, true]);
  // One more entry: its run alone is new. Where another entry has taken one's place, so are its run and the
  // run after, which looks at it; and where it is no run's last, its run alone.
  assert.deepEqual(kept(group([...items, said(303, at(19, 12, 3)), live], false, runs, now, "en-GB")), [true, true, false]);
  assert.deepEqual(kept(group([...items.slice(0, 3), said(128, at(19, 10, 10)), ...items.slice(4), live], false, runs, now, "en-GB")), [true, false, false]);
  assert.deepEqual(kept(group([items[0]!, said(100, at(19, 10, 5)), ...items.slice(2), live], false, runs, now, "en-GB")), [false, true, true]);
  // A page before, of the day before: its run is new, and the run it now stands ahead of, which looks at it.
  const paged = group([said(-200, at(18, 23)), ...items, live], false, runs, now, "en-GB");
  assert.deepEqual([places(paged)[0], kept(paged)], [[-2, -200], [false, false, true, true]]);
  assert.deepEqual(paged[1]?.times, ["today 10:00", undefined, undefined]);
  // Each entry's day, which the rail of days finds it by: an entry that tells no time is of the day before it.
  const [d18, d19] = [moment(at(18, 23).getTime()).day, moment(at(19, 10).getTime()).day];
  assert.deepEqual(paged.map((run) => run.days), [[d18], [d19, d19, d19], [d19], [d19, d19, d19, d19]]);
  assert.deepEqual(group([mark(-300, true), ...items], false, [], now).flatMap((run) => run.days).slice(0, 2), [undefined, d19]);
  // Incognito turned on now reaches back to the mark that turned it off; a new day renames the old one.
  assert.deepEqual(kept(group([...items, live], true, runs, now, "en-GB")), [true, true, false]);
  assert.deepEqual(kept(group([...items, live], false, runs, at(20, 9).getTime(), "en-GB")), [false, true, true]);
  // With no reply under way, an entry more at the end of a run makes that run a new one too.
  const quiet = group(items, false, [], now, "en-GB");
  const grown = group([...items, said(303, at(19, 12, 3))], false, quiet, now, "en-GB");
  assert.deepEqual(grown.map((run) => quiet.includes(run)), [true, true, false]);
  assert.equal(grown[2]?.items.length, 4);
  assert.deepEqual(group([], false, runs, now), []);
});

test("every icon a place shows by name is one the page draws", () => {
  // A name in the markup is checked by no compiler: a slip would show nothing.
  const source = (name: string) => readFileSync(new URL(name, import.meta.url), "utf8");
  const drawn = new Set([...source("./icons.ts").matchAll(/^ {2}"?([a-z-]+)"?: [A-Z]\w*,$/gm)].map((found) => found[1]));
  assert.ok(drawn.size > 30, `${drawn.size} icons read from icons.ts`);
  const files = readdirSync(new URL(".", import.meta.url)).filter((name) => name.endsWith(".svelte"));
  const shown = files.flatMap((name) => [...source(`./${name}`).matchAll(/href="#i-([a-z-]+)"/g)].map((found) => found[1]));
  assert.ok(shown.length > 20, `${shown.length} icons shown by name`);
  assert.deepEqual(shown.filter((name) => !drawn.has(name)), []);
  // And one named by what it stands for: a path, a tool, a step, a line of a transcript.
  const named = source("./icons.ts") + (/const sign.+/.exec(source("./Card.svelte"))?.[0] ?? "");
  const meant = [...named.matchAll(/(?:: |\?\? )"([a-z-]+)"/g)].map((found) => found[1]!);
  assert.ok(meant.length > 20, `${meant.length} icons named for a path, a tool, a step or a line`);
  assert.deepEqual(meant.filter((name) => !drawn.has(name)), []);
});

test("a tool's call is shown by the text among its arguments", () => {
  assert.equal(gist('{"path":"notes.txt"}'), "notes.txt");
  assert.equal(gist('{"text":"Likes \\"green\\" tea.\\nAnd ferns.","pin":true}'), 'Likes "green" tea. And ferns.');
  assert.equal(gist('{"what":["n1","#1"],"holds":"Keeps the Android."}'), "n1 · #1 · Keeps the Android.");
  // Cut short by the hub, with its mark; and with no text, or no JSON, as it came.
  assert.equal(gist('{"title":"Book Taberna, Sat 20:00, 4","task":"Go to the booki…'), "Book Taberna, Sat 20:00, 4 · Go to the booki…");
  assert.equal(gist('{"limit":5}'), '{"limit":5}');
  assert.equal(gist("{}"), "{}");
});

test("an agent's transcript reads as what it was told, said, thought, did and asked", () => {
  const update = (update: object) => ({ in: { id: null, method: "session/update", params: { sessionId: "s", update } } });
  const chunk = (kind: string, text: string) => update({ sessionUpdate: kind, content: { type: "text", text } });
  const file = [
    { ts: "t", out: { prompt: "Book a table for four." } },
    chunk("agent_thought_chunk", "First the"),
    chunk("agent_thought_chunk", " booking page."),
    chunk("agent_message_chunk", "Opening the "),
    chunk("agent_message_chunk", "page…"),
    update({ sessionUpdate: "plan", entries: [{ content: "Open the page", status: "in_progress" }] }),
    update({ sessionUpdate: "tool_call", toolCallId: "t1", title: "fetch", kind: "fetch", status: "pending" }),
    update({ sessionUpdate: "tool_call", toolCallId: "t2", title: "Run `ls`", status: "pending" }),
    update({ sessionUpdate: "tool_call_update", toolCallId: "t1", title: "Fetch taberna.example", status: "completed" }),
    update({ sessionUpdate: "tool_call_update", toolCallId: "t2", status: "failed" }),
    update({ sessionUpdate: "tool_call_update", toolCallId: "t9", status: "completed" }),
    update({ sessionUpdate: "tool_call", toolCallId: "t3", title: "Read notes", status: "pending" }),
    update({ sessionUpdate: "tool_call_update", toolCallId: "t3", status: "in_progress" }),
    chunk("agent_message_chunk", "20:00 is taken."),
    update({ sessionUpdate: "plan", entries: [{ content: "Open the page", status: "completed" }, { content: "Book", status: "pending" }] }),
    { in: { id: 7, method: "session/request_permission", params: { toolCall: { title: "Book 21:00" } } } },
    { out: { id: 7, result: { outcome: "selected" }, error: null } },
    { in: { id: 8, method: "elicitation/create", params: { message: "19:30 or 21:00?" } } },
    { out: { id: 8, result: null, error: "The owner did not answer." } },
    { out: { steer: "21:00 is fine." } },
    { out: { cancel: "the turn's time limit" } },
    { in: { error: "The model refused." } },
  ];
  // A line cut short by a crash is passed over, wherever it is.
  const rows = file.map((line) => JSON.stringify(line));
  const text = [...rows.slice(0, 3), '{"in":{"method":"sess', ...rows.slice(3), "", ""].join("\n");
  const read = transcript(text);
  // The plan is the one it last gave, whole.
  assert.deepEqual(read.plan, [
    { content: "Open the page", status: "completed" },
    { content: "Book", status: "pending" },
  ]);
  assert.deepEqual(read.lines, [
    { kind: "task", text: "Book a table for four." },
    { kind: "thought", text: "First the booking page." },
    { kind: "said", text: "Opening the page…" },
    { kind: "tool", text: "Fetch taberna.example", ok: true },
    { kind: "tool", text: "Run `ls`", ok: false },
    { kind: "tool", text: "Read notes" },
    { kind: "said", text: "20:00 is taken." },
    { kind: "asked", text: "Book 21:00" },
    { kind: "note", text: '{"outcome":"selected"}' },
    { kind: "asked", text: "19:30 or 21:00?" },
    { kind: "note", text: "The owner did not answer." },
    { kind: "task", text: "21:00 is fine." },
    { kind: "note", text: "the turn's time limit" },
    { kind: "note", text: "The model refused." },
  ]);
  assert.deepEqual(transcript(""), { plan: [], lines: [] });
});

test("a call that is opened shows its arguments by name, and a thought folds to a line", () => {
  assert.deepEqual(args('{"text":"Likes \\"green\\" tea.\\nAnd ferns.","pin":true,"what":["n1"],"to":null}'), [
    ["text", 'Likes "green" tea.\nAnd ferns.'],
    ["pin", "true"],
    ["what", '["n1"]'],
    ["to", "null"],
  ]);
  // What the hub cut short, or what is no list of names, is shown as the text in it.
  assert.deepEqual(args('{"title":"Book Taberna","task":"Go to the booki…'), [["", "Book Taberna · Go to the booki…"]]);
  assert.deepEqual(args('["a","b"]'), [["", "a · b"]]);
  assert.deepEqual(args("7"), [["", "7"]]);
  assert.deepEqual(args("{}"), []);

  const thought = "\n**Splitting the request**\n\nTwo things are asked.\n\n## Finding `the` notes\n> A search, _then_ a read.\n\n";
  assert.equal(line(thought), "Splitting the request");
  assert.equal(line(thought, true), "A search, then a read.");
  assert.equal(line(" \n"), "");
});

test("the time stands before the first entry of a day and after a long quiet, in the browser's words", () => {
  // Local times, so the test reads the same wherever it runs.
  const at = (day: number, hour: number, minute = 0) => moment(new Date(2026, 10, day, hour, minute).getTime());
  const now = at(19, 15);
  assert.equal(stamp(at(19, 11, 2), undefined, now, "en-GB"), "today 11:02");
  assert.equal(stamp(at(18, 18, 12), undefined, now, "en-GB"), "yesterday 18:12");
  assert.equal(stamp(at(17, 23, 59), undefined, now, "en-GB"), "Tue 17 Nov 23:59");
  assert.match(stamp(at(19, 0, 0), at(18, 23, 59), now, "en-GB") ?? "", /^today 0?0:00$/, "a new day, a minute on");
  // The same day: nothing soon after, and the time alone after more than an hour.
  assert.equal(stamp(at(19, 12, 2), at(19, 11, 2), now, "en-GB"), undefined);
  assert.equal(stamp(at(19, 12, 3), at(19, 11, 2), now, "en-GB"), "12:03");
  assert.equal(stamp(at(17, 12, 3), at(17, 11, 2), now, "en-GB"), "12:03");
  // Long ago the year tells too; a time that is none says nothing.
  assert.equal(stamp(moment(new Date(2025, 0, 5, 18, 30).getTime()), undefined, now, "en-GB"), "Sun, 5 Jan 2025 18:30");
  assert.equal(stamp(moment(Number.NaN), undefined, now, "en-GB"), undefined);
  // A day is the local one: its last minute and its first are a day apart, however far from Greenwich.
  assert.equal(at(19, 0, 0).day - at(18, 23, 59).day, 1);
  assert.equal(at(19, 23, 59).day, at(19, 0, 0).day);
  // Elsewhere, the words of there.
  assert.equal(stamp(at(18, 18, 12), undefined, now, "de"), "gestern 18:12");
});

test("the rail's days are the local days turns began on, named as the timeline names them, with how many", () => {
  const at = (day: number, hour: number, minute = 0) => new Date(2026, 10, day, hour, minute).getTime();
  const now = moment(at(19, 15));
  assert.equal(named(moment(at(19, 11)), now, "en-GB"), "today");
  assert.equal(named(moment(at(18, 23, 59)), now, "en-GB"), "yesterday");
  assert.equal(named(moment(at(17, 0)), now, "en-GB"), "Tue 17 Nov");
  assert.equal(named(moment(new Date(2025, 0, 5).getTime()), now, "en-GB"), "Sun, 5 Jan 2025");
  // The hours the hub counted, by when each began: those of one local day together, a day's first hour its start.
  const counted = days([[moment(at(17, 9)), 2], [moment(at(17, 23)), 1], [moment(at(18, 0)), 4], [moment(at(19, 8)), 1]]);
  const day = (time: number) => moment(time).day;
  assert.deepEqual(counted, [
    { day: day(at(17, 9)), at: at(17, 9), turns: 3 },
    { day: day(at(18, 0)), at: at(18, 0), turns: 4 },
    { day: day(at(19, 8)), at: at(19, 8), turns: 1 },
  ]);
  // Turns begun since go on from them, on the day they began; the days counted are left as they were.
  const since = days([[moment(at(19, 14)), 1], [moment(at(20, 1)), 1]], counted);
  assert.deepEqual(since.map((d) => d.turns), [3, 4, 2, 1]);
  assert.equal(counted[2]?.turns, 1);
  assert.deepEqual(days([]), []);
  // A clock set back, as a board with no clock of its own boots before the network sets it, or as a summer time
  // that ends at midnight: a day comes again after a later one, and is still one day, in order, which the rail keys
  // its ticks by. So too a turn begun since that falls on a day counted before the last.
  const back = days([[moment(at(17, 9)), 2], [moment(at(18, 10)), 1], [moment(at(17, 11)), 4]]);
  assert.deepEqual(back.map((d) => [d.day, d.turns]), [[day(at(17, 9)), 6], [day(at(18, 10)), 1]]);
  assert.deepEqual(days([[moment(at(17, 20)), 1]], counted).map((d) => d.turns), [4, 4, 1]);
});

test("what was said under incognito is known back from now, mark by mark", () => {
  const mark = (seq: number, on: boolean): HubFrame => ({ type: "incognito", seq, on });
  // Said openly, then a stretch between its two marks, then openly again.
  const t = after(input(1, "Hi"), mark(2, true), input(3, "My PIN is 1234"), turn(4), done(5, 4, "Kept to myself."), mark(6, false), input(7, "Bye"));
  assert.deepEqual(shown(t), ["input 1", "incognito 2", "input 3", "reply 5", "incognito 6", "input 7"]);
  assert.deepEqual(under(t.items, t.incognito), [false, true, true, true, true, false]);

  // On now, back to where it was turned on; and a page that starts inside a stretch, whose start is not held.
  const on = after(input(1, "Hi"), mark(2, true), input(3, "A secret"));
  assert.deepEqual(under(on.items, on.incognito), [false, true, true]);
  const cut = create();
  page(cut, [input(3, "A secret"), mark(4, false), input(5, "Bye")], 3);
  assert.deepEqual(under(cut.items, cut.incognito), [true, true, false]);
  assert.deepEqual(under([], true), []);
});

test("streamed Markdown is settled up to its last block, and never inside a code fence", () => {
  const last = (text: string) => text.slice(settled(text));
  assert.equal(last("One line, no end yet"), "One line, no end yet");
  assert.equal(last("First.\n\nSecond, still com"), "Second, still com");
  assert.equal(last("First.\n\n\n\nSecond"), "Second");
  assert.equal(last("First.\n\n- a\n- b\n\nThird"), "Third");
  // A blank line with nothing after it yet parts nothing: what comes may be indented, and go on.
  assert.equal(last("First.\n\nSecond.\n\n"), "Second.\n\n");
  assert.equal(last("1. Step one:\n\n   more of step one\n\n    code in it"), "1. Step one:\n\n   more of step one\n\n    code in it");
  assert.equal(last("1. Step one:\n\n   more of it\n\n2. Step two"), "2. Step two");
  // A blank line inside a fence parts nothing; the fence's own block starts after the one before it.
  const fence = "Run this:\n\n```sh\necho one\n\necho two";
  assert.equal(last(fence), "```sh\necho one\n\necho two");
  assert.equal(last(`${fence}\n\`\`\`\n\nDone.`), "Done.");
  assert.equal(last("~~~\na\n\nb\n~~~\n\nAfter\n\n~~~\nc\n\nd"), "~~~\nc\n\nd");
  assert.equal(last("- item:\n\n  ```sh\n  a\n\n  b\n  ```\n\nAfter"), "After");
  // A fence may be indented a little, and what is in it need not be.
  assert.equal(last("Text:\n\n   ```\ncode\n\nmore"), "Text:\n\n   ```\ncode\n\nmore");
  assert.equal(settled(""), 0);
});

test("the list is made anew whenever it changes, and left as it was", () => {
  // The store watches the list as one thing: a change in place would go unseen.
  const t = after(input(1, "Hi"), agent(2, "working"), message(2, "An answer"));
  const steps: [string, () => void][] = [
    ["an entry at the end", () => apply(t, input(3, "More"))],
    ["a resume", () => apply(t, { type: "ready", seq: 3, channel: "webui", agent: "bot" })],
    ["a page", () => page(t, [input(-5, "Before")], 100)],
    ["a card moved by a page", () => page(t, [agent(-9, "working")], 100)],
  ];
  for (const [what, step] of steps) {
    const [held, copy] = [t.items, [...t.items]];
    step();
    assert.notEqual(t.items, held, what);
    assert.deepEqual(held, copy, what);
  }
  assert.deepEqual(shown(t), ["agent -9", "input -5", "input 1", "message 2", "input 3"]);
  // What changes nothing leaves the list the one it was.
  const held = t.items;
  for (const frame of [delta(3, 9, 0, "x"), turn(9), joined(10, 9, 3), step(11, 9, noting), input(3, "Again")]) apply(t, frame);
  assert.equal(t.items, held);
});

/** A talk of `n` exchanges of five frames each, the first numbered from `from`. */
const talked = (n: number, from = 1): HubFrame[] =>
  Array.from({ length: n }, (_, k) => {
    const seq = from + 5 * k;
    const text = `Answer ${k}.`;
    return [input(seq, `Question ${k}`), turn(seq + 1), joined(seq + 2, seq + 1, seq), step(seq + 3, seq + 1, { text }), done(seq + 4, seq + 1, text)];
  }).flat();

test("the oldest entries are let go, and a page of history brings them back as they were", () => {
  // Twelve exchanges with an agent's card and two marks of incognito among them, and the card's news later on.
  const frames = [...talked(4), agent(21, "working"), { type: "incognito", seq: 22, on: true } as HubFrame, ...talked(4, 23)];
  frames.push({ type: "incognito", seq: 43, on: false }, agent(44, "closed"), ...talked(4, 45));
  const held = () => {
    const t = create();
    page(t, frames, frames.length + 1);
    return t;
  };
  const whole = held();
  assert.equal(whole.items.length, 27);
  for (const keep of [1, 2, 3, 7, 12, 26, 27, 100]) {
    const t = held();
    const was = t.items;
    trim(t, keep);
    // What stays is the end of what was held, and at least what was asked for.
    assert.deepEqual(shown(t), shown(whole).slice(-t.items.length), `keeping ${keep}`);
    assert.equal(t.items.length, Math.min(keep, 27), `keeping ${keep}`);
    if (keep >= 27) {
      assert.equal(t.items, was, "nothing goes, and the list is the one it was");
      continue;
    }
    // History ends before what is kept: none of its frames is held, and every frame before it is gone.
    const kept = t.items.filter((item) => item.kind !== "agent");
    assert.equal(t.whole, false);
    assert.ok(kept.every((item) => (item.kind === "reply" ? item.turn : item.at) >= t.oldest!), `keeping ${keep}`);
    assert.deepEqual(Object.keys(t.inputs).map(Number), kept.filter((item) => item.kind === "input").map((item) => item.at));
    assert.deepEqual(Object.keys(t.turns).map(Number), kept.filter((item) => item.kind === "reply").map((item) => item.turn));
    // The card keeps what it last showed, wherever it stood.
    assert.deepEqual([t.agents.a1?.state, t.agents.a1?.seen], ["closed", 44]);
    page(t, frames.filter((frame) => frame.seq < t.oldest!), 1000);
    assert.deepEqual(t.items, whole.items, `keeping ${keep}`);
    assert.deepEqual([t.inputs, t.turns, t.agents], [whole.inputs, whole.turns, whole.agents], `keeping ${keep}`);
    assert.equal(t.whole, true);
  }
});

test("nothing is let go that began after something kept, and the reply under way stays whole", () => {
  // A second question came while the first was being answered: it stands before the reply, which began first.
  const first = [input(1, "One"), turn(2), joined(3, 2, 1), input(4, "And two"), step(5, 2, { text: "One." }), done(6, 2, "One.")];
  const t = after(...first, ...talked(2, 7), input(17, "Last"), turn(18), delta(18, 18, 0, "Thinking"));
  assert.deepEqual(shown(t), ["input 1", "input 4", "reply 6", "input 7", "reply 11", "input 12", "reply 16", "input 17"]);
  // Six kept would part the second question from the reply it stands before: it stays, with history ending
  // before the turn.
  trim(t, 6);
  assert.deepEqual(shown(t), ["input 4", "reply 6", "input 7", "reply 11", "input 12", "reply 16", "input 17"]);
  assert.equal(t.oldest, 2);
  // All but the newest: the question the reply under way answers, and the reply itself as it was.
  trim(t, 1);
  assert.deepEqual([shown(t), t.oldest], [["input 17"], 17]);
  assert.deepEqual([t.live?.turn, t.live?.blocks, Object.keys(t.turns)], [18, [{ kind: "text", text: "Thinking" }], ["18"]]);
  trim(t, 0);
  assert.deepEqual(shown(t), ["input 17"], "the first entry held never goes");
});

test("a card let go stands at the end again with its next news, and where it began once that is read", () => {
  const t = after(input(1, "Book a table"), agent(2, "working"), ...talked(3, 3));
  trim(t, 2);
  assert.deepEqual([shown(t), t.oldest], [["input 13", "reply 17"], 13]);
  apply(t, agent(18, "input_required"));
  assert.deepEqual(shown(t), ["input 13", "reply 17", "agent 18"]);
  page(t, [input(1, "Book a table"), agent(2, "working"), ...talked(2, 3)], 100);
  assert.deepEqual(shown(t).slice(0, 3), ["input 1", "agent 2", "input 3"]);
  assert.deepEqual([t.items.length, t.agents.a1?.state, t.agents.a1?.seen], [8, "input_required", 18]);
});

test("a command is told apart as the hub does: one text that starts with a slash", () => {
  const said = (...parts: ({ text: string } | { image: { mime: string; data: string } })[]): ClientFrame =>
    ({ type: "input", id: "x", from: { owner: true }, parts }) as ClientFrame;
  assert.equal(command(said({ text: "/stop" })), true);
  assert.equal(command(said({ text: "stop /now" })), false);
  assert.equal(command(said({ text: "/stop" }, { image: { mime: "image/jpeg", data: "" } })), false);
  assert.equal(command({ type: "presence", state: "active" } as ClientFrame), false);
});

test("a frame reads in the console as the cli prints it: the same words, and nothing that works the console", () => {
  // What a model relays from a page or an agent could restyle what is shown, or turn what follows around.
  const text = "Clear\x1b[2J the \x07screen. Paid $100\u202E00.0001$\u2066. \x7f\x85";
  const line = escaped(JSON.stringify({ type: "done", text }));
  assert.doesNotMatch(line, /[\p{Cc}\u202A-\u202E\u2066-\u2069]/u);
  assert.equal(JSON.parse(line).text, text);
  assert.equal(escaped("a\u202Eb\x85"), "a\\u202eb\\u0085");
});

test("the frames are printed as they came once the console asks, and no more once it says stop", (t) => {
  const printed: unknown[][] = [];
  t.mock.method(console, "log", (...line: unknown[]) => printed.push(line));
  trace('{"type":"ready"}');
  frames();
  trace('{"type":"state","now":"waiting"}');
  frames(false);
  trace('{"type":"done"}');
  assert.deepEqual(printed, [['{"type":"state","now":"waiting"}']]);
});

test("the editor's colors hold every character of its text, each on its line, so the text over them lies on its own", () => {
  const config = readFileSync(new URL("../../crates/daemon/templates/config.toml", import.meta.url), "utf8");
  const odd = ["a\t=\t1\n\tb = 2\n", "x = 1   \n\n\n# end  ", 'name = "Café 🤖 名前"\n', 'a = "open\nb = 2\n', "\n", ""];
  for (const text of [config, ...odd]) {
    const lines = paint(text);
    assert.equal(lines.length, text.split("\n").length);
    assert.equal(lines.map((line) => line.map((token) => token.text).join("")).join("\n"), text);
  }
});

test("a key, a string and a comment take VS Code's colors for them, in the light scheme and the dark one", () => {
  const [line] = paint('name = "a bot" # said\n');
  const colors = (word: string) => {
    const token = line!.find((t) => t.text.includes(word))!;
    return [token.light, token.dark];
  };
  assert.deepEqual(colors("name"), ["#001080", "#9CDCFE"]);
  assert.deepEqual(colors("a bot"), ["#A31515", "#CE9178"]);
  assert.deepEqual(colors("said"), ["#008000", "#6A9955"]);
});
