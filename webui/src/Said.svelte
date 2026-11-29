<script lang="ts">
  import { path } from "./icons.ts";
  import Parts from "./Parts.svelte";
  import type { Input } from "./timeline.ts";

  let { input }: { input: Input } = $props();
  const owner = $derived(input.from.owner);
</script>

<!-- The owner's words on the right; anyone else's on the left, named, and marked as not the owner's. -->
<div class="entry">
  <svg class={["path icon row-start-1 mt-[13px]", owner ? "col-start-3" : "col-start-1"]} role="img">
    <title>{input.channel} · {new Date(input.ts).toLocaleString()}</title>
    <use href="#i-{path(input.channel)}" />
  </svg>
  <div
    class={[
      "col-start-2 row-start-1 max-w-[85%] space-y-2 rounded-2xl px-3.5",
      // With its border the dashed frame is as deep as the filled bubble, so the icon sits the same beside both.
      owner ? "justify-self-end bg-neutral-100 py-2 dark:bg-neutral-800" : "justify-self-start border border-dashed border-amber-500/60 py-[7px]",
    ]}
  >
    {#if !owner}
      <p class="text-xs/6 text-amber-700 dark:text-amber-400">{input.from.user ?? input.from.conv ?? "?"}</p>
    {/if}
    <Parts parts={input.parts} />
  </div>
</div>
