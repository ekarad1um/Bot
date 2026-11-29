<script lang="ts">
  import { tick, untrack } from "svelte";

  import Card from "./Card.svelte";
  import { hub } from "./hub.svelte.ts";
  import Rail from "./Rail.svelte";
  import Reply from "./Reply.svelte";
  import { group, type Run } from "./runs.ts";
  import Said from "./Said.svelte";
  import Sent from "./Sent.svelte";
  import Settings from "./Settings.svelte";

  let box: HTMLElement;
  let settings: Settings;
  /** Whether the view has left the end far enough for a way back to be worth showing. */
  let away = $state(false);
  const timeline = $derived(hub.timeline);

  // The list is made anew whenever an entry's place or kind could change, so no entry is watched by itself;
  // and all an entry shows comes with its run, which stays the run it was while nothing in it changes.
  let held: Run[] = [];
  /** Now, for the day each entry is told under: taken again when the page is looked at, so a night passes. */
  let now = $state(Date.now());
  const runs = $derived.by(() => {
    const all = timeline.live ? [...timeline.items, timeline.live] : timeline.items;
    // And as each entry comes, in a page that stays in view overnight.
    const [incognito, at] = [timeline.incognito, Math.max(now, Date.now())];
    return untrack(() => (held = group(all, incognito, held, at)));
  });

  /** The first and last day in view, -1 where none is known, and the way to a day the view is on, 0 for none. */
  let [top, foot] = $state([-1, -1]);
  // A way to a day is numbered past every one before it, so one stopped while it reads never passes for a later one.
  let [going, looking, ways] = [0, 0, 0];

  /**
   * Asks for the page before once its place is near: in view, or 3,000 px above it, which a hard fling covers in a
   * tenth of a second, more than a page takes to come. A view at the top of what is held as a page comes in under a
   * gesture is carried up by it.
   */
  function near() {
    if (box.scrollHeight + box.scrollTop - box.clientHeight < 3000) void hub.more();
    away = box.scrollTop < -600;
    // Back at the end, what was read far above is let go.
    if (box.scrollTop > -1 && !going) hub.rest();
    // Days in view, read a round's width right of the column's middle, clear of the way back to the end, and again a
    // frame later, since a block of entries just come is drawn only then: till then it reads as its last entry's day.
    cancelAnimationFrame(looking);
    const day = (y: number) => Number(document.elementFromPoint(innerWidth / 2 + 32, y)?.closest("[data-day]")?.getAttribute("data-day") ?? -1);
    const look = () => ([top, foot] = [day(60), day(box.clientHeight - 20)]);
    looking = requestAnimationFrame(() => (look(), (looking = requestAnimationFrame(look))));
  }

  /** Reads back a page at a time until the day's first entry is held, then glides it in under the header. */
  async function go(day: number) {
    const [mine, said, from] = [(going = ++ways), hub.said, box.scrollTop];
    const reached = () => runs.some((run) => run.days.some((d) => (d ?? Infinity) < day));
    while (going === mine && !timeline.whole && !reached() && (await hub.more(500)));
    await tick();
    // A day the page has not drawn has no true place: the view goes there at once, unseen, then back toward where it
    // was by a screen at most, and glides in a fifth of the rest a frame, aimed anew in each. Where motion is
    // reduced it stays there at once; a wheel, a press, another day, a word sent or a lock ends the glide.
    const at = () => (going === mine && hub.said === said ? box?.querySelector(`li[data-day="${day}"]`) : null);
    at()?.scrollIntoView({ block: "start" });
    if (at() && !matchMedia("(prefers-reduced-motion: reduce)").matches) box.scrollTop += Math.max(-box.clientHeight, Math.min(box.clientHeight, from - box.scrollTop));
    const glide = (frames: number) => {
      const off = (at()?.getBoundingClientRect().top ?? 56) - 56;
      if (Math.abs(off) >= 4) box.scrollTop += off / 5;
      else if (Math.abs(off) >= 1) at()?.scrollIntoView({ block: "start" });
      if (at() && frames) requestAnimationFrame(() => glide(frames - 1)); else if (going === mine) going = 0;
    };
    glide(60);
  }

  // A page that has come in may still not reach above the view: looked at in the next frame, as a scroll is. Looked at
  // in the task that put the page in, Chrome carries a view under a gesture up by the page's height. A look still to
  // come waits for no timeline that has gone, as one does once the page is locked.
  $effect(() => {
    void timeline.items.length;
    looking = requestAnimationFrame(near);
    return () => cancelAnimationFrame(looking);
  });

  // What the owner says from here is read at the end, wherever the view was.
  $effect(() => {
    if (hub.said) box.scrollTo({ top: 0 });
  });
