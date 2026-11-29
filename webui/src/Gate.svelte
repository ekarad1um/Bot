<script lang="ts">
  import { hub } from "./hub.svelte.ts";

  let token = $state("");
  let busy = $state(false);

  async function enter(event: SubmitEvent) {
    event.preventDefault();
    if (!token) return;
    busy = true;
    await hub.login(token.trim());
    busy = false;
  }
</script>

<form onsubmit={enter} class="mx-auto flex min-h-dvh max-w-xs items-center gap-2 px-4 pb-[16vh]">
  <!-- A name beside the token, so a password manager can keep it. -->
  <input type="text" name="username" autocomplete="username" value="webui" hidden />
  <!-- A blank placeholder, so that the key shows while the field is empty and unfocused. -->
  <!-- The dots sit low in their line, so 4 px of padding under it centers them. -->
  <input
    type="password"
    name="token"
    autocomplete="current-password"
    aria-label="The observer's token"
    aria-invalid={hub.refused}
    placeholder=" "
    bind:value={token}
    class="field peer h-10 min-w-0 flex-1 rounded-full bg-size-[18px] bg-center bg-no-repeat px-4 pb-1 text-center aria-invalid:border-red-600 placeholder-shown:not-focus:bg-(image:--key)"
  />
  <!-- Gray while the field is empty, but not disabled: Chrome keeps a token it filled from scripts until a click. -->
  <button disabled={busy} aria-label="Enter" class="solid grid size-10 shrink-0 place-items-center peer-placeholder-shown:opacity-30">
    <svg class="icon size-[18px]"><use href="#i-right" /></svg>
  </button>
</form>
