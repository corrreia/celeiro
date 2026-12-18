// The setup link (`/setup#token=…`, from `terraform output setup_url`):
// whoever holds it makes the cluster's first admin, once.

import { useState } from "react";
import { Banner, Button, Input } from "@cloudflare/kumo";
import { useSetup, useSignIn } from "../api";
import { Door } from "./Login";

const MIN = 12;

export function Setup() {
  // A fragment: browsers keep it out of requests, logs and referrers.
  const [token] = useState(() => new URLSearchParams(location.hash.slice(1)).get("token"));
  const setup = useSetup();
  const signIn = useSignIn();
  const [f, setF] = useState({ name: "", email: "", password: "", again: "" });
  const set = (k: keyof typeof f) => (e: { target: { value: string } }) => setF({ ...f, [k]: e.target.value });
  const differ = f.again !== "" && f.password !== f.again;
  const ready = f.name && f.email && f.password.length >= MIN && f.password === f.again;
  const busy = setup.isPending || signIn.isPending;

  if (!token) {
    return (
      <Door title="Set up celeiro">
        <p className="text-sm text-kumo-subtle">This page needs the setup link, which carries the cluster's setup token.</p>
        <Button variant="secondary" className="w-full" onClick={() => location.assign("/")}>
          Sign in
        </Button>
      </Door>
    );
  }
  return (
    <Door
      title="Set up celeiro"
      onSubmit={() => {
        if (!ready || busy) return;
        const email = f.email.trim();
        setup.mutate(
          { token, name: f.name.trim(), email, password: f.password },
          {
            onSuccess: () => {
              history.replaceState(null, "", "/");
              signIn.mutate({ email, password: f.password }, { onSettled: () => location.assign("/") });
            },
          },
        );
      }}
    >
      <p className="text-sm text-kumo-subtle">Create the cluster's first admin. The link works once.</p>
      <Input label="Name" name="name" autoComplete="name" className="w-full" value={f.name} onChange={set("name")} autoFocus required />
      <Input label="Email" type="email" name="email" autoComplete="username" className="w-full" value={f.email} onChange={set("email")} required />
      <Input type="password" label="Password" description={`At least ${MIN} characters.`} name="password" autoComplete="new-password" minLength={MIN} className="w-full" value={f.password} onChange={set("password")} required />
      <Input type="password" label="Password, again" name="again" autoComplete="new-password" className="w-full" value={f.again} onChange={set("again")} error={differ ? "The passwords differ." : undefined} required />
      {setup.isError && <Banner variant="error">{setup.error.message}</Banner>}
      <Button type="submit" variant="primary" className="w-full" loading={busy} disabled={!ready}>
        Create admin
      </Button>
    </Door>
  );
}
