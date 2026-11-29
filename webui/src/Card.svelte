<script lang="ts">
  import { step } from "./icons.ts";
  import type { Step } from "./protocol.ts";
  import type { Agent } from "./timeline.ts";
  import { transcript, type Line } from "./transcript.ts";

  let { agent }: { agent: Agent } = $props();
  let open = $state(false);
  let read: { plan: Step[]; lines: Line[] } = $state({ plan: [], lines: [] });
  const tone: Record<string, string> = {
    working: "text-sky-600 dark:text-sky-400",
    input_required: "text-amber-600 dark:text-amber-400",
    failed: "text-red-600",
  };
  const look: Record<Line["kind"], string> = {
    task: "text-neutral-500",
    said: "",
    thought: "text-neutral-500",
    tool: "text-neutral-600 dark:text-neutral-400",
    asked: "text-amber-700 dark:text-amber-400",
    note: "text-neutral-500",
  };
  // What a line is, where an icon says it; what the agent said needs none.
  const sign: Partial<Record<Line["kind"], string>> = { task: "quote", thought: "thought", tool: "wrench", asked: "asked" };
  // While it is at work its face shows where it is: how far through its plan, and the step it is on, or else
  // the end of what it says. That streams, and is gone with the page; what it did is in its transcript.
  const busy = $derived(agent.state === "working" || agent.state === "input_required");
  const at = $derived(agent.plan.find((entry) => entry.status === "in_progress")?.content ?? agent.tail.trim().split("\n").at(-1));
  // The plan as it streams, or as the transcript last had it.
  const plan = $derived(agent.plan.length ? agent.plan : read.plan);

  // The transcript is read when the card opens, and again at each change of the agent's state while it is.
  $effect(() => {
    void agent.seen;
    if (!open) return;
    const file = fetch(`/agent/${agent.id}`, { cache: "no-store" });
    void file.then((response) => (response.ok ? response.text() : "")).then((text) => (read = transcript(text)));
  });
</script>

<!-- Between the gutters, as what is said is. -->
<div class="entry">
<div class="col-start-2 rounded-xl border border-neutral-200 px-3 py-1.5 text-sm/6 dark:border-neutral-800">
  <button onclick={() => (open = !open)} aria-expanded={open} class="flex w-full items-center gap-2 rounded text-left">
    <svg class={["icon", tone[agent.state] ?? "text-neutral-400"]} role="img" aria-label={agent.state}><use href="#i-bot" /></svg>
    <span class="min-w-0 flex-1 truncate font-medium">{agent.title}</span>
    {#if busy && agent.plan.length}
      <span class="text-xs text-neutral-500 tabular-nums">
        {agent.plan.filter((entry) => entry.status === "completed").length}/{agent.plan.length}
      </span>
    {/if}
    <span class="text-xs text-neutral-400">{agent.id}</span>
    <svg class={["icon text-neutral-400 transition-transform", open && "rotate-90"]}><use href="#i-more" /></svg>
  </button>
  {#if busy && at && !open}
    <p class="truncate pl-[22px] text-xs/5 text-neutral-500">{at}</p>
  {/if}
  {#if open}
    <div class="my-1.5 max-h-96 space-y-2 overflow-y-auto border-t border-neutral-200 pt-2 dark:border-neutral-800">
      {#if plan.length}
        <ol class="space-y-0.5">
          {#each plan as entry, i (i)}
            <li class={["flex items-start gap-2", entry.status === "completed" && "text-neutral-500"]}>
              <svg class={["icon mt-[5px]", entry.status === "in_progress" && "text-sky-600 dark:text-sky-400"]}>
                <use href="#i-{step(entry.status)}" />
              </svg>
              <span class="min-w-0 break-words">{entry.content}</span>
            </li>
          {/each}
        </ol>
      {/if}
      <!--
        An agent's words are shown as they are, never as markup: they may be anyone's. Each line starts where
        the title does, its icon in the place the title's has.
      -->
      <ol class="space-y-1 text-xs/5">
        {#each read.lines as line, i (i)}
          {@const mark = sign[line.kind]}
          <li class={["grid grid-cols-[14px_minmax(0,1fr)] gap-x-2", look[line.kind]]}>
            {#if mark}<svg class="icon mt-1 size-3 justify-self-center"><use href="#i-{mark}" /></svg>{/if}
            <p class="col-start-2 min-w-0">
              <span class="break-words whitespace-pre-wrap">{line.text}</span>
              {#if line.ok}<svg class="icon inline size-3 align-[-1px]" role="img" aria-label="done"><use href="#i-check" /></svg>{/if}
              {#if line.ok === false}
                <svg class="icon inline size-3 align-[-1px] text-red-600" role="img" aria-label="failed"><use href="#i-x" /></svg>
              {/if}
            </p>
          </li>
        {/each}
      </ol>
    </div>
  {/if}
</div>
</div>
