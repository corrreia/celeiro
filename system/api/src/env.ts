// What the Worker is given: SYS (crates/celeiro-runtime/src/config/sys.js),
// its own D1 database and its secrets.

export interface Manifest {
  name: string;
  version: string;
  hosts: string[];
  main_module: string;
  compatibility_date: string;
  compatibility_flags?: string[];
  modules?: unknown[];
  assets?: unknown;
  labels?: Record<string, string>;
  sys?: "read" | "admin";
  [field: string]: unknown;
}

export interface Version {
  id: string;
  created_ms: number;
  main_module: string;
  live: boolean;
}

export interface HyperdriveConfig {
  id: string;
  origin: Record<string, unknown>;
  created_ms: number;
  modified_ms: number;
}

export interface MtlsCertificate {
  id: string;
  certificate_chain: string;
  subject: string;
  issuer: string;
  expires: number | null;
  created_ms: number;
}

export interface Sys {
  workers: {
    list(): Promise<Manifest[]>;
    get(name: string): Promise<Manifest | null>;
    versions(name: string): Promise<Version[]>;
    code(name: string, version: string): Promise<string | null>;
    deploy(name: string, spec: unknown): Promise<Manifest>;
    secrets: {
      list(name: string): Promise<string[]>;
      put(name: string, key: string, value: string): Promise<unknown>;
      delete(name: string, key: string): Promise<unknown>;
    };
    vars: {
      put(name: string, key: string, value: unknown): Promise<Manifest>;
      delete(name: string, key: string): Promise<Manifest>;
    };
    rollback(name: string, version: string): Promise<unknown>;
    delete(name: string): Promise<unknown>;
  };
  nodes: { list(): Promise<unknown[]>; forget(node: string): Promise<unknown> };
  updates: { get(): Promise<unknown> };
  settings: { get(): Promise<unknown>; put(settings: unknown): Promise<unknown> };
  hyperdrive: {
    list(): Promise<HyperdriveConfig[]>;
    get(id: string): Promise<HyperdriveConfig | null>;
    put(id: string, spec: unknown): Promise<HyperdriveConfig>;
    delete(id: string): Promise<unknown>;
  };
  mtls: {
    list(): Promise<MtlsCertificate[]>;
    put(id: string, spec: { certificate: string; private_key: string }): Promise<MtlsCertificate>;
    delete(id: string): Promise<unknown>;
  };
  analytics: { datasets(): Promise<unknown[]>; query(sql: string): Promise<unknown> };
  inventory(): Promise<unknown>;
  /** SYS's HTTP API as it is: the answer, whatever its status. */
  fetch(path: string, init?: RequestInit): Promise<Response>;
}

export interface Env {
  SYS: Sys;
  DB: D1Database;
  /** Signs sessions. A secret; without it the API answers 503. */
  BETTER_AUTH_SECRET?: string;
  /** SHA-256 (hex) of the token that creates the first admin, while there is no user. A secret. */
  SETUP_TOKEN_SHA256?: string;
  /** Other origins whose pages may call the API with the session cookie (a dashboard that calls the API across origins, not through its Worker), comma-separated. */
  TRUSTED_ORIGINS?: string;
}
