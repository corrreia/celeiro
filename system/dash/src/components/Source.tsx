// A version's source, highlighted. Loaded on demand: Shiki is large.

import { CodeHighlighted, ShikiProvider } from "@cloudflare/kumo/code";

export default function Source({ code }: { code: string }) {
  return (
    <ShikiProvider engine="javascript" languages={["javascript"]}>
      <CodeHighlighted code={code} lang="javascript" showLineNumbers showCopyButton />
    </ShikiProvider>
  );
}
