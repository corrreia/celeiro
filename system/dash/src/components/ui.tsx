// The page frames of the Cloudflare dashboard, built from Kumo
// (@cloudflare/kumo) components: list pages with an aside, sections,
// the search toolbar, the range menu.

import { createContext, forwardRef, useContext, useMemo, useState } from "react";
import type { ReactNode } from "react";
import { Link as RouterLink } from "@tanstack/react-router";
import { ArrowDownRightIcon, ArrowRightIcon, ArrowUpRightIcon, ArrowsClockwiseIcon, CalendarBlankIcon, CaretDownIcon, MagnifyingGlassIcon } from "@phosphor-icons/react";
import { Button, Dialog, DropdownMenu, Empty, InputGroup, LayerCard, LinkButton, SkeletonLine, Table, TableOfContents, Toolbar, cn, useKumoToastManager, useTableOfContentsActiveId } from "@cloudflare/kumo";
import type { LinkComponentProps } from "@cloudflare/kumo";
import type { Range } from "../../shared/types";

export { cn };

const REPO = "https://github.com/corrreia/celeiro";
export const docs = (path: string) => `${REPO}/blob/master/docs/${path}`;

/** Kumo's links (LinkProvider) go through the router; outside links stay plain anchors. */
export const AppLink = forwardRef<HTMLAnchorElement, LinkComponentProps>(({ href, ...rest }, ref) =>
  href && /^[a-z]+:/i.test(href) ? <a ref={ref} href={href} {...rest} /> : <RouterLink ref={ref} to={href ?? "/"} {...rest} />,
);

/** Opens the quick search from anywhere (the Layout owns it). */
export const SearchContext = createContext<() => void>(() => {});
export const useOpenSearch = () => useContext(SearchContext);

type Tone = "neutral" | "ok" | "warn" | "bad" | "info" | "brand";

/** The status dot the Cloudflare dashboard puts before "Ready", "Enabled"... */
export function Dot({ tone }: { tone: Tone }) {
  const c = { neutral: "bg-kumo-inactive", ok: "bg-kumo-success", warn: "bg-kumo-warning", bad: "bg-kumo-danger", info: "bg-kumo-info", brand: "bg-kumo-brand" }[tone];
  return <span className={cn("inline-block size-2 shrink-0 rounded-full", c)} />;
}

export function Status({ tone, children }: { tone: Tone; children: ReactNode }) {
  return (
    <span className="inline-flex items-center gap-1.5 text-sm whitespace-nowrap">
      <Dot tone={tone} />
      {children}
    </span>
  );
}

/** Loading lines, Kumo's shimmer. */
export function Loading({ lines = 3 }: { lines?: number }) {
  return (
    <div className="grid gap-3 py-2">
      {Array.from({ length: lines }, (_, i) => (
        <SkeletonLine key={i} />
      ))}
    </div>
  );
}

/** A title row: 20px semibold with an optional docs link, as on every Cloudflare list page. */
function Title({ title, docsHref, description, actions }: { title: ReactNode; docsHref?: string; description?: ReactNode; actions?: ReactNode }) {
  return (
    <div className="mb-6 flex flex-col gap-4 sm:flex-row sm:items-center sm:justify-between">
      <div className="grid min-w-0 gap-2">
        <div className="flex items-center gap-2">
          <h1 className="text-[20px] font-semibold text-kumo-default">{title}</h1>
          {docsHref && (
            <LinkButton href={docsHref} target="_blank" rel="noreferrer" size="xs" variant="secondary">
              View docs
            </LinkButton>
          )}
        </div>
        {description && <p className="text-base text-kumo-subtle">{description}</p>}
      </div>
      {actions && <div className="flex shrink-0 items-center gap-2">{actions}</div>}
    </div>
  );
}

/**
 * The Cloudflare list page: a main column and, on wide screens, a 400px
 * aside of usage and details, split by a line down the page.
 */
