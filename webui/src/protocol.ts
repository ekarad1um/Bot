// The hub's frames, protocol v1: written by the daemon's tests from its Rust types. Do not edit.

/**
 * What a `presence` frame says the owner is doing.
 */
export type Activity = "active";

/**
 * What started a turn.
 */
export type Cause = { 
/**
 * `input`, `agent` for an agent's event, or `resume` after a restart.
 */
kind: string, 
/**
 * The input's id, the agent's id, or the resumed turn.
 */
ref: string, };

/**
 * A frame from a channel.
 */
export type ClientFrame = { "type": "hello", 
/**
 * The last `seq` the channel saw.
 */
resume: number | null, 
/**
 * What the channel can do, such as `speech`.
 */
caps: Array<string>, 
/**
 * URI schemes it serves.
 */
mounts: Array<string>, } | { "type": "input" } & Input | { "type": "interrupt", 
/**
 * The turn.
 */
turn: number, 
/**
 * What the owner heard before it stopped.
 */
heard: Heard | null, } | { "type": "command", 
/**
 * Its name, such as `/stop`.
 */
name: string, 
/**
 * Its arguments.
 */
args: string, } | { "type": "presence", 
/**
 * What they are doing.
 */
state: Activity, } | { "type": "hold", 
/**
 * The mark.
 */
mark: string, 
/**
 * One of its values.
 */
value: string, };

/**
 * What the owner heard before an interrupt.
 */
export type Heard = { 
/**
 * The text as far as it was heard.
 */
text: string, 
/**
 * How much of the audio played, in milliseconds.
 */
ms: number, };

/**
 * A frame from the hub. Every one carries `seq`: durable events number themselves, and streamed
 * output carries the number of the last durable event, so replay never needs it.
 */
export type HubFrame = { "type": "ready", 
/**
 * The latest `seq`.
 */
seq: number, 
/**
 * The channel, as the hub knows it from its token.
 */
channel: string, 
/**
 * The agent's name.
 */
agent: string, 
/**
 * Whether incognito is on.
 */
incognito?: boolean, } | { "type": "incognito", 
/**
 * Its number.
 */
seq: number, 
/**
 * Whether it is on now.
 */
on: boolean, } | { "type": "input", 
/**
 * Its number.
 */
seq: number, 
/**
 * When it was said, in RFC 3339 (UTC).
 */
ts: string, 
/**
 * The channel it came from.
 */
channel: string, 
/**
 * The channel's id for it; a repeat within ten minutes is dropped.
 */
id: string, 
/**
 * Who said it.
 */
from: Who, 
/**
 * What was said.
 */
parts: Array<WirePart>, 
/**
 * The medium the reply goes out in, when it differs from the channel's.
 */
medium?: Medium | null, } | { "type": "turn", 
/**
 * Its number, which is also its id.
 */
seq: number, 
/**
 * When it started, in RFC 3339 (UTC).
 */
ts: string, 
/**
 * The turn.
 */
turn: number, 
/**
 * What started it.
 */
cause: Cause, 
/**
 * Its reply route.
 */
to: string, } | { "type": "joined", 
/**
 * The number of the message that carries them.
 */
seq: number, 
/**
 * The turn.
 */
turn: number, 
/**
 * The inputs' numbers.
 */
inputs: Array<number>, } | { "type": "delta", 
/**
 * The last durable number.
 */
seq: number, 
/**
 * The turn.
 */
turn: number, 
/**
 * Tool batches before it; a new segment is not an end.
 */
seg: number, 
/**
 * `text`, or `thinking` for observers.
 */
kind: string, 
/**
 * The new output.
 */
text: string, } | { "type": "step", 
/**
 * Its message's number.
 */
seq: number, 
/**
 * The turn.
 */
turn: number, 
/**
 * Its pieces.
 */
parts: Array<Shown>, } | { "type": "message", 
/**
 * Its record's number, or the last durable number for an answer.
 */
seq: number, 
/**
 * The turn that sent it.
 */
turn?: number | null, 
/**
 * Its route, or `*`.
 */
to: string, 
/**
 * What it says.
 */
parts: Array<WirePart>, } | { "type": "done", 
/**
 * Its number.
 */
seq: number, 
/**
 * The turn.
 */
turn: number, 
/**
 * `completed`, `interrupted`, `cancelled`, `limit` or `error`.
 */
reason: string, 
/**
 * The whole reply, for channels that do not stream.
 */
text: string, } | { "type": "agent", 
/**
 * Its record's number, or the last durable number while it streams.
 */
seq: number, 
/**
 * Its id.
 */
id: string, 
/**
 * Its title.
 */
title: string, 
/**
 * `working`, `input_required`, `idle`, `closed` or `failed`.
 */
state: string, 
/**
 * The route its events go to.
 */
for: string, 
/**
 * Its plan, when it reports one.
 */
plan?: Array<Step>, 
/**
 * The end of what it is saying.
 */
tail?: string, } | { "type": "status", 
/**
 * The last durable number.
 */
seq: number, 
/**
 * `retry` or `queued`.
 */
kind: string, 
/**
 * The turn, when there is one.
 */
turn?: number | null, 
/**
 * Milliseconds until it moves on, when known.
 */
eta?: number | null, } | { "type": "state", 
/**
 * The last durable number.
 */
seq: number, 
/**
 * The turn, while one runs.
 */
turn?: number | null, 
/**
 * What it is doing in it.
 */
now: Phase, 
/**
 * What runs beside any turn.
 */
background?: Array<Work>, 
/**
 * What each held mark holds, such as the mood.
 */
held?: { [key in string]: string }, } | { "type": "error", 
/**
 * The last durable number.
 */
seq: number, 
/**
 * A stable code, such as `bad_frame`.
 */
code: string, 
/**
 * What went wrong.
 */
message: string, 
/**
 * Whether the hub closes the connection.
 */
fatal: boolean, };

