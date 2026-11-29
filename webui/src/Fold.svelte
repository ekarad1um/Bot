<script lang="ts">
  import type { Snippet } from "svelte";

  // Something the agent did, on one line, which opens to all of it. What is in it is made once it is opened.
  let { summary, children }: { summary: Snippet; children: Snippet } = $props();
  let open = $state(false);
</script>

<div class="min-w-0 text-sm/6">
  <button
    onclick={() => (open = !open)}
    aria-expanded={open}
    class="flex max-w-full items-center gap-1.5 rounded text-left text-neutral-500 hover:text-neutral-900 dark:hover:text-neutral-100"
  >
    {@render summary()}
    <svg class={["icon size-3 text-neutral-400 transition-transform", open && "rotate-90"]}><use href="#i-more" /></svg>
  </button>
  {#if open}
    <!-- Its rule runs down from the middle of the icon, and what is in it starts where the line's words do. -->
    <div class="my-1 ml-1.5 border-l border-neutral-200 py-0.5 pl-[13px] dark:border-neutral-800">{@render children()}</div>
  {/if}
</div>
