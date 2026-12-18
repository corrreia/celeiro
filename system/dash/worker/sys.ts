// The parts of env.SYS the dashboard uses (crates/celeiro-runtime/src/config/sys.js).

import type { ClusterSettings, Dataset, HyperdriveConfig, HyperdriveSpec, Inventory, Manifest, MtlsCertificate, NodeReport, QueryResult, Updates, Version } from "../shared/types";

export interface Sys {
  workers: {
    list(): Promise<Manifest[]>;
    get(name: string): Promise<Manifest | null>;
    versions(name: string): Promise<Version[]>;
    code(name: string, version: string): Promise<string | null>;
    secrets: {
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
  nodes: {
    list(): Promise<NodeReport[]>;
    forget(node: string): Promise<unknown>;
  };
  updates: {
    get(): Promise<Updates>;
  };
  settings: {
    get(): Promise<ClusterSettings>;
    put(s: ClusterSettings & { otlp_headers?: Record<string, string> }): Promise<ClusterSettings>;
  };
  hyperdrive: {
    list(): Promise<HyperdriveConfig[]>;
    get(id: string): Promise<HyperdriveConfig | null>;
    put(id: string, spec: HyperdriveSpec): Promise<HyperdriveConfig>;
    delete(id: string): Promise<unknown>;
  };
  mtls: {
    list(): Promise<MtlsCertificate[]>;
    put(id: string, spec: { certificate: string; private_key: string }): Promise<MtlsCertificate>;
    delete(id: string): Promise<unknown>;
  };
  analytics: {
    datasets(): Promise<Dataset[]>;
    query(sql: string): Promise<QueryResult>;
  };
  inventory(): Promise<Inventory>;
  whoami(): Promise<{ access: "read" | "admin" }>;
}

export interface Env {
  SYS: Sys;
  DB: D1Database;
}
