// The connection to the hub and what it has shown: one socket and one store.

import { trace } from "./frames.ts";
import type { ClientFrame, HubFrame } from "./protocol.ts";
import { apply, command, page, trim, type Agent, type Input, type Item, type Reply, type Timeline } from "./timeline.ts";

/** How many frames a page of history asks for. */
const PAGE = 100;
/** How long the hub knows an input's id for a repeat, in milliseconds. */
const REPEAT = 600_000;
/** What the owner is told of an input not sent again, as it is too old for the hub to know it for a repeat. */
const LOST = "What was sent while the hub was out of reach may not have reached it: if it does not show, send it again.";
/** The longest wait before trying the hub again, in milliseconds. */
const PATIENCE = 15_000;
/** How many of the newest entries stay when the rest are let go. */
const KEPT = 120;

/** An hour of the log that saw turns: its number since 1970, its last turn, and how many began in it. */
export type Hour = [hour: number, last: number, turns: number];

/**
 * The reducer's timeline, made reactive. Its list is watched as one thing, which the reducer replaces and
 * never changes in place: watched place by place, ten thousand entries took a second to take a page more.
 */
class Live implements Timeline {
  items: Item[] = $state.raw([]);
  live: Reply | null = $state(null);
  turns: Record<number, Reply> = $state({});
  inputs: Record<number, Input> = $state({});
  agents: Record<string, Agent> = $state({});
  newest = $state(0);
  oldest: number | null = $state(null);
  whole = $state(false);
  incognito = $state(false);
  queued = $state(false);
  error?: string = $state();
}

class Hub {
  timeline = $state(new Live());
  /** `locked` while the hub has no pass from this browser. */
  state: "starting" | "locked" | "offline" | "online" = $state("starting");
  /** Whether the token last offered was refused. */
  refused = $state(false);
  /** The agent's name. */
  agent = $state("bot");
  /** How many times the owner has spoken from this page: the view goes to the end for each. */
  said = $state(0);
  /** The turns the log held by the hour when last counted. */
  hours: Hour[] = $state.raw([]);
  /** The most entries held while the reader is at the end. */
  most = 400;
  #socket: WebSocket | undefined;
  #wait = 1000;
  #paging: Promise<boolean> | undefined;
  /** Inputs a socket took that the hub has not shown back, by id, and when: sent again once it is reached again. */
  #unsaid = new Map<string, { input: ClientFrame; at: number }>();

  /** Reads the newest page of history, once, and listens from where it ends. */
  async open(): Promise<void> {
    const fresh = this.timeline.oldest === null && !this.timeline.whole;
    // The request also tells whether the pass still holds, which a refused socket cannot.
    const response = await fetch(`/history?limit=${fresh ? PAGE : 0}`).catch(() => undefined);
    if (response?.status === 401) {
      this.state = "locked";
    } else if (response?.ok) {
      // A body cut off on its way is tried again, as a request that failed is.
      const frames = (await response.json().catch(() => null)) as HubFrame[] | null;
      if (!frames) return this.#later();
      if (fresh) page(this.timeline, frames, PAGE);
      this.#listen();
      void this.count();
    } else {
      this.#later();
    }
  }

  #listen(): void {
    // One socket at a time: a second login while the first connects would take every frame twice.
    if (this.#socket && this.#socket.readyState <= WebSocket.OPEN) return;
    const scheme = location.protocol === "https:" ? "wss" : "ws";
    const socket = new WebSocket(`${scheme}://${location.host}/ws`);
    this.#socket = socket;
    socket.onopen = () => this.send({ type: "hello", resume: this.timeline.newest, caps: [], mounts: [] });
    socket.onmessage = (event) => {
      const text = String(event.data);
      trace(text);
      const frame = JSON.parse(text) as HubFrame;
      if (frame.type === "ready") {
        // A log that lost its end, as to a power cut, numbers on from there: what is held is read again.
        if (frame.seq < this.timeline.newest) {
          this.timeline = new Live();
          return socket.close();
        }
        [this.state, this.agent, this.#wait] = ["online", frame.agent, 1000];
        // What a dead socket may have lost goes again while the hub would know it for a repeat.
        // One older may have been taken meanwhile, so it is the owner's to send again.
        const kept = [...this.#unsaid].filter(([, unsaid]) => Date.now() - unsaid.at < REPEAT);
        if (kept.length < this.#unsaid.size) this.timeline.error = LOST;
        this.#unsaid = new Map(kept);
        this.#unsaid.forEach(({ input }) => socket.send(JSON.stringify(input)));
      }
      if (frame.type === "input") this.#unsaid.delete(frame.id);
      // One the hub refused is not sent again by itself: the error says so, and the owner may.
      if (frame.type === "error") this.#unsaid.clear();
      apply(this.timeline, frame);
    };
    socket.onclose = () => this.#later();
  }

  /** Tries the hub again after a wait, which doubles up to PATIENCE. */
  #later(): void {
    this.state = "offline";
    setTimeout(() => void this.open(), this.#wait);
    this.#wait = Math.min(this.#wait * 2, PATIENCE);
  }

  /** Sends a frame; whether the socket was open to take it. */
  send(frame: ClientFrame): boolean {
    if (this.#socket?.readyState !== WebSocket.OPEN) return false;
    this.#socket.send(JSON.stringify(frame));
    // A command is answered, never shown back, so it is not sent again: lost, it is said again.
    if (frame.type === "input" && !command(frame)) this.#unsaid.set(frame.id, { input: frame, at: Date.now() });
    return true;
  }

  /** Reads the page of `limit` frames before what is held, or waits for the one on its way; whether one came. */
  more(limit = PAGE): Promise<boolean> {
    const t = this.timeline;
    if (t.whole || t.oldest === null) return Promise.resolve(false);
    return (this.#paging ??= (async () => {
      const response = await fetch(`/history?before=${t.oldest}&limit=${limit}`).catch(() => undefined);
      const frames = response?.ok ? ((await response.json().catch(() => null)) as HubFrame[] | null) : null;
      if (frames) page(t, frames, limit);
      this.#paging = undefined;
      return !!frames;
    })());
  }

  /** Lets go of what was read far above, once the reader is back at the end: history has it still. */
  rest(): void {
    // A page on its way was asked to end where the timeline began then. What goes was counted since, maybe not
    // by the hub: it counts again.
    if (this.#paging || this.timeline.items.length <= this.most) return;
    trim(this.timeline, KEPT);
    void this.count();
  }

  /** Counts the turns the log holds by the hour, for the rail of days. */
  async count(): Promise<void> {
    const response = await fetch("/days").catch(() => undefined);
    const hours = response?.ok ? ((await response.json().catch(() => null)) as Hour[] | null) : null;
    if (hours) this.hours = hours;
  }

  /** Offers the observer's token for a pass, which the hub sets as a cookie no script can read. */
  async login(token: string): Promise<void> {
    const response = await fetch("/login", { method: "POST", body: token }).catch(() => undefined);
    this.refused = !response?.ok;
    if (response?.ok) await this.open();
  }

  /** Forgets what was shown, as a locked page does. */
  forget(): void {
    [this.timeline, this.hours] = [new Live(), []];
    this.#unsaid.clear();
  }

  /** Gives the pass up, and forgets what was shown. A hub out of reach keeps the pass good, so nothing goes. */
  async logout(): Promise<void> {
    const response = await fetch("/logout", { method: "POST" }).catch(() => undefined);
    if (!response?.ok) {
      this.timeline.error = "The hub could not be reached, so this page is not locked.";
      return;
    }
    this.forget();
    this.#socket?.close();
  }
}

export const hub = new Hub();
