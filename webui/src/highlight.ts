// config.toml's colors, as VS Code's TOML grammar and its light and dark themes give them. The editor asks for
// this module when it first opens, so the page itself carries none of it.

import toml from "@shikijs/langs/toml";
import dark from "@shikijs/themes/dark-plus";
import light from "@shikijs/themes/light-plus";
import { createHighlighterCore } from "shiki/core";
import { createJavaScriptRegexEngine } from "shiki/engine/javascript";

/** A run of a line's characters in one color: the light scheme's and the dark one's. */
export type Token = { text: string; light: string; dark: string };

// The regex engine in plain JavaScript: Oniguruma's would need WebAssembly, which the page's policy does not run.
const shiki = await createHighlighterCore({ themes: [light, dark], langs: [toml], engine: createJavaScriptRegexEngine() });

/** The text's lines, each as its runs of one color, which hold every character of it. */
export function paint(text: string): Token[][] {
  const themes = { light: "light-plus", dark: "dark-plus" };
  const { tokens } = shiki.codeToTokens(text, { lang: "toml", themes, defaultColor: false });
  return tokens.map((line) => line.map((t) => ({ text: t.content, light: t.htmlStyle?.["--shiki-light"] ?? "", dark: t.htmlStyle?.["--shiki-dark"] ?? "" })));
}
