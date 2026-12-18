// The frame around every page, as the Cloudflare dashboard draws it: Kumo's
// Sidebar (its header and the top bar are both --header-height, 58px, so
// their lines meet), a sticky top bar with breadcrumbs on detail pages, and
// the quick search (Ctrl K).

import { useEffect, useMemo, useState } from "react";
import type { ReactNode } from "react";
import { Outlet, useLocation, useNavigate } from "@tanstack/react-router";
import {
  ArchiveIcon,
  BookOpenIcon,
  BrowserIcon,
  CertificateIcon,
  ChartBarIcon,
  CodeIcon,
  CpuIcon,
  CubeIcon,
  DatabaseIcon,
  FlowArrowIcon,
  GearIcon,
  HardDriveIcon,
  HardDrivesIcon,
  HouseIcon,
  KeyIcon,
  LightningIcon,
  ListNumbersIcon,
  MagnifyingGlassIcon,
  MoonIcon,
  ShippingContainerIcon,
  SignOutIcon,
  StackIcon,
  SunIcon,
  UserCircleIcon,
} from "@phosphor-icons/react";
import type { Icon } from "@phosphor-icons/react";
import { Breadcrumbs, Button, CommandPalette, DropdownMenu, Empty, Input, LinkButton, LinkProvider, Sidebar, Toasty } from "@cloudflare/kumo";
import type { Me } from "../api";
import { useChangePassword, useClusterState, useSession, useSignOut } from "../api";
import { ago } from "../format";
import { useSystem } from "../system";
import { Login } from "../routes/Login";
import { Device } from "../routes/Device";
import { Setup } from "../routes/Setup";
import { AppLink, FormDialog, SearchContext, Status, cn, docs, useToast } from "./ui";

type Leaf = { to: string; label: string; icon: Icon };
type Group = { label: string; icon: Icon; items: Leaf[] };
type Section = { title?: string; entries: (Leaf | Group)[] };

const NAV: Section[] = [
  { entries: [{ to: "/", label: "Cluster home", icon: HouseIcon }] },
  {
    title: "Build",
    entries: [
      {
        label: "Compute",
        icon: CpuIcon,
        items: [
          { to: "/workers", label: "Workers", icon: CodeIcon },
          { to: "/containers", label: "Containers", icon: ShippingContainerIcon },
          { to: "/durable-objects", label: "Durable Objects", icon: CubeIcon },
          { to: "/queues", label: "Queues", icon: ListNumbersIcon },
          { to: "/workflows", label: "Workflows", icon: FlowArrowIcon },
          { to: "/browser-run", label: "Browser Run", icon: BrowserIcon },
        ],
      },
      {
        label: "Storage & databases",
        icon: DatabaseIcon,
        items: [
          { to: "/r2", label: "R2 Object Storage", icon: ArchiveIcon },
          { to: "/hyperdrive", label: "Postgres & MySQL (Hyperdrive)", icon: LightningIcon },
          { to: "/kv", label: "Workers KV", icon: KeyIcon },
          { to: "/d1", label: "D1 SQL Database", icon: DatabaseIcon },
          { to: "/analytics-engine", label: "Analytics Engine", icon: ChartBarIcon },
        ],
      },
    ],
  },
  {
    title: "Manage cluster",
    entries: [
      { to: "/nodes", label: "Nodes", icon: HardDrivesIcon },
      { to: "/system", label: "System", icon: StackIcon },
      { to: "/storage", label: "Bucket usage", icon: HardDriveIcon },
      { to: "/mtls", label: "mTLS certificates", icon: CertificateIcon },
      { to: "/settings", label: "Settings", icon: GearIcon },
    ],
  },
];

const isGroup = (e: Leaf | Group): e is Group => "items" in e;
const active = (path: string, to: string) => (to === "/" ? path === "/" : path === to || path.startsWith(to + "/"));
const LEAVES = NAV.flatMap((s) => s.entries.flatMap((e) => (isGroup(e) ? e.items : [e])));

function useTheme() {
  const [dark, setDark] = useState(() => document.documentElement.dataset.mode === "dark");
  useEffect(() => {
    document.documentElement.dataset.mode = dark ? "dark" : "light";
    localStorage.setItem("theme", dark ? "dark" : "light");
  }, [dark]);
  return [dark, () => setDark((d) => !d)] as const;
}