/**
 * An input, as a channel sends it.
 */
export type Input = { 
/**
 * The channel's id for it; a repeat within ten minutes is dropped.
 */
id: string, 
/**
 * Who said it.
 */
from: Who, 
/**
 * What was said.
 */
parts: Array<WirePart>, 
/**
 * The medium the reply goes out in, when it differs from the channel's.
 */
medium?: Medium | null, };

/**
 * How a reply reaches the owner, which decides how it is written.
 */
export type Medium = "speech" | "chat" | "mail";

/**
 * What the main agent is doing in a turn, or `idle`.
 */
export type Phase = "idle" | "waiting" | "thinking" | "replying" | "acting";

/**
 * One piece of a `step`.
 */
export type Shown = { "thinking": string } | { "text": string } | { "call": { 
/**
 * The call's id.
 */
id: string, 
/**
 * The tool.
 */
name: string, 
/**
 * Its arguments, shortened.
 */
brief: string, } } | { "ended": { 
/**
 * The call's id.
 */
id: string, 
/**
 * Whether it worked.
 */
ok: boolean, 
/**
 * Its result, shortened.
 */
brief: string, } };

/**
 * One step of an agent's plan.
 */
export type Step = { 
/**
 * What the step is.
 */
content: string, 
/**
 * How far it is.
 */
status: StepStatus, };

/**
 * A plan step's progress.
 */
export type StepStatus = "pending" | "in_progress" | "completed";

/**
 * Who said something, as the channel reports it.
 */
export type Who = { 
/**
 * The conversation within the channel, such as a chat id.
 */
conv?: string | null, 
/**
 * The speaker, when it is not the owner.
 */
user?: string | null, 
/**
 * Whether the owner said it. What anyone else says is logged, and the model is not shown it.
 */
owner: boolean, };

/**
 * One piece of a message on the wire: `{"text": …}` or `{"image": {"mime": …, "data": …}}`. The hub keeps an
 * image in `inbox/`, and records and echoes it by `path` instead.
 */
export type WirePart = { "text": string } | { "image": { 
/**
 * Its media type.
 */
mime: string, 
/**
 * Its bytes, base64, as a channel sends them; empty once kept.
 */
data?: string, 
/**
 * Where the hub keeps it, under `$BOT_HOME`. Only the hub sets it.
 */
path?: string | null, } };

/**
 * Work of the main agent's that can overlap a turn.
 */
export type Work = "checkpoint" | "dream";
