<script lang="ts">
  import type { Token } from "./highlight.ts";
  import { hub } from "./hub.svelte.ts";
  import { format } from "./toml.ts";

  /** How long the bot may take to come back on a config, in milliseconds. */
  const BACK = 15_000;
  const AWAY = "The hub could not be reached.";
  const GONE = "The bot has not come back. The config before is in run/config.toml.";

  let dialog: HTMLDialogElement;
  let area: HTMLTextAreaElement;
  let colors: HTMLElement;
  /** The file as read, its version (none until it is read, or once it changed since), and the text being edited. */
  let [read, version, text] = $state(["", "", ""]);
  /** What the hub said of the text when it was applied, or of the file when it could not be read. */
  let said = $state("");
  /** Whether an apply was taken and the bot has yet to come back, whether the socket has dropped since, and the text sent. */
  let restarting = $state(false);
  let [dropped, applied] = [false, ""];
  /** The highlighter, once its module has come. */
  let paint: ((text: string) => Token[][]) | undefined = $state();

  /** Whether the text stays as it is: with no file read under it, or applied and the bot yet to come back. */
  const shut = $derived(!version || restarting);
  /** A change to apply, with no reply under way to be cut. */
  const ready = $derived(text !== read && !shut && hub.state === "online" && hub.timeline.live === null);
  const where = $derived(/line (\d+), column (\d+)/.exec(said));
  const stopped = $derived(Object.values(hub.timeline.agents).filter((a) => a.state === "working" || a.state === "input_required"));
  /** The text as the box shows it, in colors once the highlighter has come and plain till then. */
  const lines = $derived(paint?.(text) ?? text.split("\n").map((line) => [{ text: line, light: "", dark: "" }]));

  /** Shows the file: the draft as left, or the file read anew when there is none or the file changed under it. */
  export async function open(): Promise<void> {
    dialog.showModal();
    area.focus();
    if (!paint) void import("./highlight.ts").then((module) => (paint = module.paint), () => undefined);
    if (text === read || !version) await load();
  }

  async function load() {
    const response = await fetch("/config").catch(() => undefined);
    if (!response?.ok) return void (said = (await response?.text()) || AWAY);
    // Its lines ending in LF, as the box's own do whatever the file's do, so a key typed and taken back is no change;
    // and shown without the line break it ends in, which an apply puts back.
    [read, version, said] = [(await response.text()).replace(/\r\n?/g, "\n").replace(/\n$/, ""), response.headers.get("ETag") ?? "", ""];
    text = read;
  }

  async function apply() {
    // Formatted as `bot init` writes it first. A change that formatting undoes, in a file written so or not, starts
    // nothing again: the file's own text comes back, and what was said of an earlier apply goes.
    if ((text = format(text).replace(/\n$/, "")) === format(read).replace(/\n$/, "")) return void ([text, said] = [read, ""]);
    const put = { method: "PUT", body: `${text}\n`, headers: { "If-Match": version } };
    const response = await fetch("/config", put).catch(() => undefined);
    // An answer lost on its way may be the restart's: the socket that drops and comes back tells, or the file.
    if (response && response.status !== 202) {
      // Over a file changed since it was read, the draft is let go at the next open, which reads the file anew.
      if (response.status === 412) version = "";
      return void (said = await response.text());
    }
    [restarting, dropped, applied, said] = [true, false, text, ""];
    // A socket still up by then never dropped: nothing started again, and the file says what became of the text.
    setTimeout(() => restarting && (hub.state === "online" ? void back() : (said = GONE)), BACK);
  }

  $effect(() => {
    if (!restarting) return;
    if (hub.state !== "online") dropped = true;
    else if (dropped) void back();
  });

  /** The bot is back, or never went: the file is read again, and should be the text applied, which is kept if not. */
  async function back() {
    [restarting, version] = [false, ""];
    await load();
    if (version && read !== applied) [text, said] = [applied, "config.toml is not this text: it was not applied, or changed since."];
  }

  /** Puts the caret where the hub said the text goes wrong, in the box's own text: its lines end in LF, whatever the file's do. */
  function jump() {
    const [line, column] = [Number(where?.[1]), Number(where?.[2])];
    const at = area.value.split("\n").slice(0, line - 1).reduce((n, l) => n + l.length + 1, column - 1);
    area.setSelectionRange(at, at);
    area.focus();
  }