function Nav({ onSearch }: { onSearch: () => void }) {
  const path = useLocation({ select: (l) => l.pathname });
  return (
    <Sidebar>
      <Sidebar.Header>
        <AppLink href="/" className="flex min-w-0 items-center gap-2.5 rounded-lg px-1.5 py-1.5 hover:bg-kumo-tint">
          <img src="/logo-dark.svg" className="hidden size-7 shrink-0 [[data-mode=dark]_&]:block" alt="" />
          <img src="/logo.svg" className="size-7 shrink-0 [[data-mode=dark]_&]:hidden" alt="" />
          <span className="truncate text-sm font-medium text-kumo-default">celeiro</span>
        </AppLink>
      </Sidebar.Header>
      <Sidebar.Content>
        <div className="mb-3 px-0.5 group-data-[state=collapsed]/sidebar:hidden">
          <Button variant="secondary" size="sm" className="h-8 w-full justify-start font-normal" icon={MagnifyingGlassIcon} onClick={onSearch}>
            Quick search...
            <kbd className="ml-auto font-sans text-xs text-kumo-subtle">Ctrl K</kbd>
          </Button>
        </div>
        {NAV.map((s, i) => (
          <Sidebar.Group key={i}>
            {s.title && <Sidebar.GroupLabel>{s.title}</Sidebar.GroupLabel>}
            <Sidebar.Menu>
              {s.entries.map((e) =>
                isGroup(e) ? (
                  <Sidebar.MenuItem key={e.label}>
                    <Sidebar.Collapsible defaultOpen={e.items.some((x) => active(path, x.to))}>
                      <Sidebar.CollapsibleTrigger
                        render={
                          <Sidebar.MenuButton icon={e.icon} tooltip={e.label}>
                            {e.label}
                            <Sidebar.MenuChevron />
                          </Sidebar.MenuButton>
                        }
                      />
                      <Sidebar.CollapsibleContent>
                        <Sidebar.MenuSub>
                          {e.items.map((x) => (
                            <Sidebar.MenuSubButton key={x.to} href={x.to} active={active(path, x.to)}>
                              {x.label}
                            </Sidebar.MenuSubButton>
                          ))}
                        </Sidebar.MenuSub>
                      </Sidebar.CollapsibleContent>
                    </Sidebar.Collapsible>
                  </Sidebar.MenuItem>
                ) : (
                  <Sidebar.MenuButton key={e.to} icon={e.icon} href={e.to} active={active(path, e.to)} tooltip={e.label}>
                    {e.label}
                  </Sidebar.MenuButton>
                ),
              )}
            </Sidebar.Menu>
          </Sidebar.Group>
        ))}
      </Sidebar.Content>
      <Sidebar.Footer>
        <Sidebar.Trigger />
      </Sidebar.Footer>
    </Sidebar>
  );
}

/** The list pages whose detail pages get breadcrumbs. */
const CRUMBS: Record<string, { label: string; icon: Icon }> = {
  workers: { label: "Workers", icon: CodeIcon },
  hyperdrive: { label: "Hyperdrive", icon: LightningIcon },
  "analytics-engine": { label: "Analytics Engine", icon: ChartBarIcon },
};

/** Breadcrumbs on detail pages only; list pages leave the bar empty, as Cloudflare does. */
function Crumbs() {
  const path = useLocation({ select: (l) => l.pathname });
  const parts = path.split("/").filter(Boolean);
  const { roles } = useSystem();
  // The cluster's own workers sit under System, not Workers.
  const system = parts[0] === "workers" && !!parts[1] && roles.has(decodeURIComponent(parts[1]));
  const c = system ? { label: "System", icon: StackIcon } : CRUMBS[parts[0]];
  if (!c || !parts[1]) return null;
  const I = c.icon;
  return (
    <Breadcrumbs>
      <Breadcrumbs.Link href={system ? "/system" : `/${parts[0]}`} icon={<I />}>
        {c.label}
      </Breadcrumbs.Link>
      <Breadcrumbs.Separator />
      <Breadcrumbs.Current>{decodeURIComponent(parts[1])}</Breadcrumbs.Current>
    </Breadcrumbs>
  );
}

