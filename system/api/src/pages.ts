// The API's two pages, for clusters with no dashboard (which has its own,
// in Kumo; these wear its yellow): /setup makes the
// first admin from the setup token, /device lets a signed-in person approve
// `celeiro login`. Plain HTML; the scripts talk to this same origin.

const STYLE = `
:root { color-scheme: light dark; --fg: #1a1a1a; --mute: #666; --bg: #f6f6f4; --card: #fff; --line: #ddd; --accent: #f2b705; --ink: #16181d; }
@media (prefers-color-scheme: dark) { :root { --fg: #eee; --mute: #999; --bg: #141414; --card: #1e1e1e; --line: #333; --accent: #f2b705; --ink: #16181d; } }
* { box-sizing: border-box; }
body { margin: 0; min-height: 100vh; display: grid; place-items: center; background: var(--bg); color: var(--fg); font: 15px/1.5 system-ui, sans-serif; }
main { width: min(92vw, 380px); background: var(--card); border: 1px solid var(--line); border-radius: 10px; padding: 28px; }
h1 { font-size: 18px; margin: 0 0 4px; }
p { margin: 0 0 16px; color: var(--mute); }
label { display: block; font-size: 13px; margin: 12px 0 4px; }
input { width: 100%; padding: 9px 10px; border: 1px solid var(--line); border-radius: 6px; background: transparent; color: inherit; font: inherit; }
button { margin-top: 18px; width: 100%; padding: 10px; border: 0; border-radius: 6px; background: var(--accent); color: var(--ink); font: inherit; font-weight: 600; cursor: pointer; }
button.quiet { background: transparent; color: var(--mute); border: 1px solid var(--line); margin-top: 8px; }
button:disabled { opacity: .6; cursor: default; }
code { font: 600 22px/1 ui-monospace, monospace; letter-spacing: .12em; display: block; text-align: center; padding: 14px; border: 1px dashed var(--line); border-radius: 6px; }
#error { color: #dc2626; margin: 12px 0 0; }
#error:empty { display: none; }
[hidden] { display: none; }
`;

const HELPERS = `
const $ = (id) => document.getElementById(id);
const show = (id) => { for (const s of document.querySelectorAll("section")) s.hidden = s.id !== id; };
const fail = (m) => { $("error").textContent = m || ""; };
async function call(method, path, body) {
  const r = await fetch(path, { method, credentials: "same-origin", headers: body ? { "content-type": "application/json" } : {}, body: body ? JSON.stringify(body) : undefined });
  const j = await r.json().catch(() => null);
  if (!r.ok) throw new Error((j && (j.errors?.[0]?.message || j.message || j.error_description)) || ("HTTP " + r.status));
  return j;
}
function submit(form, run) {
  form.addEventListener("submit", async (e) => {
    e.preventDefault();
    const b = form.querySelector("button[type=submit]");
    b.disabled = true; fail("");
    try { await run(Object.fromEntries(new FormData(form))); } catch (err) { fail(err.message); } finally { b.disabled = false; }
  });
}
`;

const SETUP = `
const token = new URLSearchParams(location.hash.slice(1)).get("token");
if (!token) show("none");
submit($("form"), async (f) => {
  if (f.password !== f.again) throw new Error("The passwords differ.");
  await call("POST", "/setup", { token, name: f.name, email: f.email, password: f.password });
  history.replaceState(null, "", location.pathname);
  $("where").textContent = location.origin;
  show("done");
});
`;

const DEVICE = `
const code = (new URLSearchParams(location.search).get("user_code") || "").toUpperCase();
async function start() {
  const s = await call("GET", "/api/auth/get-session").catch(() => null);
  if (!s || !s.user) return show("signin");
  if (!code) return show("ask");
  try { await call("GET", "/api/auth/device?user_code=" + encodeURIComponent(code)); } catch (e) { fail(e.message); return show("ask"); }
  $("code").textContent = code; $("who").textContent = s.user.email; show("confirm");
}
submit($("signin-form"), async (f) => { await call("POST", "/api/auth/sign-in/email", { email: f.email, password: f.password }); await start(); });
submit($("ask-form"), async (f) => { location.search = "?user_code=" + encodeURIComponent(f.user_code.trim()); });
submit($("confirm-form"), async () => { await call("POST", "/api/auth/device/approve", { userCode: code }); show("done"); });
$("deny").addEventListener("click", async () => { try { await call("POST", "/api/auth/device/deny", { userCode: code }); show("denied"); } catch (e) { fail(e.message); } });
start().catch((e) => { fail(e.message); show("signin"); });
`;

function page(title: string, body: string, script: string): Response {
  const nonce = crypto.randomUUID();
  const html = `<!doctype html><html lang="en"><head><meta charset="utf-8"><meta name="viewport" content="width=device-width, initial-scale=1"><title>${title}</title><style>${STYLE}</style></head><body><main>${body}<div id="error" role="alert"></div></main><script nonce="${nonce}">${HELPERS}${script}</script></body></html>`;
  return new Response(html, {
    headers: {
      "content-type": "text/html; charset=utf-8",
      "cache-control": "no-store",
      "content-security-policy": `default-src 'none'; style-src 'unsafe-inline'; script-src 'nonce-${nonce}'; connect-src 'self'; base-uri 'none'; form-action 'none'; frame-ancestors 'none'`,
      "referrer-policy": "no-referrer",
      "x-content-type-options": "nosniff",
    },
  });
}

export const setupPage = () =>
  page(
    "Set up celeiro",
    `<section id="setup"><h1>Set up celeiro</h1><p>Create the cluster's first admin.</p>
<form id="form"><label for="name">Name</label><input id="name" name="name" autocomplete="name" required>
<label for="email">Email</label><input id="email" name="email" type="email" autocomplete="username" required>
<label for="password">Password</label><input id="password" name="password" type="password" autocomplete="new-password" minlength="12" required>
<label for="again">Password, again</label><input id="again" name="again" type="password" autocomplete="new-password" minlength="12" required>
<button type="submit">Create admin</button></form></section>
<section id="none" hidden><h1>Set up celeiro</h1><p>This page needs the setup link, which carries the cluster's setup token.</p></section>
<section id="done" hidden><h1>The admin exists</h1><p>The setup link no longer works. Sign in from a terminal with <b>celeiro login <span id="where"></span></b>.</p></section>`,
    SETUP,
  );

export const devicePage = () =>
  page(
    "Sign in to celeiro",
    `<section id="loading"><h1>celeiro</h1><p>One moment.</p></section>
<section id="signin" hidden><h1>Sign in to celeiro</h1><p>To let a terminal act as you.</p>
<form id="signin-form"><label for="email">Email</label><input id="email" name="email" type="email" autocomplete="username" required>
<label for="password">Password</label><input id="password" name="password" type="password" autocomplete="current-password" required>
<button type="submit">Sign in</button></form></section>
<section id="ask" hidden><h1>Enter the code</h1><p>The one <b>celeiro login</b> printed.</p>
<form id="ask-form"><label for="user_code">Code</label><input id="user_code" name="user_code" autocomplete="off" required><button type="submit">Continue</button></form></section>
<section id="confirm" hidden><h1>Let this terminal in?</h1><p>It will act as <b id="who"></b>. Approve only if this is the code your terminal shows.</p>
<code id="code"></code><form id="confirm-form"><button type="submit">Approve</button></form><button class="quiet" id="deny">Deny</button></section>
<section id="done" hidden><h1>Approved</h1><p>Back to the terminal: it is signed in.</p></section>
<section id="denied" hidden><h1>Denied</h1><p>The terminal was not let in.</p></section>`,
    DEVICE,
  );
