<script lang="ts">
  import Fold from "./Fold.svelte";
  import { hub } from "./hub.svelte.ts";
  import { path, tool } from "./icons.ts";
  import Markdown from "./Markdown.svelte";
  import { args, gist, line, type Item, type Reply } from "./timeline.ts";

  let { reply, after }: { reply: Reply; after?: Item } = $props();
  const live = $derived(reply.reason === undefined);
  // What it answers is quoted, unless that is the one input right above it.
  const quoted = $derived(
    reply.inputs.length === 1 && after?.kind === "input" && after.at === reply.inputs[0]
      ? []
      : reply.inputs.map((seq) => hub.timeline.inputs[seq]).filter((input) => input !== undefined),
  );
  const cause = $derived(reply.cause?.kind === "agent" ? hub.timeline.agents[reply.cause.ref] : undefined);
</script>

<div class="entry">
  <svg class="path icon" role="img">
    <title>{reply.to}{reply.ts ? ` · ${new Date(reply.ts).toLocaleString()}` : ""}</title>
    <use href="#i-{path(reply.to)}" />
  </svg>
  <div class="min-w-0 space-y-1.5">
    {#each quoted as input (input.at)}
      {@const words = input.parts.find((part) => "text" in part)}
      <p class="flex min-w-0 items-center gap-1.5 text-sm/6 text-neutral-500">
        <svg class="icon"><use href="#i-quote" /></svg>
        <span class="truncate">{words && "text" in words ? words.text : "…"}</span>
      </p>
    {/each}
    {#if cause}
      <p class="flex min-w-0 items-center gap-1.5 text-sm/6 text-neutral-500">
        <svg class="icon"><use href="#i-quote" /></svg><span class="truncate">{cause.title}</span>
      </p>
    {/if}
    {#each reply.blocks as block, i (block)}
      {#if block.kind === "text"}
        <Markdown text={block.text} {live} />
      {:else if block.kind === "thinking"}
        <!-- A thought shows where it began; the one still coming, where it has got to. -->
        <Fold>
          {#snippet summary()}
            <svg class="icon"><use href="#i-thought" /></svg>
            <span class="truncate">{line(block.text, live && i === reply.blocks.length - 1)}</span>
          {/snippet}
          <Markdown text={block.text} {live} quiet />
        </Fold>
      {:else if block.kind === "tool"}
        {@const said = gist(block.brief)}
        <Fold>
          {#snippet summary()}
            <svg class="icon"><use href="#i-{tool(block.name)}" /></svg>
            <span class="shrink-0 font-medium">{block.name}</span>
            {#if said !== "{}"}<span class="truncate">{said}</span>{/if}
            {#if block.ok}
              <svg class="icon" role="img" aria-label="done"><use href="#i-check" /></svg>
            {:else if block.ok === false}
              <svg class="icon text-red-600" role="img" aria-label="failed"><use href="#i-x" /></svg>
            {:else if live}
              <svg class="icon animate-spin"><use href="#i-wait" /></svg>
            {/if}
          {/snippet}
          <!-- What went in and what came back, as they are and never as markup: a result may be anyone's words. -->
          <dl class="space-y-1 font-mono text-xs/5">
            {#each args(block.brief) as [name, value] (name)}
              <div class="flex gap-2.5">
                <dt class="shrink-0 text-neutral-400">{name}</dt>
                <dd class="min-w-0 break-words whitespace-pre-wrap">{value}</dd>
              </div>
            {/each}
          </dl>
          {#if block.result !== undefined}
            <p class={["mt-1 flex gap-1.5 font-mono text-xs/5", block.ok === false ? "text-red-700 dark:text-red-400" : "text-neutral-500"]}>
              <svg class="icon mt-1 size-3"><use href="#i-quote" /></svg>
              <span class="min-w-0 break-words whitespace-pre-wrap">{block.result.trimEnd()}</span>
            </p>
          {/if}
        </Fold>
      {/if}
    {/each}
    {#if live}
      <p class="flex h-6 items-center gap-1.5 text-sm text-neutral-400">
        <svg class="icon animate-spin"><use href="#i-wait" /></svg>
        {#if reply.wait}<span>{reply.wait.kind}{reply.wait.eta ? ` ${Math.ceil(reply.wait.eta / 1000)} s` : ""}</span>{/if}
      </p>
    {:else if reply.reason !== "completed"}
      <p class={["flex h-6 w-fit items-center", reply.reason === "error" ? "text-red-600" : "text-neutral-400"]}>
        <svg class="icon" role="img"><title>{reply.reason}</title><use href="#i-alert" /></svg>
      </p>
    {/if}
  </div>
</div>
