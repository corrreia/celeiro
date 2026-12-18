#!/usr/bin/env node
// The built CLI, or its source from a checkout (Node runs TypeScript as it is).
import { existsSync } from "node:fs";

const built = new URL("../dist/celeiro.mjs", import.meta.url);
const { main } = await import(existsSync(built) ? built.href : new URL("../src/main.ts", import.meta.url).href);
process.exitCode = await main(process.argv.slice(2));
