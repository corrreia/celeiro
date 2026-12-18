// Letting a terminal in: `celeiro login` prints a code and this address;
// whoever is signed in here approves it, and the terminal acts as them.

import { useState } from "react";
import { Banner, Button, Input } from "@cloudflare/kumo";
import type { Me } from "../api";
import { useDeviceAnswer, useDeviceCode } from "../api";
import { Door } from "./Login";

export function Device({ me }: { me: Me }) {
  const [code, setCode] = useState(() => (new URLSearchParams(location.search).get("user_code") ?? "").trim().toUpperCase());
  const [typed, setTyped] = useState("");
  const known = useDeviceCode(code);
  const answer = useDeviceAnswer(code);

  if (answer.isSuccess) {
    const approved = answer.variables === "approve";
    return (
      <Door title={approved ? "Approved" : "Denied"}>
        <p className="text-sm text-kumo-subtle">{approved ? "Back to the terminal: it is signed in." : "The terminal was not let in."}</p>
        <Button variant="secondary" className="w-full" onClick={() => location.assign("/")}>
          Open the dashboard
        </Button>
      </Door>
    );
  }
  if (!code || known.isError) {
    return (
      <Door title="Enter the code" onSubmit={() => typed.trim() && setCode(typed.trim().toUpperCase())}>
        <p className="text-sm text-kumo-subtle">
          The one <code className="font-mono text-kumo-default">celeiro login</code> printed.
        </p>
        <Input label="Code" name="user_code" autoComplete="off" className="w-full font-mono uppercase" value={typed} onChange={(e) => setTyped(e.target.value)} autoFocus required />
        {code && known.isError && <Banner variant="error">{known.error.message}</Banner>}
        <Button type="submit" variant="primary" className="w-full" disabled={!typed.trim()}>
          Continue
        </Button>
      </Door>
    );
  }
  return (
    <Door title="Let this terminal in?" onSubmit={() => known.isSuccess && !answer.isPending && answer.mutate("approve")}>
      <p className="text-sm text-kumo-subtle">
        It will act as <span className="font-medium text-kumo-default">{me.email}</span>. Approve only if this is the code your terminal shows.
      </p>
      <div className="rounded-lg bg-kumo-tint py-4 text-center font-mono text-2xl font-semibold tracking-[0.15em] text-kumo-default ring-1 ring-kumo-line">{code}</div>
      {answer.isError && <Banner variant="error">{answer.error.message}</Banner>}
      <Button type="submit" variant="primary" className="w-full" loading={known.isLoading || (answer.isPending && answer.variables === "approve")} disabled={!known.isSuccess || answer.isPending}>
        Approve
      </Button>
      <Button variant="secondary" className="w-full" disabled={!known.isSuccess || answer.isPending} onClick={() => answer.mutate("deny")}>
        Deny
      </Button>
    </Door>
  );
}
