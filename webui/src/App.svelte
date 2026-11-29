<script lang="ts">
  import Composer from "./Composer.svelte";
  import Gate from "./Gate.svelte";
  import { hub } from "./hub.svelte.ts";
  import Icons from "./Icons.svelte";
  import Timeline from "./Timeline.svelte";

  // A build made to be measured has no hub behind it.
  if (import.meta.env.MODE !== "measure") void hub.open();
</script>

<Icons />
{#if hub.state === "locked"}
  <Gate />
{:else}
  <div class="flex h-dvh flex-col">
    <Timeline />
    <Composer />
  </div>
{/if}
