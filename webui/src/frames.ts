// The frames in the console: once `bot.frames()` is typed there, each frame the socket brings is printed as it
// came, a line of JSON each, as `bot chat --observe --frames` prints it.

/** Where the tab keeps the choice, so a reload keeps it. */
const KEY = "bot.frames";

let on = kept(() => sessionStorage.getItem(KEY) === "on") ?? false;

/** Prints the frames from now on, or with `false` no more. */
export function frames(print = true): void {
  on = print;
  kept(() => sessionStorage.setItem(KEY, print ? "on" : ""));
}

/** Prints a frame as the socket brought it, while the console asks for the frames. */
export function trace(text: string): void {
  if (on) console.log(escaped(text));
}

/**
 * The text with each control character, and each mark that turns what follows around, written as a JSON escape,
 * as the CLI writes it: the same words, and nothing that works the console it is read in.
 */
export function escaped(text: string): string {
  return text.replace(/[\p{Cc}\u202A-\u202E\u2066-\u2069]/gu, (c) => `\\u${c.charCodeAt(0).toString(16).padStart(4, "0")}`);
}

/** What `use` gives, or nothing in a tab that keeps no storage, as a private window may not. */
function kept<T>(use: () => T): T | undefined {
  try {
    return use();
  } catch {
    return undefined;
  }
}
