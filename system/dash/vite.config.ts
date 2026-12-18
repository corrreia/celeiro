import { defineConfig } from "vite";
import react from "@vitejs/plugin-react";
import tailwindcss from "@tailwindcss/vite";

// `npm run dev` serves the app and sends /api and /client to a dashboard already
// deployed on a cluster: DASH_ORIGIN (a node's router) and DASH_HOST (its host).
const origin = process.env.DASH_ORIGIN ?? "http://127.0.0.1:8080";
const host = process.env.DASH_HOST ?? "dash.localhost";

export default defineConfig({
  plugins: [react(), tailwindcss()],
  server: {
    proxy: Object.fromEntries(["/api", "/client"].map((p) => [p, { target: origin, changeOrigin: false, headers: { host } }])),
  },
});