</script>

<!--
  Its row is the header's: Apply and the way out stand where the header's two buttons are, beside the room the talk
  keeps for a scroll bar. The text, 4 px under the row, is as wide as the composer and reaches the window's foot.
-->
<dialog bind:this={dialog} aria-label="Configuration" class="m-0 h-dvh max-h-none w-full max-w-none bg-white/65 p-0 text-neutral-900 [backdrop-filter:blur(12px)] scrollbar-gutter-both backdrop:bg-transparent dark:bg-neutral-950/65 dark:text-neutral-100">
  <div class="mx-auto flex h-full max-w-(--column) flex-col px-4">
    <div class="mb-1 flex h-11 shrink-0 items-center justify-end gap-1">
      {#if restarting}
        <span class="grid size-8 shrink-0 place-items-center text-neutral-400">
          <svg class="icon size-4 animate-spin" role="img" aria-label="starting again"><use href="#i-wait" /></svg>
        </span>
      {:else}
        <button onclick={apply} disabled={!ready} aria-label="Apply" class={["grid size-8 shrink-0 place-items-center rounded-full", ready ? "solid" : "text-neutral-300 dark:text-neutral-700"]}>
          <svg class="icon size-4"><use href="#i-check" /></svg>
        </button>
      {/if}
      <button onclick={() => dialog.close()} aria-label="Close" class="quiet -mr-2 grid size-8 place-items-center rounded-full">
        <svg class="icon size-4"><use href="#i-x" /></svg>
      </button>
    </div>
    <!--
      The box's own text is clear, over its colors in the same font, place and lines, so the caret and a selection
      stay its own. Where the text is cut, the colors fade out over the 16 px around them.
    -->
    <div class="relative min-h-0 flex-1 font-mono text-[13px]/5">
      <div bind:this={colors} aria-hidden="true" class="code absolute inset-0 overflow-hidden p-4 pb-[max(1rem,env(safe-area-inset-bottom))] mask-[linear-gradient(transparent,#000_1rem,#000_calc(100%-1rem),transparent),linear-gradient(90deg,transparent,#000_1rem,#000_calc(100%-1rem),transparent)] mask-intersect">
        {#each lines as line, n (n)}
          <div class="h-5 w-max whitespace-pre">{#each line as token, i (i)}<span style:--light={token.light} style:--dark={token.dark}>{token.text}</span>{/each}</div>
        {/each}
      </div>
      <textarea bind:this={area} bind:value={text} onscroll={() => ([colors.scrollTop, colors.scrollLeft] = [area.scrollTop, area.scrollLeft])}
        name="config" aria-label="config.toml" spellcheck="false" autocapitalize="off" autocomplete="off" wrap="off" readonly={shut}
        class="absolute inset-0 resize-none bg-transparent p-4 pb-[max(1rem,env(safe-area-inset-bottom))] text-transparent caret-neutral-900 outline-none dark:caret-neutral-100"></textarea>
    </div>
    {#if said}
      <button onclick={jump} disabled={!where} class="px-4 pt-1.5 pb-[max(1rem,env(safe-area-inset-bottom))] text-left font-mono text-[13px]/5 break-words whitespace-pre-wrap text-red-700 dark:text-red-400">{said}</button>
    {:else if stopped.length && text !== read && !restarting}
      <p class="px-4 pt-1.5 pb-[max(1rem,env(safe-area-inset-bottom))] text-sm/5 text-neutral-500">Applying starts the bot again, and stops {stopped.map((a) => a.id).join(", ")}.</p>
    {/if}
  </div>
</dialog>
