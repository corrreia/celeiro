// The terminal: JSON out (indented for people, one line for programs),
// questions and secrets in.

import { createInterface } from "node:readline/promises";

/** Where output goes: the process's streams, or a test's. */
export const sink = {
  out: (s: string): unknown => process.stdout.write(s),
  err: (s: string): unknown => process.stderr.write(s),
};

export function print(value: unknown): void {
  if (value === undefined || value === null) return;
  if (typeof value === "string") {
    sink.out(value.endsWith("\n") ? value : `${value}\n`);
    return;
  }
  sink.out(`${JSON.stringify(value, null, process.stdout.isTTY ? 2 : undefined)}\n`);
}

export const note = (line: string) => void sink.err(`${line}\n`);

export async function stdin(): Promise<string> {
  const chunks: Buffer[] = [];
  for await (const c of process.stdin) chunks.push(c as Buffer);
  return Buffer.concat(chunks).toString("utf8");
}

export async function ask(question: string): Promise<string> {
  const rl = createInterface({ input: process.stdin, output: process.stderr });
  try {
    return (await rl.question(question)).trim();
  } finally {
    rl.close();
  }
}

/** A secret: piped in (one trailing newline dropped, as `wrangler secret put` reads it), or typed unseen. */
export async function secret(what: string): Promise<string> {
  if (!process.stdin.isTTY) return (await stdin()).replace(/\r?\n$/, "");
  const rl = createInterface({ input: process.stdin, output: process.stderr, terminal: true });
  const out = rl as unknown as { _writeToOutput(s: string): void };
  let hide = false;
  out._writeToOutput = (s) => {
    if (!hide) process.stderr.write(s);
  };
  try {
    const answer = rl.question(`${what}: `);
    hide = true;
    return await answer;
  } finally {
    rl.close();
    process.stderr.write("\n");
  }
}
