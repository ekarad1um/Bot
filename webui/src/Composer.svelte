<script lang="ts">
  import { hub } from "./hub.svelte.ts";
  import { base64, shrink } from "./photo.ts";
  import type { WirePart } from "./protocol.ts";

  let text = $state("");
  let photos: { data: string; view: string }[] = $state([]);
  let area: HTMLTextAreaElement;
  let picker: HTMLInputElement;
  const live = $derived(hub.timeline.live);
  const ready = $derived(text.trim() !== "" || photos.length > 0);

  /** A new id for an input: the hub answers one id once. */
  const id = () => [...crypto.getRandomValues(new Uint8Array(12))].map((byte) => byte.toString(16).padStart(2, "0")).join("");

  function send() {
    const words: WirePart[] = text.trim() ? [{ text: text.trim() }] : [];
    const parts = [...words, ...photos.map(({ data }) => ({ image: { mime: "image/jpeg", data } }))];
    // What the socket did not take stays to be sent again.
    if (!parts.length || !hub.send({ type: "input", id: id(), from: { owner: true }, parts })) return;
    photos.forEach((photo) => URL.revokeObjectURL(photo.view));
    [text, photos, hub.timeline.error] = ["", [], undefined];
    hub.said++;
    area.style.height = "";
  }

  function typed() {
    // The first key of a message tells the hub the owner is about to speak.
    if (text.length === 1) hub.send({ type: "presence", state: "active" });
    area.style.height = "";
    area.style.height = `${area.scrollHeight}px`;
  }

  function key(event: KeyboardEvent) {
    // Enter sends, but not while it picks a word in an input method, and not with Shift. Safari ends a word's
    // pick with an Enter no longer composing, by key code 229.
    if (event.key !== "Enter" || event.shiftKey || event.isComposing || event.keyCode === 229) return;
    event.preventDefault();
    send();
  }

  async function attach(files: Iterable<File>) {
    for (const file of files) {
      if (!file.type.startsWith("image/")) continue;
      // One the browser cannot open is named, and the rest are still taken.
      try {
        const small = await shrink(file);
        photos.push({ data: await base64(small), view: URL.createObjectURL(small) });
      } catch {
        hub.timeline.error = `${file.name} could not be opened as a photo.`;
      }
    }
  }

  function drop(at: number) {
    URL.revokeObjectURL(photos[at]!.view);
    photos.splice(at, 1);
  }
</script>

<!--
  The room the talk keeps for a scroll bar is kept here as there, so the two line up at any width. Its buttons are
  as tall as a line of its words with the space around it, so the three sit level.
-->
<footer class="overflow-hidden px-4 pt-1 pb-[max(0.75rem,env(safe-area-inset-bottom))] scrollbar-gutter-both">
  {#if hub.timeline.error}
    <p role="alert" class="mx-auto max-w-[calc(var(--column)-2rem)] px-3.5 pb-1.5 text-sm/5 text-red-700 dark:text-red-400">{hub.timeline.error}</p>
  {/if}
  <div class="field mx-auto max-w-[calc(var(--column)-2rem)] p-1.5">
    {#if photos.length}
      <ul class="flex flex-wrap gap-2 px-2 pt-2 pb-1.5">
        {#each photos as photo, i (photo.view)}
          <li class="relative">
            <img src={photo.view} alt="" class="size-16 rounded-lg object-cover" />
            <button
              onclick={() => drop(i)}
              aria-label="Remove the photo"
              class="solid absolute -top-1.5 -right-1.5 grid size-5 place-items-center"
            >
              <svg class="icon size-3"><use href="#i-x" /></svg>
            </button>
          </li>
        {/each}
      </ul>
    {/if}
    <div class="flex items-end gap-1">
      <input
        bind:this={picker}
        type="file"
        name="photos"
        accept="image/png,image/jpeg,image/gif,image/webp"
        multiple
        hidden
        onchange={() => attach(picker.files ?? []).then(() => (picker.value = ""))}
      />
      <button onclick={() => picker.click()} aria-label="Attach a photo" class="quiet grid size-8 shrink-0 place-items-center rounded-full">
        <svg class="icon size-[18px]"><use href="#i-attach" /></svg>
      </button>
      <textarea
        bind:this={area}
        bind:value={text}
        oninput={typed}
        onkeydown={key}
        onpaste={(event) => attach(event.clipboardData?.files ?? [])}
        rows="1"
        name="message"
        aria-label="Message"
        class="max-h-48 min-w-0 flex-1 resize-none bg-transparent px-1 py-1 outline-none"
      ></textarea>
      {#if hub.timeline.queued}
        <span class="grid size-8 shrink-0 place-items-center text-neutral-400">
          <svg class="icon size-4" role="img" aria-label="queued"><use href="#i-clock" /></svg>
        </span>
      {/if}
      {#if live && !ready}
        <button
          onclick={() => hub.send({ type: "interrupt", turn: live.turn, heard: null })}
          aria-label="Stop"
          class="solid grid size-8 shrink-0 place-items-center"
        >
          <span class="size-3 rounded-[2px] bg-current"></span>
        </button>
      {:else}
        <button onclick={send} disabled={!ready || hub.state !== "online"} aria-label="Send" class="solid grid size-8 shrink-0 place-items-center">
          <svg class="icon size-[18px]"><use href="#i-up" /></svg>
        </button>
      {/if}
    </div>
  </div>
</footer>