export function ListPage({
  title,
  docsHref,
  description,
  actions,
  toolbar,
  aside,
  children,
}: {
  title: ReactNode;
  docsHref?: string;
  description?: ReactNode;
  actions?: ReactNode;
  toolbar?: ReactNode;
  aside?: ReactNode;
  children: ReactNode;
}) {
  return (
    // Cloudflare's: the aside appears once the content area (a container, not
    // the window) is 64rem wide; the page padding is 16px, 32px from md.
    <div className="@container min-h-full grow">
      <div className={cn("min-h-full", aside && "@5xl:grid @5xl:grid-cols-[minmax(0,1fr)_400px] @5xl:divide-x @5xl:divide-kumo-line")}>
      <div className="min-w-0 px-4 py-8 md:px-8">
        <Title title={title} docsHref={docsHref} description={description} actions={actions} />
        {/* Too narrow for the aside: its sections go under the title, edge to edge. */}
        {aside && <div className="-mx-4 mb-6 flex flex-col divide-y divide-kumo-line border-y border-kumo-line md:-mx-8 @5xl:hidden">{aside}</div>}
        {toolbar && <div className="sticky top-(--header-height) z-10 -mx-2 mb-6 rounded-xl bg-kumo-elevated p-2 ring ring-kumo-hairline">{toolbar}</div>}
        {children}
      </div>
      {aside && (
        <aside className="hidden @5xl:block">
          <div className="sticky top-(--header-height) flex flex-col divide-y divide-kumo-line">{aside}</div>
        </aside>
      )}
      </div>
    </div>
  );
}

/** One block of a list page's aside: "Usage", "Account details"... */
export function AsideSection({ title, action, children }: { title: string; action?: ReactNode; children: ReactNode }) {
  return (
    <section className="flex flex-col gap-4 px-4 py-6 md:px-8">
      <div className="flex items-center justify-between gap-2">
        <h2 className="text-base font-medium text-kumo-default">{title}</h2>
        {action}
      </div>
      {children}
    </section>
  );
}

/** A label and its value, the rows of "Account details". */
export function Kv({ k, children }: { k: ReactNode; children: ReactNode }) {
  return (
    <div className="flex items-baseline justify-between gap-4 border-b border-dashed border-kumo-line py-2 text-base last:border-b-0">
      <span className="shrink-0 text-kumo-subtle">{k}</span>
      <span className="min-w-0 truncate text-right">{children}</span>
    </div>
  );
}

/** A section of a settings page: an 18px title, its action, then its rows or table. */
export function SettingsSection({ id, title, badge, action, children }: { id: string; title: string; badge?: ReactNode; action?: ReactNode; children: ReactNode }) {
  return (
    <section id={id} className="grid scroll-mt-[132px] gap-3">
      <div className="flex min-h-9 items-center gap-2">
        <h2 className="text-lg font-medium text-kumo-default">{title}</h2>
        {badge}
        {action && <div className="ml-auto">{action}</div>}
      </div>
      {children}
    </section>
  );
}

/**
 * A settings tab: its sections, and on wide screens the table of contents
 * down the right, as the Worker's Settings. Sits under the top bar and a
 * tab bar, both --header-height.
 */
export function SettingsLayout({ sections, children }: { sections: { id: string; label: string }[]; children: ReactNode }) {
  const root = useMemo(() => document.getElementById("scroll"), []);
  const { activeId, selectSection } = useTableOfContentsActiveId({ ids: sections.map((s) => s.id), offset: 2 * 58 + 16, root });
  return (
    <div className="grid grow grid-cols-1 xl:grid-cols-[minmax(0,1fr)_auto] xl:divide-x xl:divide-kumo-line">
      <div className="grid min-w-0 content-start gap-10 px-4 py-8 md:px-8">{children}</div>
      <div className="hidden xl:block">
        <TableOfContents className="sticky top-[calc(var(--header-height)*2)] w-58 p-4">
          <TableOfContents.List>
            {sections.map((s) => (
              <TableOfContents.Item key={s.id} href={`#${s.id}`} active={activeId === s.id} onClick={() => selectSection(s.id)} className={s.id === "danger-zone" ? "text-kumo-danger" : undefined}>
                {s.label}
              </TableOfContents.Item>
            ))}
          </TableOfContents.List>
        </TableOfContents>
      </div>
    </div>
  );
}

/** An empty table's one row. */
/** A table with no rows: Kumo's Empty across all its columns. */
export function EmptyRow({ cols, icon, title, description, commandLine, contents }: { cols: number; icon?: ReactNode; title: string; description?: string; commandLine?: string; contents?: ReactNode }) {
  return (
    <Table.Row>
      <Table.Cell colSpan={cols} className="p-0">
        <Empty size="sm" icon={icon} title={title} description={description} commandLine={commandLine} contents={contents} />
      </Table.Cell>
    </Table.Row>
  );
}

/** The icon an empty state shows, sized and coloured as Cloudflare's. */
export const emptyIcon = (Icon: (p: { size?: number; className?: string }) => ReactNode) => <Icon size={32} className="text-kumo-inactive" />;

/** Links underlined faintly, darker on hover. */
export const underline = "underline decoration-kumo-line underline-offset-2 hover:decoration-current";

