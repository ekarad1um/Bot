// The timeline's entries in runs, as the page lays them out, each run with what its entries show besides
// themselves. Plain data and functions, as the timeline is.

import { under, type Item } from "./timeline.ts";
import { moment, stamp, type Moment } from "./when.ts";

/**
 * How many of the log's numbers a run spans. A run out of view is skipped by the browser as one box: with a box
 * an entry, ten thousand of them cost more to watch than they saved.
 */
const RUN = 128;

/**
 * A run of entries. `band` says of each whether the band of incognito lies over it, `times` the time that
 * stands before it, if one does, and `days` the day it was said on, or the day of the last said before it.
 * `before` is the entry ahead of the run's first: a reply looks at what it follows.
 */
export type Run = { key: number; items: Item[]; before: Item | undefined; band: boolean[]; times: (string | undefined)[]; days: (number | undefined)[] };

/** When each entry was said, worked out once. */
const moments = new WeakMap<Item, Moment>();

/** When an entry was said; nothing for one that tells no time. */
export function when(item: Item): Moment | undefined {
  let at = moments.get(item);
  if (!at && (item.kind === "input" || item.kind === "reply") && item.ts) moments.set(item, (at = moment(Date.parse(item.ts))));
  return at;
}

/**
 * Puts `all`, the entries with the reply under way last, into runs. A run that holds what it held in `was`, the
 * runs made before, is the very run it was: so an entry or a page that comes in is looked at alone. With each
 * entry asking one list of them all, one more among ten thousand took 40 ms.
 */
export function group(all: Item[], incognito: boolean, was: Run[], now: number, locale?: string): Run[] {
  const [band, today, out] = [under(all, incognito), moment(now), [] as Run[]];
  let run: Run | undefined;
  let before: Moment | undefined;
  for (let n = 0; n < all.length; n++) {
    const item = all[n]!;
    // Runs by number stay as they are while pages come in above and entries below. The reply under way has
    // its turn's number, and comes last all the same.
    const key = Math.max(Math.floor(item.at / RUN), run?.key ?? -Infinity);
    if (run?.key !== key) out.push((run = { key, items: [], before: all[n - 1], band: [], times: [], days: [] }));
    // The time stands before the first entry of a day, and before one that follows a long quiet.
    const at = when(item);
    run.items.push(item);
    run.band.push(band[n]!);
    run.times.push(at && stamp(at, before, today, locale));
    before = at ?? before;
    run.days.push(before?.day);
  }
  const kept = new Map(was.map((run) => [run.key, run]));
  const same = (a: Run, b: Run) =>
    a.before === b.before &&
    a.items.length === b.items.length &&
    a.items.every((item, i) => item === b.items[i] && a.band[i] === b.band[i] && a.times[i] === b.times[i] && a.days[i] === b.days[i]);
  return out.map((run) => {
    const held = kept.get(run.key);
    return held && same(held, run) ? held : run;
  });
}
