<script lang="ts">
  import { onDestroy } from "svelte";

  import { render } from "./markdown.ts";
  import { settled } from "./timeline.ts";

  // `live` while more of the text may come. Then what has settled is rendered once, piece by piece, and only
  // the block still growing again; at the end the whole is rendered as one, as it would be from history.
  // `quiet` for what the agent thought, which is shown smaller and paler.
  let { text, live = false, quiet = false }: { text: string; live?: boolean; quiet?: boolean } = $props();
  let pieces: string[] = $state([]);
  let rest = $state("");
  let shown: [string, boolean] | undefined;
  let cut = 0;
  let frame = 0;

  // Text is rendered when it comes, and what streams in after that once a frame.
  $effect.pre(() => {
    // Both are read each time: one left unread would no longer wake this when it changes.
    const now: [string, boolean] = [text, live];
    if (!shown) paint();
    else if (now[0] !== shown[0] || now[1] !== shown[1]) frame ||= requestAnimationFrame(paint);
  });

  function paint() {
    const at = live ? settled(text) : 0;
    if (at < cut) [cut, pieces] = [0, []];
    if (at > cut) pieces.push(render(text.slice(cut, at)));
    [frame, shown, cut, rest] = [0, [text, live], at, render(text.slice(at))];
  }

  /** Gives each code block under `node` a button that copies it, where the page may copy at all. */
  function buttons(node: HTMLElement) {
    for (const block of navigator.clipboard ? node.querySelectorAll("pre") : []) {
      const button = document.createElement("button");
      [button.type, button.className, button.ariaLabel] = ["button", "copy", "Copy"];
      block.append(button);
    }
  }

  /** The last block is drawn anew as it grows, so its buttons come once it has stopped. */
  function last(node: HTMLElement) {
    void rest;
    if (!live) buttons(node);
  }

  /** Copies the code block whose button was pressed, and shows for a moment that it did. */
  function copy(event: MouseEvent) {
    const button = event.target instanceof Element ? event.target.closest("button.copy") : null;
    const code = button?.previousElementSibling?.textContent;
    if (!button || code == null) return;
    void navigator.clipboard.writeText(code.replace(/\n$/, ""));
    button.classList.add("done");
    setTimeout(() => button.classList.remove("done"), 1200);
  }

  onDestroy(() => cancelAnimationFrame(frame));
</script>

<!-- All sanitized above, to the tags Markdown makes: what has settled, then the block still growing. -->
<div class={["md", quiet && "thought"]} onclick={copy} role="presentation">
  {#each pieces as piece, i (i)}<div {@attach buttons}>{@html piece}</div>{/each}
  <div {@attach last}>{@html rest}</div>
</div>
