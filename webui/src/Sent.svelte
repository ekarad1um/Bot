<script lang="ts">
  import { path } from "./icons.ts";
  import Parts from "./Parts.svelte";
  import type { Message } from "./timeline.ts";

  let { message }: { message: Message } = $props();
</script>

<!-- A message goes out on the path its icon shows, which need not be this one. -->
<div class="entry">
  <svg class="path icon" role="img" aria-label={message.to}><use href="#i-{path(message.to)}" /></svg>
  <div class="min-w-0 space-y-2"><Parts parts={message.parts} marked /></div>
</div>
