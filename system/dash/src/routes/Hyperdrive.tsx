// Hyperdrive configs (SYS `hyperdrive`), after Cloudflare's "Hyperdrive"
// pages: the list with its "Connect database" dialog, and a config's
// Settings tab. Passwords go in and never come back.

import { useEffect, useMemo, useState } from "react";
import { useNavigate, useParams } from "@tanstack/react-router";
import { CopyIcon, LightningIcon, PencilSimpleIcon, PlugsIcon, PlusIcon, TrashIcon } from "@phosphor-icons/react";
import { Badge, Button, DeleteResource, Empty, Input, LayerCard, LinkButton, SensitiveInput, Select, Table, Tabs } from "@cloudflare/kumo";
import type { HyperdriveConfig, HyperdriveOrigin, HyperdriveScheme } from "../../shared/types";
import { useAdmin, useBoundBy, useDeleteHyperdrive, useHyperdrive, useHyperdrives, usePutHyperdrive } from "../api";
import { Body } from "../components/Layout";
import {
  AppLink,
  AsideSection,
  DataTable,
  EmptyRow,
  emptyIcon,
  FormDialog,
  Kv,
  ListPage,
  Loading,
  SearchToolbar,
  SettingRow,
  SettingsLayout,
  SettingsSection,
  WorkerLinks,
  docs,
  underline,
  useToast,
} from "../components/ui";
import { ago } from "../format";

const SCHEMES: Record<HyperdriveScheme, { label: string; port: number }> = {
  postgresql: { label: "PostgreSQL", port: 5432 },
  mysql: { label: "MySQL", port: 3306 },
};

const ID = /^[A-Za-z0-9_-]{1,64}$/;
const enc = encodeURIComponent;
const useBound = () => useBoundBy((m) => (m.hyperdrive ?? []).map((b) => ({ binding: b.binding, name: b.id })));
const date = (ms: number) => new Date(ms).toLocaleString();

type Mode = "string" | "fields";

function ConnectDialog({ open, onClose }: { open: boolean; onClose: () => void }) {
  const put = usePutHyperdrive();
  const toast = useToast();
  const navigate = useNavigate();
  const [id, setId] = useState("");
  const [mode, setMode] = useState<Mode>("string");
  const [scheme, setScheme] = useState<HyperdriveScheme>("postgresql");
  const [conn, setConn] = useState("");
  const [o, setO] = useState({ host: "", port: "5432", database: "", user: "", password: "" });
  useEffect(() => {
    if (!open) return;
    setId("");
    setMode("string");
    setScheme("postgresql");
    setConn("");
    setO({ host: "", port: "5432", database: "", user: "", password: "" });
  }, [open]);
  const port = Number(o.port);
  const valid =
    ID.test(id) &&
    (mode === "string"
      ? /^(postgres|postgresql|mysql):\/\/\S+$/.test(conn.trim())
      : !!o.host.trim() && Number.isInteger(port) && port > 0 && port < 65536 && !!o.database.trim() && !!o.user.trim() && !!o.password);
  const submit = () =>
    put.mutate(
      {
        id,
        spec:
          mode === "string"
            ? { connection_string: conn.trim() }
            : { origin: { scheme, host: o.host.trim(), port, database: o.database.trim(), user: o.user.trim() }, password: o.password },
      },
      {
        onSuccess: () => {
          toast(`Created ${id}; workers that bind it reach the database within seconds`);
          onClose();
          navigate({ to: "/hyperdrive/$id", params: { id } });
        },
        onError: (e) => toast(e.message, true),
      },
    );
  return (
    <FormDialog open={open} onClose={onClose} title="Connect database" action="Create" onSubmit={submit} valid={valid} busy={put.isPending} size="lg">
      <Input label="Name" className="w-full font-mono" placeholder="my-database" value={id} onChange={(e) => setId(e.target.value)} description="The id wrangler.jsonc binds: letters, digits, - and _." autoFocus />
      <Select
        label="Database type"
        value={scheme}
        onValueChange={(v) => {
          const s = v as HyperdriveScheme;
          setScheme(s);
          if (o.port === String(SCHEMES[scheme].port)) setO({ ...o, port: String(SCHEMES[s].port) });
        }}
        renderValue={(v: HyperdriveScheme) => SCHEMES[v].label}
      >
        {(Object.keys(SCHEMES) as HyperdriveScheme[]).map((s) => (
          <Select.Option key={s} value={s}>
            {SCHEMES[s].label}
          </Select.Option>
        ))}
      </Select>
      <Tabs
        variant="segmented"
        value={mode}
        onValueChange={(v) => setMode(v as Mode)}
        tabs={[
          { value: "string", label: "Connection string" },
          { value: "fields", label: "Connection parameters" },
        ]}
      />
      {mode === "string" ? (
        <SensitiveInput
          label="Connection string"
          className="w-full font-mono"
          placeholder={scheme === "mysql" ? "mysql://user:password@host:3306/database" : "postgres://user:password@host:5432/database"}
          value={conn}
          onChange={(e) => setConn(e.target.value)}
          autoComplete="off"
        />
      ) : (
        <>
          <div className="grid grid-cols-[minmax(0,1fr)_110px] gap-3">
            <Input label="Host" className="w-full font-mono" placeholder="db.example.com" value={o.host} onChange={(e) => setO({ ...o, host: e.target.value })} />
            <Input label="Port" type="number" className="w-full" value={o.port} onChange={(e) => setO({ ...o, port: e.target.value })} />
          </div>
          <Input label="Database" className="w-full font-mono" value={o.database} onChange={(e) => setO({ ...o, database: e.target.value })} />
          <Input label="User" className="w-full font-mono" value={o.user} onChange={(e) => setO({ ...o, user: e.target.value })} autoComplete="off" />
          <SensitiveInput label="Password" className="w-full" value={o.password} onChange={(e) => setO({ ...o, password: e.target.value })} autoComplete="new-password" />
        </>
      )}
      <p className="text-sm text-kumo-subtle">The password is sealed under the cluster&apos;s KMS key like workers&apos; secrets. Nobody can read it back, this dashboard included.</p>
    </FormDialog>
  );
}

