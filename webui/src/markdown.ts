// Marked-up text as HTML that carries nothing of its own: the tags Markdown makes, and no others.

import DOMPurify from "dompurify";
import { marked } from "marked";

/** No image among them: a photo comes as a part, and an address in someone's text is not fetched. */
const TAGS = "a blockquote br code del em h1 h2 h3 h4 h5 h6 hr input li ol p pre strong sub sup table tbody td th thead tr ul";

const plain = (text: string) => text.replace(/[&<>"]/g, (mark) => `&#${mark.charCodeAt(0)};`);

marked.use({
  renderer: {
    // A code block names its language for the page to show, in no class of anyone's choosing.
    code: ({ text, lang }) => {
      const named = lang?.match(/^\S+/)?.[0];
      return `<pre${named ? ` data-lang="${plain(named)}"` : ""}><code>${plain(text.replace(/\n$/, ""))}\n</code></pre>\n`;
    },
    // An image is shown as the link to it.
    image: ({ href, text }) => `<a href="${plain(href)}">${plain(text || href)}</a>`,
  },
});

DOMPurify.addHook("afterSanitizeAttributes", (node) => {
  // A link opens beside the timeline and tells the other site nothing of where it was followed from.
  if (node.tagName === "A") {
    node.setAttribute("target", "_blank");
    node.setAttribute("rel", "noopener noreferrer");
  }
  // The one input is a task's box, which shows and takes nothing.
  if (node.tagName === "INPUT") {
    node.setAttribute("type", "checkbox");
    node.setAttribute("disabled", "");
  }
});

export function render(text: string): string {
  return DOMPurify.sanitize(marked.parse(text, { async: false, breaks: true }), {
    ALLOWED_TAGS: TAGS.split(" "),
    ALLOWED_ATTR: ["href", "title", "start", "align", "checked", "data-lang"],
    ALLOW_ARIA_ATTR: false,
    ALLOW_DATA_ATTR: false,
  });
}
