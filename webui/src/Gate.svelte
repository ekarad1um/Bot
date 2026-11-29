<script lang="ts">
  import { hub } from "./hub.svelte.ts";

  let token = $state("");
  let busy = $state(false);

  async function enter(event: SubmitEvent) {
    event.preventDefault();
    busy = true;
    await hub.login(token.trim());
    busy = false;
  }
</script>

<form onsubmit={enter} class="mx-auto flex min-h-dvh max-w-xs items-center gap-2 px-4 pb-[16vh]">
  <!-- A name beside the token, so a password manager can keep it. -->
  <input type="text" name="username" autocomplete="username" value="webui" hidden />
  <input
    type="password"
    name="token"
    autocomplete="current-password"
    aria-label="The observer's token"
    aria-invalid={hub.refused}
    placeholder="secrets/webui.token"
    required
    bind:value={token}
    class="field h-10 min-w-0 flex-1 rounded-full px-4 aria-invalid:border-red-600"
  />
  <button disabled={busy} aria-label="Enter" class="solid grid size-10 shrink-0 place-items-center">
    <svg class="icon size-[18px]"><use href="#i-right" /></svg>
  </button>
</form>