export function HyperdriveList() {
  const list = useHyperdrives();
  const admin = useAdmin();
  const bound = useBound();
  const [q, setQ] = useState("");
  const [connecting, setConnecting] = useState(false);
  const rows = useMemo(() => {
    const needle = q.trim().toLowerCase();
    return (list.data ?? [])
      .filter((c) => !needle || c.id.toLowerCase().includes(needle) || c.origin.host.toLowerCase().includes(needle) || c.origin.database.toLowerCase().includes(needle))
      .sort((a, b) => a.id.localeCompare(b.id));
  }, [list.data, q]);
  const connect = admin && (
    <Button variant="primary" icon={PlusIcon} onClick={() => setConnecting(true)}>
      Connect database
    </Button>
  );
  return (
    <ListPage
      title="Hyperdrive"
      docsHref={docs("bindings.md")}
      description="Connect to your existing Postgres and MySQL databases."
      actions={connect}
      toolbar={<SearchToolbar value={q} onChange={setQ} placeholder="Search configurations" onRefresh={() => list.refetch()} refreshing={list.isFetching} />}
      aside={
        <AsideSection title="Usage">
          <div>
            <Kv k="Configurations">{list.data?.length ?? "—"}</Kv>
            <Kv k="Bound by workers">{list.data ? list.data.filter((c) => bound.has(c.id)).length : "—"}</Kv>
          </div>
        </AsideSection>
      }
    >
      {list.isLoading ? (
        <Loading lines={6} />
      ) : list.isError ? (
        <LayerCard>
          <LayerCard.Primary>
            <Empty title="Couldn't list the configurations" description={list.error.message} />
          </LayerCard.Primary>
        </LayerCard>
      ) : !rows.length ? (
        <LayerCard>
          <LayerCard.Primary>
            <Empty
              icon={<LightningIcon size={40} className="text-kumo-inactive" />}
              title={q ? "No configuration matches" : "No Hyperdrive configurations"}
              description={
                q ? `Nothing matches “${q}”.` : 'Connect a database, then bind it in wrangler.jsonc: "hyperdrive": [{ "binding": "DB", "id": "<name>" }]. env.DB.connectionString reaches it.'
              }
              contents={!q && connect}
            />
          </LayerCard.Primary>
        </LayerCard>
      ) : (
        <DataTable
          head={
            <>
              <Table.Head>Name</Table.Head>
              <Table.Head>Hostname</Table.Head>
              <Table.Head className="text-right">Port</Table.Head>
              <Table.Head>Database</Table.Head>
              <Table.Head>Scheme</Table.Head>
              <Table.Head className="text-right">Bound by</Table.Head>
              <Table.Head className="text-right">Created</Table.Head>
            </>
          }
        >
          {rows.map((c) => (
            <Table.Row key={c.id}>
              <Table.Cell className="font-medium">
                <AppLink href={`/hyperdrive/${enc(c.id)}`} className={underline}>
                  {c.id}
                </AppLink>
              </Table.Cell>
              <Table.Cell className="font-mono">{c.origin.host}</Table.Cell>
              <Table.Cell className="text-right tabular-nums">{c.origin.port}</Table.Cell>
              <Table.Cell className="font-mono">{c.origin.database}</Table.Cell>
              <Table.Cell>{SCHEMES[c.origin.scheme]?.label ?? c.origin.scheme}</Table.Cell>
              <Table.Cell className="text-right tabular-nums">{bound.get(c.id)?.length ?? 0}</Table.Cell>
              <Table.Cell className="text-right whitespace-nowrap text-kumo-subtle" title={date(c.created_ms)}>
                {ago(c.created_ms)}
              </Table.Cell>
            </Table.Row>
          ))}
        </DataTable>
      )}
      <ConnectDialog open={connecting} onClose={() => setConnecting(false)} />
    </ListPage>
  );
}