/** Workers as links, or a dash. */
export function WorkerLinks({ names, none = "—" }: { names: string[]; none?: ReactNode }) {
  if (!names.length) return <span className="text-kumo-subtle">{none}</span>;
  return (
    <span className="flex flex-wrap gap-x-3">
      {names.map((w) => (
        <AppLink key={w} href={`/workers/${encodeURIComponent(w)}`} className={underline}>
          {w}
        </AppLink>
      ))}
    </span>
  );
}

/** A snippet of config or code, as Cloudflare's empty states show them. */
export function Snippet({ code }: { code: string }) {
  return <pre className="overflow-x-auto rounded-lg bg-kumo-elevated p-4 text-left font-mono text-sm ring ring-kumo-line">{code}</pre>;
}

/** A dialog laid out as Confirm: header, a form body, Cancel and the action in the footer. */
export function FormDialog({ open, onClose, title, action, onSubmit, valid = true, busy, size, children }: { open: boolean; onClose: () => void; title: string; action: string; onSubmit: () => void; valid?: boolean; busy?: boolean; size?: "base" | "lg" | "xl"; children: ReactNode }) {
  return (
    <Dialog.Root open={open} onOpenChange={(o) => !o && onClose()}>
      <Dialog className="p-0" size={size}>
        <div className="border-b border-kumo-line px-6 py-4">
          <Dialog.Title className="text-lg font-semibold">{title}</Dialog.Title>
        </div>
        <form
          onSubmit={(e) => {
            e.preventDefault();
            if (valid && !busy) onSubmit();
          }}
        >
          <div className="grid max-h-[70vh] gap-4 overflow-y-auto p-6">{children}</div>
          <div className="flex justify-end gap-3 border-t border-kumo-line px-6 py-4">
            <Button type="button" variant="secondary" onClick={onClose} disabled={busy}>
              Cancel
            </Button>
            <Button type="submit" variant="primary" disabled={!valid} loading={busy}>
              {action}
            </Button>
          </div>
        </form>
      </Dialog>
    </Dialog.Root>
  );
}

/** One setting: its own card, the name on the left and its value or control on the right. */
export function SettingRow({ label, description, children }: { label: ReactNode; description?: ReactNode; children?: ReactNode }) {
  return (
    <div className="rounded-xl bg-kumo-base ring-1 ring-kumo-line">
      <div className="flex min-h-[54px] items-center justify-between gap-4 py-2.5 pr-2.5 pl-5">
        <div className="grid min-w-0 gap-1">
          <div className="text-base font-medium">{label}</div>
          {description && <div className="text-sm text-kumo-subtle">{description}</div>}
        </div>
        <div className="flex min-w-0 shrink-0 items-center gap-2 pr-2.5 text-base">{children}</div>
      </div>
    </div>
  );
}

/** A collapsible group of panels, as "Key metrics · 6 panels" on Cloudflare's metrics. */
export function PanelGroup({ title, count, children }: { title: string; count: number; children: ReactNode }) {
  const [open, setOpen] = useState(true);
  return (
    <section className="grid gap-3">
      <button type="button" onClick={() => setOpen((o) => !o)} aria-expanded={open} className="flex w-fit cursor-pointer items-center gap-2 text-left">
        <CaretDownIcon className={cn("size-4 text-kumo-subtle transition-transform", !open && "-rotate-90")} />
        <span className="text-lg font-medium">{title}</span>
        <span className="text-sm text-kumo-subtle">
          {count} panel{count === 1 ? "" : "s"}
        </span>
      </button>
      {open && children}
    </section>
  );
}

/**
 * The search toolbar above a list: Kumo's Toolbar with a search group, extra
 * controls and refresh, as one grouped card. Every control in it must be a
 * Toolbar part: a `Select` renders as `render={<Toolbar.Button />}`.
 */
export function SearchToolbar({ value, onChange, placeholder, children, onRefresh, refreshing }: { value: string; onChange: (v: string) => void; placeholder: string; children?: ReactNode; onRefresh?: () => void; refreshing?: boolean }) {
  return (
    <Toolbar className="w-full">
      <Toolbar.InputGroup aria-label={placeholder} className="flex-1">
        <InputGroup.Addon>
          <MagnifyingGlassIcon />
        </InputGroup.Addon>
        <InputGroup.Input placeholder={placeholder} value={value} onChange={(e) => onChange(e.target.value)} />
      </Toolbar.InputGroup>
      {children}
      {onRefresh && (
        <Toolbar.Button shape="square" aria-label="Refresh" onClick={onRefresh}>
          <ArrowsClockwiseIcon className={cn("size-4.5", refreshing && "animate-refresh")} />
        </Toolbar.Button>
      )}
    </Toolbar>
  );
}

