<script lang="ts">
  import { ICONS } from "./icons.ts";
</script>

<!--
  Every icon, drawn once: a place that shows one points at its shape here. As a component of its own an icon
  held 15 KB, and a timeline of ten thousand entries shows twenty thousand of them.
-->
<svg class="absolute size-0" aria-hidden="true">
  {#each Object.entries(ICONS) as [name, Icon] (name)}
    <symbol id="i-{name}" viewBox="0 0 24 24"><Icon /></symbol>
  {/each}
</svg>
