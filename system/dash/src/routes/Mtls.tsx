// mTLS certificates (SYS `mtls`): client certificates workers present
// through `mtls_certificates` bindings. Private keys go in and never come
// back.

import { useEffect, useMemo, useState } from "react";
import { CertificateIcon, PlusIcon, TrashIcon } from "@phosphor-icons/react";
import { Badge, Button, Empty, Input, InputArea, LayerCard, Table } from "@cloudflare/kumo";
import type { MtlsCertificate } from "../../shared/types";
import { useAdmin, useBoundBy, useDeleteMtls, useMtls, usePutMtls } from "../api";
import { AsideSection, Confirm, DataTable, FormDialog, Kv, ListPage, Loading, SearchToolbar, Snippet, WorkerLinks, docs, useToast } from "../components/ui";
import { ago } from "../format";

const ID = /^[A-Za-z0-9_-]{1,64}$/;
const PEM = (kind: string) => new RegExp(`-----BEGIN [A-Z ]*${kind}[A-Z ]*-----[\\s\\S]+-----END [A-Z ]*${kind}[A-Z ]*-----`);
const DAY = 86400;
const BINDING = `"mtls_certificates": [
  { "binding": "CERT", "certificate_id": "<name>" }
]`;

function Expires({ c }: { c: MtlsCertificate }) {
  if (c.expires == null) return <span className="text-kumo-subtle">—</span>;
  const left = c.expires - Date.now() / 1000;
  const d = new Date(c.expires * 1000);
  return (
    <span className="inline-flex items-center gap-2 whitespace-nowrap" title={d.toLocaleString()}>
      {d.toLocaleDateString()}
      {left <= 0 ? <Badge variant="error">Expired</Badge> : left < 30 * DAY ? <Badge variant="warning">{Math.ceil(left / DAY)} days left</Badge> : null}
    </span>
  );
}

function UploadDialog({ open, onClose }: { open: boolean; onClose: () => void }) {
  const put = usePutMtls();
  const toast = useToast();
  const [id, setId] = useState("");
  const [certificate, setCertificate] = useState("");
  const [key, setKey] = useState("");
  useEffect(() => {
    if (!open) return;
    setId("");
    setCertificate("");
    setKey("");
  }, [open]);
  const certOk = PEM("CERTIFICATE").test(certificate);
  const keyOk = PEM("KEY").test(key);
  const submit = () =>
    put.mutate(
      { id, certificate, private_key: key },
      {
        onSuccess: () => {
          toast(`Uploaded ${id}`);
          onClose();
        },
        onError: (e) => toast(e.message, true),
      },
    );
  return (
    <FormDialog open={open} onClose={onClose} title="Upload certificate" action="Upload" onSubmit={submit} valid={ID.test(id) && certOk && keyOk} busy={put.isPending} size="xl">
      <Input label="Name" className="w-full font-mono" placeholder="my-client-cert" value={id} onChange={(e) => setId(e.target.value)} description="The certificate_id wrangler.jsonc binds: letters, digits, - and _." autoFocus />
      <InputArea
        label="Certificate"
        className="w-full font-mono text-xs"
        rows={7}
        placeholder="-----BEGIN CERTIFICATE-----"
        value={certificate}
        onValueChange={setCertificate}
        spellCheck={false}
        variant={!certificate || certOk ? "default" : "error"}
        description={!certificate || certOk ? "PEM: the certificate, then any intermediates." : "Not a PEM certificate"}
      />
      <InputArea
        label="Private key"
        className="w-full font-mono text-xs"
        rows={7}
        placeholder="-----BEGIN PRIVATE KEY-----"
        value={key}
        onValueChange={setKey}
        spellCheck={false}
        variant={!key || keyOk ? "default" : "error"}
        description={!key || keyOk ? "PEM. Sealed under the cluster's KMS key; nobody can read it back, this dashboard included." : "Not a PEM private key"}
      />
    </FormDialog>
  );
}

