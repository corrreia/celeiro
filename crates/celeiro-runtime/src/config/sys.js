// celeiro:sys — the module behind `env.SYS`. workerd instantiates it as a
// wrapped binding around a service binding to celeiro's SYS socket; a worker
// only gets it when its manifest has a `sys` grant, and a read grant is wired
// to a socket that refuses writes.

class SysError extends Error {
  constructor(status, message) {
    super(message);
    this.name = "SysError";
    this.status = status;
  }
}

class Sys {
  #api;

  constructor(api, analytics) {
    this.#api = api;
    const call = this.#call.bind(this);
    const w = (name) => `/workers/${encodeURIComponent(name)}`;
    this.workers = Object.freeze({
      /** Deployed workers (their live manifests). */
      list: () => call("GET", "/workers"),
      /** A worker's live manifest, or null. */
      get: (name) => call("GET", w(name), undefined, true),
      /** Stored versions, newest first: [{ id, created_ms, main_module, live }]. */
      versions: (name) => call("GET", `${w(name)}/versions`),
      /** Source of a version, as a string. */
      code: (name, version) => call("GET", `${w(name)}/versions/${encodeURIComponent(version)}/code`, undefined, true, "text"),
      /**
       * Upload and activate a new version: { code, config, hosts?, main_module?, labels?, create? },
       * where config is the worker's wrangler.jsonc as an object (compatibility_date, bindings, vars).
       * Admin.
       */
      deploy: (name, spec) => call("PUT", w(name), spec),
      /** A worker's secrets: names only, values are never returned. */
      secrets: Object.freeze({
        list: (name) => call("GET", `${w(name)}/secrets`),
        /** Set a secret. Admin. */
        put: (name, key, value) => call("PUT", `${w(name)}/secrets/${encodeURIComponent(key)}`, { value }),
        /** Delete a secret. Admin. */
        delete: (name, key) => call("DELETE", `${w(name)}/secrets/${encodeURIComponent(key)}`),
      }),
      /**
       * A worker's vars, outside a deploy. Vars are part of a version, so each
       * change deploys a new version, the live one with that var changed, as
       * Cloudflare's dashboard does. A string is a text var, anything else
       * JSON. Returns the new live manifest. Admin.
       */
      vars: Object.freeze({
        put: (name, key, value) => call("PUT", `${w(name)}/vars/${encodeURIComponent(key)}`, { value }),
        delete: (name, key) => call("DELETE", `${w(name)}/vars/${encodeURIComponent(key)}`),
      }),
      /** Make a stored version live again. Admin. */
      rollback: (name, version) => call("POST", `${w(name)}/rollback`, { version }),
      /** Stop serving a worker everywhere (its versions stay stored). Admin. */
      delete: (name) => call("DELETE", w(name)),
    });
    this.nodes = Object.freeze({
      /** Every node's last heartbeat: [{ node, stale, age_ms, started_ms, generation, workers: { name: stats } … }]. */
      list: () => call("GET", "/nodes"),
      /** Forget a node's heartbeat (e.g. a decommissioned node). Admin. */
      forget: (node) => call("DELETE", `/nodes/${encodeURIComponent(node)}`),
    });
    this.hyperdrive = Object.freeze({
      /** Hyperdrive configs: [{ id, origin: { scheme, host, port, database, user }, created_ms, modified_ms }]; passwords are never returned. */
      list: () => call("GET", "/hyperdrive"),
      get: (id) => call("GET", `/hyperdrive/${encodeURIComponent(id)}`, undefined, true),
      /**
       * Create or change a config: { connection_string } (postgres://user:password@host:port/db,
       * or mysql://), or { origin, password? } where a missing password keeps the stored one. Admin.
       */
      put: (id, spec) => call("PUT", `/hyperdrive/${encodeURIComponent(id)}`, spec),
      /** Delete a config no worker binds. Admin. */
      delete: (id) => call("DELETE", `/hyperdrive/${encodeURIComponent(id)}`),
    });
    this.mtls = Object.freeze({
      /** mTLS certificates: [{ id, certificate_chain, subject, issuer, expires, created_ms }]; keys are never returned. */
      list: () => call("GET", "/mtls"),
      /** Upload a certificate: { certificate, private_key }, both PEM. Admin. */
      put: (id, spec) => call("PUT", `/mtls/${encodeURIComponent(id)}`, spec),
      /** Delete a certificate no worker binds. Admin. */
      delete: (id) => call("DELETE", `/mtls/${encodeURIComponent(id)}`),
    });
    this.analytics = Object.freeze({
      /** Analytics Engine datasets: [{ name, count, first, last }]. */
      datasets: () => analytics.datasets(),
      /** SQL over one dataset, in SQLite's dialect: { meta, data, rows, rows_read }. */
      query: (sql) => analytics.query(sql),
    });
    this.updates = Object.freeze({
      /**
       * The versions the cluster runs: { settings: { workerd: { mode, version? },
       * celeiro: { mode, version? }, mirror? }, workerd, celeiro }, each of the
       * last two { version, since_ms, from?, latest?, binaries, failed } or null.
       */
      get: () => call("GET", "/updates"),
    });
    this.settings = Object.freeze({
      /** The cluster's settings, e.g. { otlp: { endpoint, traces, logs, metrics, metrics_interval_s, headers } }; header values are never returned. */
      get: () => call("GET", "/settings"),
      /**
       * Replace the settings. `otlp_headers` ({ name: value }) replaces the
       * OTLP headers, sealed; without it they are kept. Admin.
       */
      put: (settings) => call("PUT", "/settings", settings),
    });
    Object.freeze(this);
  }

  /**
   * Raw access to the SYS HTTP API, like a service binding's fetch(). Takes a
   * path ("/nodes"), a URL or a Request; the host is ignored. Returns the
   * Response as is (no JSON parsing, no throwing on errors). Same
   * permissions as the methods: a read grant gets 403 on writes.
   */
  fetch(input, init) {
    const req = new Request(typeof input === "string" && input.startsWith("/") ? `http://sys${input}` : input, init);
    const url = new URL(req.url);
    return this.#api.fetch(new Request(`http://sys${url.pathname}${url.search}`, req));
  }

  /**
   * What the cluster stores: bytes and objects per area, D1 database, KV
   * namespace, queue, R2 bucket and Durable Object class, from one listing
   * of the bucket (cached 60 s on each node).
   */
  inventory() {
    return this.#call("GET", "/inventory");
  }

  /** Who this binding is: { access: "read" | "admin" }. */
  whoami() {
    return this.#call("GET", "/whoami");
  }

  async #call(method, path, body, nullOn404 = false, as = "json") {
    const init = { method };
    if (body !== undefined) {
      init.headers = { "content-type": "application/json" };
      init.body = JSON.stringify(body);
    }
    const res = await this.#api.fetch(`http://sys${path}`, init);
    if (res.status === 404 && nullOn404) return null;
    if (!res.ok) {
      let msg = `${res.status}`;
      try {
        msg = (await res.json()).error ?? msg;
      } catch {}
      throw new SysError(res.status, `SYS ${method} ${path}: ${msg}`);
    }
    return as === "text" ? res.text() : res.json();
  }
}

export default function (env) {
  return new Sys(env.api, env.analytics);
}