/* ---------- One config ---------- */

type Field = "host" | "port" | "database" | "user" | "password";
const FIELDS: Record<Field, string> = { host: "Host", port: "Port", database: "Database name", user: "User", password: "Password" };

/** Changes one field of the origin: a PUT of the whole origin, the stored password kept unless it is the field. */
function EditDialog({ c, field, onClose }: { c: HyperdriveConfig; field: Field | null; onClose: () => void }) {
  const put = usePutHyperdrive();
  const toast = useToast();
  const [value, setValue] = useState("");
  useEffect(() => {
    if (field) setValue(field === "password" ? "" : String(c.origin[field]));
  }, [field, c]);
  if (!field) return null;
  const port = Number(value);
  const valid = field === "port" ? Number.isInteger(port) && port > 0 && port < 65536 : field === "password" ? value.length > 0 : !!value.trim();
  const submit = () => {
    const origin: HyperdriveOrigin = { ...c.origin };
    if (field === "port") origin.port = port;
    else if (field !== "password") origin[field] = value.trim();
    put.mutate(
      { id: c.id, spec: field === "password" ? { origin, password: value } : { origin } },
      {
        onSuccess: () => {
          toast(`${FIELDS[field]} saved; workers reconnect within seconds`);
          onClose();
        },
        onError: (e) => toast(e.message, true),
      },
    );
  };
  return (
    <FormDialog open onClose={onClose} title={`Edit ${FIELDS[field].toLowerCase()}`} action="Save" onSubmit={submit} valid={valid} busy={put.isPending}>
      {field === "password" ? (
        <SensitiveInput label="New password" className="w-full" value={value} onChange={(e) => setValue(e.target.value)} autoComplete="new-password" autoFocus />
      ) : (
        <Input label={FIELDS[field]} type={field === "port" ? "number" : "text"} className="w-full font-mono" value={value} onChange={(e) => setValue(e.target.value)} autoFocus />
      )}
    </FormDialog>
  );
}

const SECTIONS = [
  { id: "connection", label: "Connection Details" },
  { id: "bound-by", label: "Bound by" },
  { id: "general", label: "General" },
  { id: "danger-zone", label: "Danger zone" },
];

