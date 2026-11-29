import { svelte } from "@sveltejs/vite-plugin-svelte";
import tailwindcss from "@tailwindcss/vite";
import { defineConfig } from "vite";

// The hub a page under work talks to. It takes a page for its own by its origin, so the dev server presents
// the hub's.
const hub = process.env.BOT_HUB ?? "http://127.0.0.1:7878";
const toHub = { target: hub, headers: { origin: hub }, ws: true, rewriteWsOrigin: true };

export default defineConfig({
  plugins: [tailwindcss(), svelte()],
  server: {
    proxy: Object.fromEntries(["/ws", "/login", "/logout", "/history", "/days", "/media", "/agent", "/config"].map((path) => [path, toHub])),
  },
  // The build that is measured is served to the network by itself, with no way to a hub (scripts/measure.sh).
  preview: { proxy: {} },
});
