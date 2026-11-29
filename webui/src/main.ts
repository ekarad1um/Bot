import { mount } from "svelte";

import "./app.css";
import App from "./App.svelte";
import { frames } from "./frames.ts";
import { hub } from "./hub.svelte.ts";
import { apply, page } from "./timeline.ts";

// Every build gives the console `bot.frames()`, which prints the frames the socket brings. A page under work
// can also be fed frames from it, and a build made to be measured measures itself (scripts/measure.sh); the
// build the hub embeds has neither of those.
Object.assign(window, { bot: { frames } });
if (import.meta.env.DEV) Object.assign(window, { hub, apply, page });
if (import.meta.env.MODE === "measure") void import("./measure.ts").then((measure) => measure.run());

mount(App, { target: document.getElementById("app")! });
