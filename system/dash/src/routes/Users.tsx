// Settings → Users: who can sign in (the API's accounts; Better Auth's admin
// endpoints). An admin does everything; a user reads.

import { useEffect, useState } from "react";
import { KeyIcon, PlusIcon, TrashIcon } from "@phosphor-icons/react";
import { Badge, Button, Input, Radio, Table } from "@cloudflare/kumo";
import type { User } from "../api";
import { useAdmin, useCreateUser, useRemoveUser, useSession, useSetPassword, useSetRole, useUsers } from "../api";
import { Body } from "../components/Layout";
import { Confirm, DataTable, FormDialog, Loading, SettingsLayout, SettingsSection, useToast } from "../components/ui";
import { ago } from "../format";

/** The API's shortest password. */
const MIN = 12;
type Role = "admin" | "user";
const roleOf = (u: User): Role => ((u.role ?? "").split(",").includes("admin") ? "admin" : "user");

function RoleChoice({ value, onChange }: { value: Role; onChange: (r: Role) => void }) {
  return (
    <Radio.Group legend="Role" value={value} onValueChange={(v) => onChange(v as Role)}>
      <Radio.Item label="User: sees everything, changes nothing" value="user" />
      <Radio.Item label="Admin: deploys, deletes, changes settings and users" value="admin" />
    </Radio.Group>
  );
}

function AddDialog({ open, onClose }: { open: boolean; onClose: () => void }) {
  const create = useCreateUser();
  const toast = useToast();
  const [name, setName] = useState("");
  const [email, setEmail] = useState("");
  const [password, setPassword] = useState("");
  const [role, setRole] = useState<Role>("user");
  useEffect(() => {
    if (!open) return;
    setName("");
    setEmail("");
    setPassword("");
    setRole("user");
  }, [open]);
  const submit = () =>
    create.mutate(
      { name: name.trim() || email.split("@")[0], email: email.trim(), password, role },
      {
        onSuccess: () => {
          toast(`Added ${email.trim()}`);
          onClose();
        },
        onError: (e) => toast(e.message, true),
      },
    );
  return (
    <FormDialog open={open} onClose={onClose} title="Add user" action="Add" onSubmit={submit} valid={/^\S+@\S+$/.test(email.trim()) && password.length >= MIN} busy={create.isPending}>
      <Input label="Email" type="email" className="w-full" value={email} onChange={(e) => setEmail(e.target.value)} autoFocus />
      <Input label="Name" className="w-full" value={name} onChange={(e) => setName(e.target.value)} />
      <Input type="password" label="Password" className="w-full" value={password} onChange={(e) => setPassword(e.target.value)} description={`${MIN} characters or more. Give it to them; they can change it once signed in.`} />
      <RoleChoice value={role} onChange={setRole} />
    </FormDialog>
  );
}

function PasswordDialog({ user, onClose }: { user: User | null; onClose: () => void }) {
  const set = useSetPassword();
  const toast = useToast();
  const [password, setPassword] = useState("");
  useEffect(() => setPassword(""), [user]);
  return (
    <FormDialog
      open={!!user}
      onClose={onClose}
      title={`New password for ${user?.email ?? ""}`}
      action="Set password"
      valid={password.length >= MIN}
      busy={set.isPending}
      onSubmit={() => set.mutate({ userId: user!.id, newPassword: password }, { onSuccess: () => (toast("Password set"), onClose()), onError: (e) => toast(e.message, true) })}
    >
      <Input type="password" label="Password" className="w-full" value={password} onChange={(e) => setPassword(e.target.value)} description={`${MIN} characters or more.`} />
    </FormDialog>
  );
}

function RoleDialog({ user, onClose }: { user: User | null; onClose: () => void }) {
  const set = useSetRole();
  const toast = useToast();
  const [role, setRole] = useState<Role>("user");
  useEffect(() => void (user && setRole(roleOf(user))), [user]);
  return (
    <FormDialog
      open={!!user}
      onClose={onClose}
      title={`Role of ${user?.email ?? ""}`}
      action="Save"
      busy={set.isPending}
      onSubmit={() => set.mutate({ userId: user!.id, role }, { onSuccess: () => (toast("Role changed"), onClose()), onError: (e) => toast(e.message, true) })}
    >
      <RoleChoice value={role} onChange={setRole} />
    </FormDialog>
  );
}

