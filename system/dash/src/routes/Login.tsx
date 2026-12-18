// Signing in, with the API's accounts (Better Auth, /api/auth): an email and
// a password. Nobody signs up: the first admin comes from the setup link,
// the rest from Settings → Users.

import { useState } from "react";
import type { ReactNode } from "react";
import { Banner, Button, Input } from "@cloudflare/kumo";
import { useSignIn } from "../api";

/** The card the pages outside the dashboard share: signing in, the setup, a terminal's code. */
export function Door({ title, children, onSubmit }: { title: string; children: ReactNode; onSubmit?: () => void }) {
  return (
    <div className="grid min-h-full place-items-center bg-kumo-canvas p-4">
      <form
        className="grid w-full max-w-sm gap-4 rounded-xl bg-kumo-base p-7 ring-1 ring-kumo-line"
        onSubmit={(e) => {
          e.preventDefault();
          onSubmit?.();
        }}
      >
        <div className="flex items-center gap-2.5">
          <img src="/logo-dark.svg" className="hidden size-8 [[data-mode=dark]_&]:block" alt="" />
          <img src="/logo.svg" className="size-8 [[data-mode=dark]_&]:hidden" alt="" />
          <h1 className="text-lg font-semibold text-kumo-default">{title}</h1>
        </div>
        {children}
      </form>
    </div>
  );
}

export function Login({ why = "No account? An admin of this cluster makes one." }: { why?: string }) {
  const signIn = useSignIn();
  const [email, setEmail] = useState("");
  const [password, setPassword] = useState("");
  return (
    <Door title="Sign in to celeiro" onSubmit={() => email && password && !signIn.isPending && signIn.mutate({ email: email.trim(), password })}>
      <Input label="Email" type="email" name="email" autoComplete="username" className="w-full" value={email} onChange={(e) => setEmail(e.target.value)} autoFocus required />
      <Input type="password" label="Password" name="password" autoComplete="current-password" className="w-full" value={password} onChange={(e) => setPassword(e.target.value)} />
      {signIn.isError && <Banner variant="error">{signIn.error.message}</Banner>}
      <Button type="submit" variant="primary" className="w-full" loading={signIn.isPending} disabled={!email || !password}>
        Sign in
      </Button>
      <p className="text-sm text-kumo-subtle">{why}</p>
    </Door>
  );
}
