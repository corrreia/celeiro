// Containers, after Cloudflare's: each is a Durable Object class of a
// worker with an image, read from the live manifests. Nodes run them on
// their own Docker and pull the image themselves.

import { useMemo, useState } from "react";
import { ShippingContainerIcon } from "@phosphor-icons/react";
import { Empty, Table } from "@cloudflare/kumo";
import { useClusterState } from "../api";
import { AsideSection, DataTable, Kv, ListPage, Loading, SearchToolbar, Snippet, WorkerLinks, docs } from "../components/ui";

const SNIPPET = `"containers": [
  { "class_name": "MyContainer", "image": "registry.example.com/app:1" }
]`;

function Requirements() {
  return (
    <p className="text-base text-kumo-subtle">
      Nodes run containers on their own Docker: each needs <span className="font-mono">CELEIRO_DOCKER_SOCKET</span> set, and pulls the image itself. A Dockerfile is not built; give an image a registry
      serves.
    </p>
  );
}

export function Containers() {
  const state = useClusterState();
  const [q, setQ] = useState("");
  const all = useMemo(() => (state.data?.workers ?? []).flatMap((w) => (w.containers ?? []).map((c) => ({ ...c, worker: w.name }))), [state.data]);
  const rows = useMemo(() => {
    const needle = q.trim().toLowerCase();
    return all.filter((c) => !needle || c.class.toLowerCase().includes(needle) || c.worker.toLowerCase().includes(needle) || c.image.toLowerCase().includes(needle)).sort((a, b) => a.worker.localeCompare(b.worker) || a.class.localeCompare(b.class));
  }, [all, q]);

  return (
    <ListPage
      title="Containers"
      docsHref={docs("bindings.md")}
      description="Enhance your Workers with serverless containers."
      toolbar={<SearchToolbar value={q} onChange={setQ} placeholder="Search containers" onRefresh={() => state.refetch()} refreshing={state.isFetching} />}
      aside={
        <>
          <AsideSection title="Usage">
            <div>
              <Kv k="Containers">{state.data ? all.length : "—"}</Kv>
              <Kv k="Workers with containers">{state.data ? new Set(all.map((c) => c.worker)).size : "—"}</Kv>
            </div>
          </AsideSection>
          <AsideSection title="Nodes">
            <Requirements />
          </AsideSection>
        </>
      }
    >
      {state.isLoading ? (
        <Loading lines={6} />
      ) : !rows.length ? (
        <>
          {q ? (
            <Empty icon={<ShippingContainerIcon size={40} className="text-kumo-inactive" />} title="No container matches" description={`Nothing matches “${q}”.`} />
          ) : (
            <Empty
              icon={<ShippingContainerIcon size={40} className="text-kumo-inactive" />}
              title="You have no Containers"
              description="Create your first Container-enabled Worker from Cloudflare's template. celeiro pulls images, it does not build them: push the image to a registry, name it in wrangler.jsonc, then celeiro deploy."
              commandLine="npm create cloudflare@latest -- --template=cloudflare/templates/containers-template"
              contents={
                <div className="w-full max-w-xl">
                  <Snippet code={SNIPPET} />
                </div>
              }
            />
          )}
        </>
      ) : (
        <DataTable
          head={
            <>
              <Table.Head>Class</Table.Head>
              <Table.Head>Worker</Table.Head>
              <Table.Head>Image</Table.Head>
              <Table.Head className="text-right">Max instances</Table.Head>
            </>
          }
        >
          {rows.map((c) => (
            <Table.Row key={c.worker + "/" + c.class}>
              <Table.Cell className="font-medium font-mono">{c.class}</Table.Cell>
              <Table.Cell>
                <WorkerLinks names={[c.worker]} />
              </Table.Cell>
              <Table.Cell className="max-w-96 truncate font-mono" title={c.image}>
                {c.image}
              </Table.Cell>
              <Table.Cell className="text-right tabular-nums">{c.max_instances ?? <span className="text-kumo-subtle">—</span>}</Table.Cell>
            </Table.Row>
          ))}
        </DataTable>
      )}
    </ListPage>
  );
}