export function MtlsCertificates() {
  const list = useMtls();
  const admin = useAdmin();
  const bound = useBoundBy((m) => (m.mtls_certificates ?? []).map((b) => ({ binding: b.binding, name: b.certificate })));
  const del = useDeleteMtls();
  const toast = useToast();
  const [q, setQ] = useState("");
  const [uploading, setUploading] = useState(false);
  const [removing, setRemoving] = useState<string | null>(null);
  const rows = useMemo(() => {
    const needle = q.trim().toLowerCase();
    return (list.data ?? []).filter((c) => !needle || c.id.toLowerCase().includes(needle) || c.subject.toLowerCase().includes(needle) || c.issuer.toLowerCase().includes(needle)).sort((a, b) => a.id.localeCompare(b.id));
  }, [list.data, q]);
  const now = Date.now() / 1000;
  const upload = admin && (
    <Button variant="primary" icon={PlusIcon} onClick={() => setUploading(true)}>
      Upload certificate
    </Button>
  );

  return (
    <ListPage
      title="mTLS certificates"
      docsHref={docs("bindings.md")}
      description="Client certificates your Workers present to origins that require mutual TLS."
      actions={upload}
      toolbar={<SearchToolbar value={q} onChange={setQ} placeholder="Search certificates" onRefresh={() => list.refetch()} refreshing={list.isFetching} />}
      aside={
        <>
          <AsideSection title="Usage">
            <div>
              <Kv k="Certificates">{list.data?.length ?? "—"}</Kv>
              <Kv k="Expiring within 30 days">{list.data ? list.data.filter((c) => c.expires != null && c.expires > now && c.expires - now < 30 * DAY).length : "—"}</Kv>
              <Kv k="Expired">{list.data ? list.data.filter((c) => c.expires != null && c.expires <= now).length : "—"}</Kv>
            </div>
          </AsideSection>
          <AsideSection title="Bind one">
            <Snippet code={BINDING} />
            <p className="text-base text-kumo-subtle">Then env.CERT.fetch() presents it.</p>
          </AsideSection>
        </>
      }
    >
      {list.isLoading ? (
        <Loading lines={6} />
      ) : list.isError ? (
        <LayerCard>
          <LayerCard.Primary>
            <Empty title="Couldn't list the certificates" description={list.error.message} />
          </LayerCard.Primary>
        </LayerCard>
      ) : !rows.length ? (
        <LayerCard>
          <LayerCard.Primary>
            <Empty
              icon={<CertificateIcon size={40} className="text-kumo-inactive" />}
              title={q ? "No certificate matches" : "No mTLS certificates"}
              description={q ? `Nothing matches “${q}”.` : "Upload a client certificate and its key, then bind it in wrangler.jsonc: mtls_certificates: [{ binding, certificate_id }]."}
              contents={!q && upload}
            />
          </LayerCard.Primary>
        </LayerCard>
      ) : (
        <DataTable
          head={
            <>
              <Table.Head>Name</Table.Head>
              <Table.Head>Subject</Table.Head>
              <Table.Head>Issuer</Table.Head>
              <Table.Head>Expires</Table.Head>
              <Table.Head>Bound by</Table.Head>
              <Table.Head className="text-right">Uploaded</Table.Head>
              {admin && <Table.Head className="w-12" />}
            </>
          }
        >
          {rows.map((c) => (
            <Table.Row key={c.id}>
              <Table.Cell className="font-medium font-mono">{c.id}</Table.Cell>
              <Table.Cell className="max-w-64 truncate" title={c.subject}>
                {c.subject}
              </Table.Cell>
              <Table.Cell className="max-w-64 truncate text-kumo-subtle" title={c.issuer}>
                {c.issuer}
              </Table.Cell>
              <Table.Cell>
                <Expires c={c} />
              </Table.Cell>
              <Table.Cell>
                <WorkerLinks names={[...new Set((bound.get(c.id) ?? []).map((b) => b.worker))]} none="No worker binds it" />
              </Table.Cell>
              <Table.Cell className="text-right whitespace-nowrap text-kumo-subtle" title={new Date(c.created_ms).toLocaleString()}>
                {ago(c.created_ms)}
              </Table.Cell>
              {admin && (
                <Table.Cell className="text-right">
                  <Button size="sm" variant="secondary-destructive" shape="square" icon={TrashIcon} aria-label={`Delete ${c.id}`} onClick={() => setRemoving(c.id)} />
                </Table.Cell>
              )}
            </Table.Row>
          ))}
        </DataTable>
      )}
      <UploadDialog open={uploading} onClose={() => setUploading(false)} />
      <Confirm
        open={!!removing}
        onClose={() => setRemoving(null)}
        title={`Delete ${removing ?? ""}`}
        action="Delete"
        busy={del.isPending}
        onConfirm={() =>
          del.mutate(removing!, {
            onSuccess: () => toast(`Deleted ${removing}`),
            onError: (e) => toast(e.message, true),
            onSettled: () => setRemoving(null),
          })
        }
      >
        Deletes the certificate and its sealed key. Only a certificate no deployed worker binds can be deleted.
      </Confirm>
    </ListPage>
  );
}
