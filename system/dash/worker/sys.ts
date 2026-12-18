// What the dashboard's Worker is bound to. Of env.SYS
// (crates/celeiro-runtime/src/config/sys.js) it reads the nodes' heartbeats,
// once a minute, for the request history; a `read` grant is enough.

import type { NodeReport } from "../shared/types";

export interface Sys {
  nodes: { list(): Promise<NodeReport[]> };
}

export interface Env {
  SYS: Sys;
  DB: D1Database;
  /** The API Worker (system/api). */
  API: Fetcher;
}
