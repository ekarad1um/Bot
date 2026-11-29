// When something was said, as the timeline shows it between entries: only where it tells something.

/** A quiet after which the time is shown again, in milliseconds. */
const QUIET = 3_600_000;

/** A time, and the local day it falls on, counted in days: worked out once, since a time zone is slow to ask. */
export type Moment = { at: number; day: number };

export function moment(at: number): Moment {
  return { at, day: Math.floor((at - new Date(at).getTimezoneOffset() * 60_000) / 86_400_000) };
}

/**
 * What stands before an entry said at `at`, after one said at `before`: the day, when it is another one, and the
 * time; the time alone after a long quiet; nothing when it follows soon. The words are the browser's own.
 */
export function stamp(at: Moment, before: Moment | undefined, now: Moment, locale?: string): string | undefined {
  const same = before?.day === at.day;
  if (Number.isNaN(at.at) || (same && at.at - before.at <= QUIET)) return undefined;
  const time = new Intl.DateTimeFormat(locale, { hour: "numeric", minute: "2-digit" }).format(at.at);
  return same ? time : `${named(at, now, locale)} ${time}`;
}

/** The day of `at` as the timeline names it: today or yesterday so, another by its date, with its year once far. */
export function named(at: Moment, now: Moment, locale?: string): string {
  const ago = now.day - at.day;
  if (ago === 0 || ago === 1) return new Intl.RelativeTimeFormat(locale, { numeric: "auto" }).format(-ago, "day");
  const year = ago > 300 ? "numeric" : undefined;
  return new Intl.DateTimeFormat(locale, { weekday: "short", day: "numeric", month: "short", year }).format(at.at);
}

/** A day the talk was held on: its moment's day, its first moment, and how many turns began in it. */
export type Day = { day: number; at: number; turns: number };

/**
 * The days of `turns`, each a moment with how many turns began then, oldest first; after `before`, a copy taken.
 * Each day once, wherever it comes again: a clock set back repeats one, and the rail keys its ticks by the day.
 */
export function days(turns: [at: Moment, n: number][], before: Day[] = []): Day[] {
  const out = before.map((day) => ({ ...day }));
  for (const [{ at, day }, n] of turns) {
    const same = out.findLast((held) => held.day === day);
    if (same) same.turns += n;
    else out.push({ day, at, turns: n });
  }
  return out.sort((a, b) => a.day - b.day);
}