function Live() {
  const { data, isError, dataUpdatedAt } = useClusterState();
  if (isError) return <Status tone="bad">API unreachable</Status>;
  if (!data) return null;
  const up = data.nodes.filter((n) => !n.stale && n.health === "ready").length;
  return (
    <span className="px-2 text-kumo-subtle" title={`Updated ${ago(dataUpdatedAt)}`}>
      <Status tone={up ? "ok" : "bad"}>
        {up} node{up === 1 ? "" : "s"} ready
      </Status>
    </span>
  );
}

type Item = { id: string; title: string; to: string; kind: "Page" | "Worker" };
type ItemGroup = { id: string; label: string; items: Item[] };

function Search({ open, onClose }: { open: boolean; onClose: () => void }) {
  const [q, setQ] = useState("");
  const navigate = useNavigate();
  const { data } = useClusterState();
  const groups = useMemo<ItemGroup[]>(() => {
    const needle = q.trim().toLowerCase();
    const match = (i: Item) => !needle || i.title.toLowerCase().includes(needle);
    const pages = LEAVES.map((l) => ({ id: l.to, title: l.label, to: l.to, kind: "Page" as const })).filter(match);
    const workers = (data?.workers ?? []).map((w) => ({ id: `w:${w.name}`, title: w.name, to: `/workers/${encodeURIComponent(w.name)}`, kind: "Worker" as const })).filter(match);
    return [
      { id: "workers", label: "Workers", items: workers },
      { id: "pages", label: "Pages", items: pages },
    ].filter((g) => g.items.length);
  }, [q, data]);
  useEffect(() => setQ(""), [open]);
  const go = (i: Item) => {
    onClose();
    navigate({ to: i.to });
  };
  return (
    <CommandPalette.Root
      open={open}
      onOpenChange={(o) => !o && onClose()}
      items={groups}
      value={q}
      onValueChange={setQ}
      itemToStringValue={(g: ItemGroup) => g.label}
      onSelect={(i: Item) => go(i)}
      getSelectableItems={(gs: ItemGroup[]) => gs.flatMap((g) => g.items)}
    >
      <CommandPalette.Input placeholder="Search pages and workers" />
      <CommandPalette.List>
        <CommandPalette.Results>
          {(g: ItemGroup) => (
            <CommandPalette.Group key={g.id} items={g.items}>
              <CommandPalette.GroupLabel>{g.label}</CommandPalette.GroupLabel>
              <CommandPalette.Items>
                {(i: Item) => (
                  <CommandPalette.Item key={i.id} value={i} onClick={() => go(i)}>
                    <span className="flex items-center gap-3">
                      <span className="text-kumo-subtle">{i.kind === "Worker" ? <CodeIcon /> : <StackIcon />}</span>
                      {i.title}
                    </span>
                  </CommandPalette.Item>
                )}
              </CommandPalette.Items>
            </CommandPalette.Group>
          )}
        </CommandPalette.Results>
        <CommandPalette.Empty>Nothing matches “{q}”</CommandPalette.Empty>
      </CommandPalette.List>
    </CommandPalette.Root>
  );
}

function PasswordDialog({ open, onClose }: { open: boolean; onClose: () => void }) {
  const change = useChangePassword();
  const toast = useToast();
  const [current, setCurrent] = useState("");
  const [next, setNext] = useState("");
  useEffect(() => {
    setCurrent("");
    setNext("");
  }, [open]);
  return (
    <FormDialog
      open={open}
      onClose={onClose}
      title="Change password"
      action="Change"
      valid={!!current && next.length >= 12}
      busy={change.isPending}
      onSubmit={() => change.mutate({ currentPassword: current, newPassword: next }, { onSuccess: () => (toast("Password changed; other sessions are signed out"), onClose()), onError: (e) => toast(e.message, true) })}
    >
      <Input type="password" label="Current password" autoComplete="current-password" className="w-full" value={current} onChange={(e) => setCurrent(e.target.value)} />
      <Input type="password" label="New password" autoComplete="new-password" className="w-full" value={next} onChange={(e) => setNext(e.target.value)} description="12 characters or more." />
    </FormDialog>
  );
}

