import { defineConfig } from "vite";
import preact from "@preact/preset-vite";
import { viteSingleFile } from "vite-plugin-singlefile";

// One self-contained index.html, committed into cargo-deluge and served from its binary: the page fetches nothing.
// `npm run dev` proxies the socket and the exports to a running `cargo deluge view` on DELUGE_VIEW_PORT.
const command = `127.0.0.1:${process.env.DELUGE_VIEW_PORT ?? "8080"}`;

export default defineConfig({
  plugins: [preact(), viteSingleFile({ removeViteModuleLoader: true })],
  build: {
    target: "es2022",
    outDir: "../cargo-deluge/src/view/page",
    emptyOutDir: true,
  },
  server: {
    proxy: {
      "/events": { target: `ws://${command}`, ws: true },
      "/export": `http://${command}`,
    },
  },
});
