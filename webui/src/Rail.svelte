<script lang="ts">
  import { hub } from "./hub.svelte.ts";
  import { when } from "./runs.ts";
  import { days, moment, named, type Day, type Moment } from "./when.ts";

  /** The first and last day in view, and what goes to a day. */
  let { seen, go }: { seen: [number, number]; go: (day: number) => void } = $props();

  /** The day pointed at, or moved to by key, whose name shows beside it. */
  let shown: number | undefined = $state();

  /** The days the hub counted, then those of each reply held whose turn began after the last it counted. */
  const counted = $derived(days(hub.hours.map(([hour, , n]) => [moment(hour * 3_600_000), n])));
  const all = $derived.by(() => {
    const [high, t, since] = [hub.hours.at(-1)?.[1] ?? 0, hub.timeline, [] as [Moment, number][]];
    // Those come after the newest reply it counted, which is looked for from the end.
    const after = t.items.slice(t.items.findLastIndex((item) => item.kind === "reply" && item.turn <= high) + 1);
    for (const item of [...after, t.live]) {
      const at = item?.kind === "reply" && item.turn > high && when(item);
      if (at) since.push([at, 1]);
    }
    return days(since, counted);
  });
  const most = $derived(Math.max(...all.map((day) => day.turns)));

  const name = (day: Day) => named(moment(day.at), moment(Date.now()));
  const turns = (day: Day) => `${day.turns} ${day.turns === 1 ? "turn" : "turns"}`;
  const clamp = (n: number) => Math.min(all.length - 1, Math.max(0, n));

  function point(event: PointerEvent & { currentTarget: HTMLElement }) {
    const box = event.currentTarget.getBoundingClientRect();
    shown = clamp(Math.floor(((event.clientY - box.top) / box.height) * all.length));
  }

  function key(event: KeyboardEvent) {
    const step = event.key === "ArrowUp" ? -1 : event.key === "ArrowDown" ? 1 : 0;
    if (!step) return;
    event.preventDefault();
    shown = clamp((shown ?? all.length) + step);
  }
</script>

<!--
  Left of the column, a gutter clear of it, in the middle of the height between the header and the composer, 16 px
  clear of each at most, and only where the window leaves the room.
-->
{#if all.length > 1}
  <div class="pointer-events-none absolute top-18 right-[calc(50%+var(--column)/2+1rem)] bottom-4 z-10 hidden w-6 flex-col justify-center md:flex">
    <button onpointermove={point} onpointerdown={point} onpointerleave={() => (shown = undefined)} onkeydown={key}
      onfocus={() => (shown ??= all.length - 1)} onblur={() => (shown = undefined)} onclick={() => shown !== undefined && go(all[shown]!.day)}
      aria-label={shown === undefined ? "Go to a day" : `${name(all[shown]!)}, ${turns(all[shown]!)}`}
      class="pointer-events-auto relative grid max-h-full w-full justify-items-end rounded-full" style:height="{all.length * 8}px" style:grid-template-rows="repeat({all.length}, minmax(0, 1fr))">
      {#each all as day, i (day.day)}
        {@const tone = i === shown || (seen[0] <= day.day && day.day <= seen[1]) ? "bg-neutral-900 dark:bg-neutral-100" : "bg-neutral-300 dark:bg-neutral-700"}
        <span class="h-0.5 self-center rounded-full {tone}" style:width="{4 + 12 * Math.sqrt(day.turns / most)}px"></span>
      {/each}
      {#if shown !== undefined}
        <span class="absolute left-full ml-2 h-7 -translate-y-1/2 rounded-full border border-neutral-200 bg-white px-2.5 text-xs/[26px] whitespace-nowrap shadow-sm first-letter:uppercase dark:border-neutral-800 dark:bg-neutral-950"
          style:top="{((shown + 0.5) / all.length) * 100}%">{name(all[shown]!)} <span class="text-neutral-500">· {turns(all[shown]!)}</span></span>
      {/if}
    </button>
  </div>
{/if}
