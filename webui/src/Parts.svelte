<script lang="ts">
  import Markdown from "./Markdown.svelte";
  import type { WirePart } from "./protocol.ts";

  // `marked` for the agent's words, which are Markdown; an input's are shown as they were typed.
  let { parts, marked = false }: { parts: WirePart[]; marked?: boolean } = $props();
</script>

{#each parts as part, i (i)}
  {#if "image" in part}
    {#if part.image.path}
      <!-- Loaded with the entry, not when scrolled to: its height is not known before, and would shift the view. -->
      <img src="/media/{part.image.path.split('/').pop()}" alt="" class="max-h-72 rounded-lg" />
    {/if}
  {:else if marked}
    <Markdown text={part.text} />
  {:else}
    <p class="break-words whitespace-pre-wrap">{part.text}</p>
  {/if}
{/each}