/** Who is signed in, and the way out. */
function Account({ me }: { me: Me }) {
  const signOut = useSignOut();
  const [password, setPassword] = useState(false);
  return (
    <>
      <DropdownMenu>
        <DropdownMenu.Trigger render={<Button variant="ghost" shape="square" aria-label={`Signed in as ${me.email}`} icon={UserCircleIcon} />} />
        <DropdownMenu.Content align="end">
          <div className="grid gap-0.5 px-2 py-1.5">
            <span className="font-medium text-kumo-default">{me.email}</span>
            <span className="text-sm text-kumo-subtle">{me.role === "admin" ? "Admin" : "User"}</span>
          </div>
          <DropdownMenu.Separator />
          <DropdownMenu.Item icon={KeyIcon} onClick={() => setPassword(true)}>
            Change password
          </DropdownMenu.Item>
          <DropdownMenu.Item icon={SignOutIcon} onClick={() => signOut.mutate()}>
            Sign out
          </DropdownMenu.Item>
        </DropdownMenu.Content>
      </DropdownMenu>
      <PasswordDialog open={password} onClose={() => setPassword(false)} />
    </>
  );
}

/** The app for someone signed in; the sign-in screen otherwise. */
export function Layout() {
  const session = useSession();
  // Outside the dashboard: the setup link needs nobody signed in, and a terminal's code only an answer.
  const path = location.pathname;
  if (path === "/setup" && !session.data) return <Setup />;
  if (session.isLoading) return null;
  if (session.isError) {
    return (
      <div className="grid h-full place-items-center">
        <Empty title="The API is unreachable" description={session.error.message} />
      </div>
    );
  }
  if (!session.data) return path === "/device" ? <Login why="To let a terminal act as you." /> : <Login />;
  if (path === "/device") return <Device me={session.data} />;
  return <Shell me={session.data} />;
}

function Shell({ me }: { me: Me }) {
  const [search, setSearch] = useState(false);
  const [dark, toggleTheme] = useTheme();
  useEffect(() => {
    const onKey = (e: KeyboardEvent) => {
      if ((e.ctrlKey || e.metaKey) && e.key.toLowerCase() === "k") {
        e.preventDefault();
        setSearch((s) => !s);
      }
    };
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, []);
  return (
    <LinkProvider component={AppLink}>
      <Toasty>
        <SearchContext.Provider value={() => setSearch(true)}>
          <Sidebar.Provider defaultOpen className="h-full">
            <Nav onSearch={() => setSearch(true)} />
            <div id="scroll" className="flex h-full min-w-0 flex-1 flex-col overflow-y-auto">
              <header className="sticky top-0 z-20 flex h-(--header-height) shrink-0 items-center gap-2 border-b border-kumo-line bg-kumo-canvas px-4">
                <Crumbs />
                <div className="ml-auto flex shrink-0 items-center gap-1">
                  <Live />
                  <LinkButton variant="ghost" icon={BookOpenIcon} href={docs("api.md")} target="_blank" rel="noreferrer">
                    Docs
                  </LinkButton>
                  <Button variant="ghost" shape="square" aria-label={dark ? "Light theme" : "Dark theme"} icon={dark ? SunIcon : MoonIcon} onClick={toggleTheme} />
                  <Account me={me} />
                </div>
              </header>
              <main className="flex grow flex-col">
                <Outlet />
              </main>
            </div>
          </Sidebar.Provider>
          <Search open={search} onClose={() => setSearch(false)} />
        </SearchContext.Provider>
      </Toasty>
    </LinkProvider>
  );
}

/** The home page's centred column: 1000px, as the Cloudflare account home. */
export function Centered({ children }: { children: ReactNode }) {
  return <div className="grid grid-cols-[minmax(16px,1fr)_minmax(0,1000px)_minmax(16px,1fr)] pt-8 pb-6 *:col-start-2 md:grid-cols-[minmax(32px,1fr)_minmax(0,1000px)_minmax(32px,1fr)]">{children}</div>;
}

/** A detail page's body: the Worker tabs. */
export function Body({ children, className }: { children: ReactNode; className?: string }) {
  return <div className={cn("px-4 py-8 md:px-8", className)}>{children}</div>;
}