export function Users() {
  const admin = useAdmin();
  const me = useSession().data;
  const users = useUsers();
  const remove = useRemoveUser();
  const toast = useToast();
  const [adding, setAdding] = useState(false);
  const [removing, setRemoving] = useState<User | null>(null);
  const [password, setPassword] = useState<User | null>(null);
  const [role, setRole] = useState<User | null>(null);
  if (!admin) {
    return (
      <Body>
        <p className="text-kumo-subtle">Only admins see who can sign in.</p>
      </Body>
    );
  }
  const rows = [...(users.data ?? [])].sort((a, b) => a.email.localeCompare(b.email));
  const admins = rows.filter((u) => roleOf(u) === "admin").length;
  return (
    <SettingsLayout sections={[{ id: "users", label: "Users" }]}>
      <SettingsSection
        id="users"
        title="Users"
        badge={users.data && <Badge variant="secondary">{rows.length}</Badge>}
        action={
          <Button variant="primary" icon={PlusIcon} onClick={() => setAdding(true)}>
            Add user
          </Button>
        }
      >
        {users.isLoading ? (
          <Loading lines={3} />
        ) : users.isError ? (
          <p className="text-kumo-danger">{users.error.message}</p>
        ) : (
          <DataTable
            head={
              <>
                <Table.Head>Email</Table.Head>
                <Table.Head>Name</Table.Head>
                <Table.Head>Role</Table.Head>
                <Table.Head className="text-right">Added</Table.Head>
                <Table.Head className="w-24" />
              </>
            }
          >
            {rows.map((u) => {
              const self = u.id === me?.id;
              // The cluster keeps an admin: the last one stays one.
              const last = roleOf(u) === "admin" && admins === 1;
              return (
                <Table.Row key={u.id}>
                  <Table.Cell className="font-medium">
                    {u.email} {self && <span className="font-normal text-kumo-subtle">(you)</span>}
                  </Table.Cell>
                  <Table.Cell>{u.name}</Table.Cell>
                  <Table.Cell>
                    <button type="button" className="cursor-pointer disabled:cursor-default" disabled={self || last} onClick={() => setRole(u)} title={self || last ? undefined : "Change role"}>
                      <Badge variant={roleOf(u) === "admin" ? "primary" : "secondary"}>{roleOf(u) === "admin" ? "Admin" : "User"}</Badge>
                    </button>
                  </Table.Cell>
                  <Table.Cell className="text-right whitespace-nowrap text-kumo-subtle" title={new Date(u.createdAt).toLocaleString()}>
                    {ago(Date.parse(u.createdAt))}
                  </Table.Cell>
                  <Table.Cell>
                    <span className="flex justify-end gap-1">
                      {!self && <Button size="sm" variant="secondary" shape="square" icon={KeyIcon} aria-label={`Set a password for ${u.email}`} onClick={() => setPassword(u)} />}
                      {!self && !last && <Button size="sm" variant="secondary-destructive" shape="square" icon={TrashIcon} aria-label={`Remove ${u.email}`} onClick={() => setRemoving(u)} />}
                    </span>
                  </Table.Cell>
                </Table.Row>
              );
            })}
          </DataTable>
        )}
        <p className="text-sm text-kumo-subtle">
          The CLI signs in as one of them (<code className="font-mono">celeiro login</code>) and holds an API token of theirs.
        </p>
      </SettingsSection>
      <AddDialog open={adding} onClose={() => setAdding(false)} />
      <PasswordDialog user={password} onClose={() => setPassword(null)} />
      <RoleDialog user={role} onClose={() => setRole(null)} />
      <Confirm
        open={!!removing}
        onClose={() => setRemoving(null)}
        title={`Remove ${removing?.email ?? ""}`}
        action="Remove"
        busy={remove.isPending}
        onConfirm={() =>
          remove.mutate(removing!.id, {
            onSuccess: () => toast(`Removed ${removing!.email}`),
            onError: (e) => toast(e.message, true),
            onSettled: () => setRemoving(null),
          })
        }
      >
        They can no longer sign in, and their sessions end.
      </Confirm>
    </SettingsLayout>
  );
}