/**
 * A card with a header strip. With `to`, the whole header links there and
 * ends in an arrow, the way the Worker overview's cards do.
 */
export function Section({ title, badge, to, action, flush, className, children }: { title: ReactNode; badge?: ReactNode; to?: string; action?: ReactNode; flush?: boolean; className?: string; children: ReactNode }) {
  const head = (
    <>
      <span className="font-medium">{title}</span>
      {badge}
    </>
  );
  return (
    <LayerCard className={className}>
      <LayerCard.Secondary className="flex items-center gap-2">
        {to ? (
          <RouterLink to={to} className="flex min-w-0 flex-1 items-center gap-2 hover:text-kumo-default">
            {head}
            <ArrowRightIcon className="ml-auto size-4" />
          </RouterLink>
        ) : (
          <>
            {head}
            <div className="ml-auto flex items-center gap-2">{action}</div>
          </>
        )}
      </LayerCard.Secondary>
      <LayerCard.Primary className={flush ? "overflow-hidden p-0" : undefined}>{children}</LayerCard.Primary>
    </LayerCard>
  );
}

/** Kumo's Table in a card, the way its examples frame it. */
export function DataTable({ head, children }: { head: ReactNode; children: ReactNode }) {
  return (
    <LayerCard className="p-0">
      <Table>
        <Table.Header>
          <Table.Row>{head}</Table.Row>
        </Table.Header>
        <Table.Body>{children}</Table.Body>
      </Table>
    </LayerCard>
  );
}

export const RANGES: Record<Range, string> = { "1h": "Last hour", "24h": "Last 24 hours", "7d": "Last 7 days" };

/** The time-range button and its menu, as above the Cloudflare analytics. */
export function RangeMenu({ value, onChange }: { value: Range; onChange: (r: Range) => void }) {
  return (
    <DropdownMenu>
      <DropdownMenu.Trigger render={<Button icon={CalendarBlankIcon}>{RANGES[value]}</Button>} />
      <DropdownMenu.Content>
        <DropdownMenu.RadioGroup value={value} onValueChange={(v) => onChange(v as Range)}>
          {(Object.keys(RANGES) as Range[]).map((r) => (
            <DropdownMenu.RadioItem key={r} value={r}>
              {RANGES[r]}
            </DropdownMenu.RadioItem>
          ))}
        </DropdownMenu.RadioGroup>
      </DropdownMenu.Content>
    </DropdownMenu>
  );
}

/** Change from the previous period. `good` says which way is better. */
export function Change({ now, before, good = "up" }: { now: number; before: number | null | undefined; good?: "up" | "down" }) {
  if (!before) return null;
  const p = ((now - before) / before) * 100;
  if (!isFinite(p) || Math.abs(p) < 0.05) return null;
  const up = p > 0;
  const Icon = up ? ArrowUpRightIcon : ArrowDownRightIcon;
  return (
    <span className={cn("inline-flex items-center text-sm font-medium", up === (good === "up") ? "text-kumo-success" : "text-kumo-danger")}>
      <Icon className="size-3.5" />
      {Math.abs(p).toFixed(1)}%
    </span>
  );
}

/** Kumo's dialog laid out like its DeleteResource block: header, body, footer. */
export function Confirm({ open, onClose, title, children, action, onConfirm, busy, destructive = true }: { open: boolean; onClose: () => void; title: string; children: ReactNode; action: string; onConfirm: () => void; busy?: boolean; destructive?: boolean }) {
  return (
    <Dialog.Root open={open} onOpenChange={(o) => !o && onClose()}>
      <Dialog className="p-0">
        <div className="border-b border-kumo-line px-6 py-4">
          <Dialog.Title className="text-lg font-semibold">{title}</Dialog.Title>
        </div>
        <Dialog.Description className="max-w-prose p-6 text-base text-pretty text-kumo-subtle">{children}</Dialog.Description>
        <div className="flex justify-end gap-3 border-t border-kumo-line px-6 py-4">
          <Button variant="secondary" onClick={onClose} disabled={busy}>
            Cancel
          </Button>
          <Button variant={destructive ? "destructive" : "primary"} loading={busy} onClick={onConfirm}>
            {action}
          </Button>
        </div>
      </Dialog>
    </Dialog.Root>
  );
}

export function useToast() {
  const toasts = useKumoToastManager();
  return (text: string, bad?: boolean) => toasts.add({ title: bad ? "Failed" : text, description: bad ? text : undefined, variant: bad ? "error" : "success" });
}
