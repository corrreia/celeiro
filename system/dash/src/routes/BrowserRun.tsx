// Browser Run, after Cloudflare's overview: workers' `browser` bindings
// reach headless browsers run by one worker of the cluster (Kitesurf),
// named in the cluster's settings.

import { useEffect, useMemo, useState } from "react";
import { BrowserIcon, PencilSimpleIcon } from "@phosphor-icons/react";
import { Badge, Button, Input, LayerCard, Table } from "@cloudflare/kumo";
import { DEFAULT_BROWSER_WORKER } from "../../shared/types";
import { useAdmin, useClusterState, usePutSettings, useSettings } from "../api";
import { AppLink, AsideSection, DataTable, EmptyRow, emptyIcon, FormDialog, Kv, ListPage, Loading, SettingRow, SettingsSection, Snippet, Status, WorkerLinks, docs, underline, useToast } from "../components/ui";

const KITESURF = "https://github.com/cloudflare/kitesurf";
const BIND = `"browser": { "binding": "BROWSER" }`;
const USE = `import puppeteer from "@cloudflare/puppeteer";

const browser = await puppeteer.launch(env.BROWSER);
const page = await browser.newPage();
await page.goto("https://example.com");
const shot = await page.screenshot();
await browser.close();`;

const NAME = /^[a-z0-9][a-z0-9-]{0,62}$/;

function ChangeDialog({ open, current, onClose }: { open: boolean; current: string; onClose: () => void }) {
  const settings = useSettings();
  const put = usePutSettings();
  const toast = useToast();
  const [worker, setWorker] = useState("");
  useEffect(() => {
    if (open) setWorker(current);
  }, [open, current]);
  const w = worker.trim();
  const submit = () =>
    put.mutate(
      // A put replaces every setting: keep OpenTelemetry as it is.
      { otlp: settings.data?.otlp, browser: w === DEFAULT_BROWSER_WORKER ? undefined : { worker: w } },
      {
        onSuccess: () => {
          toast(`Browser bindings use ${w}; nodes pick it up within 15 seconds`);
          onClose();
        },
        onError: (e) => toast(e.message, true),
      },
    );
  return (
    <FormDialog open={open} onClose={onClose} title="Change the browser Worker" action="Save" onSubmit={submit} valid={NAME.test(w) && !!settings.data} busy={put.isPending}>
      <Input label="Worker" className="w-full font-mono" value={worker} onChange={(e) => setWorker(e.target.value)} description={`A deployed worker that runs Kitesurf. "${DEFAULT_BROWSER_WORKER}" is the default.`} autoFocus />
    </FormDialog>
  );
}

export function BrowserRun() {
  const state = useClusterState();
  const settings = useSettings();
  const admin = useAdmin();
  const [changing, setChanging] = useState(false);
  const worker = settings.data?.browser?.worker ?? DEFAULT_BROWSER_WORKER;
  const deployed = state.data?.workers.some((w) => w.name === worker);
  const users = useMemo(() => (state.data?.workers ?? []).filter((w) => w.browser).map((w) => ({ worker: w.name, binding: w.browser! })), [state.data]);

  return (
    <ListPage
      title="Browser Run"
      docsHref={docs("bindings.md")}
      description="Browser Run lets your Workers control headless browsers, run by the cluster's browser Worker (Kitesurf)."
      aside={
        <>
          <AsideSection title="Usage">
            <div>
              <Kv k="Workers with a browser binding">{state.data ? users.length : "—"}</Kv>
              <Kv k="Browser Worker">{worker}</Kv>
            </div>
          </AsideSection>
          <AsideSection title="Get started">
            <p className="text-base text-kumo-subtle">
              Deploy{" "}
              <a href={KITESURF} target="_blank" rel="noreferrer" className={underline}>
                Kitesurf
              </a>{" "}
              as a worker named <span className="font-mono">{worker}</span>, then bind it in a worker&apos;s wrangler.jsonc and drive it with @cloudflare/puppeteer.
            </p>
          </AsideSection>
        </>
      }
    >
      {!settings.data || !state.data ? (
        <Loading lines={6} />
      ) : (
        <div className="grid gap-10">
          <SettingsSection id="browser-worker" title="Browser Worker">
            <SettingRow label="Worker" description="Runs the headless browsers every browser binding reaches. Set in the cluster's settings.">
              {deployed ? (
                <AppLink href={`/workers/${encodeURIComponent(worker)}`} className={underline}>
                  <Status tone="ok">
                    <span className="font-mono">{worker}</span>
                  </Status>
                </AppLink>
              ) : (
                <Status tone="bad">
                  <span className="font-mono">{worker}</span> is not deployed
                </Status>
              )}
              {!settings.data.browser && <Badge variant="secondary">Default</Badge>}
              {admin && <Button size="sm" variant="secondary" shape="square" icon={PencilSimpleIcon} aria-label="Change the browser Worker" onClick={() => setChanging(true)} />}
            </SettingRow>
          </SettingsSection>

          <SettingsSection id="bindings" title="Workers with a browser binding" badge={<Badge variant="secondary">{users.length}</Badge>}>
            <DataTable
              head={
                <>
                  <Table.Head>Worker</Table.Head>
                  <Table.Head>Binding</Table.Head>
                </>
              }
            >
              {users.map((u) => (
                <Table.Row key={u.worker}>
                  <Table.Cell>
                    <WorkerLinks names={[u.worker]} />
                  </Table.Cell>
                  <Table.Cell className="font-mono">{u.binding}</Table.Cell>
                </Table.Row>
              ))}
              {!users.length && <EmptyRow cols={2} icon={emptyIcon(BrowserIcon)} title="No worker uses Browser Run yet" description={'Add "browser": { "binding": "BROWSER" } to a wrangler.jsonc, then use @cloudflare/puppeteer or @cloudflare/playwright.'} />}
            </DataTable>
          </SettingsSection>

          <SettingsSection id="start" title="Use it from a Worker">
            <LayerCard>
              <LayerCard.Primary className="grid gap-3 text-base">
                <p>
                  1. Deploy{" "}
                  <a href={KITESURF} target="_blank" rel="noreferrer" className={underline}>
                    Kitesurf
                  </a>{" "}
                  as a worker named <span className="font-mono">{worker}</span>.
                </p>
                <p>2. Bind it in the worker&apos;s wrangler.jsonc:</p>
                <Snippet code={BIND} />
                <p>3. Launch browsers with @cloudflare/puppeteer:</p>
                <Snippet code={USE} />
              </LayerCard.Primary>
            </LayerCard>
          </SettingsSection>
        </div>
      )}
      <ChangeDialog open={changing} current={worker} onClose={() => setChanging(false)} />
    </ListPage>
  );
}