export function HyperdriveDetail() {
  const id = useParams({ strict: false }).id as string;
  const cfg = useHyperdrive(id);
  const admin = useAdmin();
  const bound = useBound().get(id) ?? [];
  const del = useDeleteHyperdrive();
  const toast = useToast();
  const navigate = useNavigate();
  const [field, setField] = useState<Field | null>(null);
  const [deleting, setDeleting] = useState(false);

  if (cfg.isLoading) {
    return (
      <Body>
        <Loading lines={8} />
      </Body>
    );
  }
  if (!cfg.data) {
    return (
      <Body>
        <LayerCard>
          <LayerCard.Primary>
            <Empty
              icon={<LightningIcon size={40} className="text-kumo-inactive" />}
              title={`No configuration named ${id}`}
              description={cfg.error?.message ?? "It may have been deleted."}
              contents={
                <LinkButton href="/hyperdrive" variant="secondary">
                  See all configurations
                </LinkButton>
              }
            />
          </LayerCard.Primary>
        </LayerCard>
      </Body>
    );
  }
  const c = cfg.data;
  const edit = (f: Field) => admin && <Button size="sm" variant="secondary" shape="square" icon={PencilSimpleIcon} aria-label={`Edit ${FIELDS[f].toLowerCase()}`} onClick={() => setField(f)} />;

  return (
    <>
      <nav className="sticky top-(--header-height) z-10 flex h-(--header-height) shrink-0 items-center border-b border-kumo-line bg-kumo-canvas px-4">
        <Tabs variant="segmented" value="settings" tabs={[{ value: "settings", label: "Settings" }]} />
      </nav>
      <SettingsLayout sections={admin ? SECTIONS : SECTIONS.filter((s) => s.id !== "danger-zone")}>
        <SettingsSection id="connection" title="Connection Details">
          <SettingRow label="Configuration ID">
            <span className="font-mono">{c.id}</span>
            <Button variant="ghost" size="xs" shape="square" icon={CopyIcon} aria-label="Copy configuration ID" onClick={() => navigator.clipboard.writeText(c.id).then(() => toast("Configuration ID copied"))} />
          </SettingRow>
          <SettingRow label="Database name">
            <span className="font-mono">{c.origin.database}</span>
            {edit("database")}
          </SettingRow>
          <SettingRow label="User">
            <span className="font-mono">{c.origin.user}</span>
            {edit("user")}
          </SettingRow>
          <SettingRow label="Password" description="Sealed; it never comes back. Setting a new one replaces it.">
            <span className="text-kumo-subtle">••••••••</span>
            {edit("password")}
          </SettingRow>
          <SettingRow label="Host">
            <span className="font-mono">{c.origin.host}</span>
            {edit("host")}
          </SettingRow>
          <SettingRow label="Port">
            <span className="tabular-nums">{c.origin.port}</span>
            {edit("port")}
          </SettingRow>
          <SettingRow label="Scheme">
            <Badge variant="secondary">{SCHEMES[c.origin.scheme]?.label ?? c.origin.scheme}</Badge>
          </SettingRow>
        </SettingsSection>

        <SettingsSection id="bound-by" title="Bound by" badge={<Badge variant="secondary">{bound.length}</Badge>}>
          <DataTable
            head={
              <>
                <Table.Head>Worker</Table.Head>
                <Table.Head>Binding</Table.Head>
              </>
            }
          >
            {bound.map((b) => (
              <Table.Row key={b.worker + b.binding}>
                <Table.Cell>
                  <WorkerLinks names={[b.worker]} />
                </Table.Cell>
                <Table.Cell className="font-mono">{b.binding}</Table.Cell>
              </Table.Row>
            ))}
            {!bound.length && <EmptyRow cols={2} icon={emptyIcon(PlugsIcon)} title="No worker binds it" description={`Bind it in wrangler.jsonc: "hyperdrive": [{ "binding": "DB", "id": "${c.id}" }], then deploy again.`} />}
          </DataTable>
        </SettingsSection>

        <SettingsSection id="general" title="General">
          <SettingRow label="Configuration name">
            <span className="font-mono">{c.id}</span>
          </SettingRow>
          <SettingRow label="Created">
            <span title={date(c.created_ms)}>{date(c.created_ms)}</span>
          </SettingRow>
          <SettingRow label="Modified">
            <span title={date(c.modified_ms)}>{ago(c.modified_ms)}</span>
          </SettingRow>
        </SettingsSection>

        {admin && (
          <SettingsSection id="danger-zone" title="Danger zone">
            <SettingRow label="Delete configuration" description="Deletes it and its sealed password. Only a configuration no deployed worker binds can be deleted.">
              <Button variant="destructive" icon={TrashIcon} onClick={() => setDeleting(true)}>
                Delete
              </Button>
            </SettingRow>
          </SettingsSection>
        )}
      </SettingsLayout>
      <EditDialog c={c} field={field} onClose={() => setField(null)} />
      <DeleteResource
        open={deleting}
        onOpenChange={(o) => {
          setDeleting(o);
          if (!o) del.reset();
        }}
        resourceType="Hyperdrive configuration"
        resourceName={c.id}
        isDeleting={del.isPending}
        errorMessage={del.error?.message}
        onDelete={() =>
          del.mutateAsync(c.id).then(
            () => {
              toast(`Deleted ${c.id}`);
              setDeleting(false);
              navigate({ to: "/hyperdrive" });
            },
            () => {},
          )
        }
      />
    </>
  );
}