</script>

<svelte:window onfocus={() => (now = Date.now())} onwheel={() => (going = 0)} onpointerdown={() => (going = 0)} />

<div class="relative min-h-0 flex-1">
  <!--
    Laid out from the end up, so the browser itself keeps the end in view while it grows, and what is in view in its
    place while a page comes in above. Its room for a scroll bar is kept on both sides, as the editor and the composer
    keep it, so the column stays in the middle; both fades are its own, so its scroll bar is drawn over them.
  -->
  <div bind:this={box} onscroll={near} class="flex h-full flex-col-reverse overflow-y-auto before:pointer-events-none before:sticky before:bottom-0 before:z-10 before:-mt-3.5 before:h-3.5 before:shrink-0 before:bg-linear-to-t before:from-white before:to-white/0 scrollbar-gutter-both dark:before:from-neutral-950 dark:before:to-neutral-950/0">
    <!--
      First here, so the keys reach it first, and drawn last, at the top, pinned there however short the talk. In the
      timeline's column: the name starts where its icons do, and the lock ends where they end.
    -->
    <header class="pointer-events-none sticky top-0 z-10 order-last mb-auto shrink-0 bg-linear-to-b from-white from-75% to-white/0 pb-3 dark:from-neutral-950 dark:to-neutral-950/0">
      <div class="mx-auto flex h-11 max-w-(--column) items-center gap-1 px-4">
        <h1 class="min-w-0 flex-1 truncate font-semibold tracking-tight first-letter:uppercase">{hub.agent}</h1>
        {#if hub.timeline.incognito}
          <svg class="icon mx-2 size-4 text-amber-600 dark:text-amber-400" role="img" aria-label="incognito"><use href="#i-incognito" /></svg>
        {/if}
        {#if hub.state === "offline"}
          <svg class="icon mx-2 size-4 text-red-600" role="img" aria-label="offline"><use href="#i-offline" /></svg>
        {/if}
        <button onclick={() => settings.open()} aria-label="Settings" class="quiet pointer-events-auto grid size-8 place-items-center rounded-full">
          <svg class="icon size-4"><use href="#i-settings" /></svg>
        </button>
        <button onclick={() => hub.logout()} aria-label="Lock" class="quiet pointer-events-auto -mr-2 grid size-8 place-items-center rounded-full">
          <svg class="icon size-4"><use href="#i-lock" /></svg>
        </button>
      </div>
    </header>
    <main class="mx-auto w-full max-w-(--column) pb-4">
      {#each runs as run (run.key)}
        <div data-day={run.days.at(-1)} class="[contain-intrinsic-size:auto_60rem] [content-visibility:auto]">
          <ol>
            {#each run.items as item, i (item)}
              {@const time = run.times[i]}
              <li data-day={run.days[i]} class={["scroll-mt-14 px-4 py-2", run.band[i] && "band"]}>
                {#if time}<p class="pb-3 text-center text-xs/5 text-neutral-400 first-letter:uppercase">{time}</p>{/if}
                {#if item.kind === "input"}
                  <Said input={item} />
                {:else if item.kind === "reply"}
                  <Reply reply={item} after={run.items[i - 1] ?? run.before} />
                {:else if item.kind === "message"}
                  <Sent message={item} />
                {:else if item.kind === "agent"}
                  <Card agent={item} />
                {:else}
                  <p class="flex items-center gap-2 text-amber-700 dark:text-amber-400">
                    <span class="h-px flex-1 bg-amber-500/50"></span>
                    <svg class={["icon", !item.on && "opacity-40"]} role="img" aria-label={item.on ? "incognito on" : "incognito off"}>
                      <use href="#i-incognito" />
                    </svg>
                    <span class="h-px flex-1 bg-amber-500/50"></span>
                  </p>
                {/if}
              </li>
            {/each}
          </ol>
        </div>
      {/each}
    </main>
  </div>
  <Rail seen={[top, foot]} {go} />
  {#if away}
    <!-- In the middle of the column's foot, as its times stand in the middle, 12 px over the composer. -->
    <button
      onclick={() => box.scrollTo({ top: 0, behavior: "smooth" })}
      aria-label="To the end"
      class="quiet absolute inset-x-0 bottom-2 z-10 mx-auto grid size-8 place-items-center rounded-full border border-neutral-200 bg-white shadow-sm dark:border-neutral-800 dark:bg-neutral-950"
    >
      <svg class="icon size-4"><use href="#i-down" /></svg>
    </button>
  {/if}
  <Settings bind:this={settings} />
</div>
