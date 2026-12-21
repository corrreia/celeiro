//! The system workers celeiro installs and keeps up to date: the API and the
//! dashboard, built into each celeiro release (`celeiro-api.tar.gz`,
//! `celeiro-dash.tar.gz`), and the browser worker, Kitesurf, from its image
//! on ghcr.io.
//!
//! `celeirod system install` deploys one and writes its record,
//! `cluster/system/<role>.json`: celeirod updates only what has one. Then the
//! first node (by name) moves it on: the API and the dashboard once every
//! node runs a new celeiro, as they may need the new nodes; Kitesurf when it
//! tags a release. A version workerd refuses on any node is rolled back and
//! never taken again. Each keeps its last versions only: Kitesurf's are 130 MB.
//!
//! A node told the hosts (`CELEIRO_API_HOST`, `CELEIRO_DASH_HOST`) installs
//! the API and the dashboard itself, once: how a cluster made by
//! deploy/terraform gets them with nobody logging in to a node.
//!
//! The rest of the worker is the admin's: its hosts, labels, secrets and the
//! values of its vars are kept across updates.

use std::collections::BTreeMap;
use std::io::Read;
use std::time::Duration;

use anyhow::{Context, Result, bail};
use bytes::Bytes;
use celeiro_runtime::updates::{Install, Releases, agree_on_sha, now_ms, peers, place, sha256_hex};
use celeiro_storage::{
    Assets, CeleiroVersion, DeployMode, Module, ModuleKind, Store, SysAccess, SystemMode, Upload, WorkerManifest, system_key,
};
pub use celeiro_storage::SYSTEM_LABEL;
use serde::Deserialize;

use crate::upgrade::REPO;

const VERSION: &str = env!("CARGO_PKG_VERSION");
/// The release asset holding the dashboard, built.
pub const DASH_ASSET: &str = "celeiro-dash.tar.gz";
/// The release asset holding the API worker, built.
pub const API_ASSET: &str = "celeiro-api.tar.gz";
/// The dashboard's binding to the API worker (system/dash/wrangler.jsonc).
const API_BINDING: &str = "API";
/// The API worker's secrets (system/api/src/env.ts).
const AUTH_SECRET: &str = "BETTER_AUTH_SECRET";
const SETUP_SECRET: &str = "SETUP_TOKEN_SHA256";
const KITESURF: &str = "cloudflare/kitesurf";
const REGISTRY: &str = "https://ghcr.io";
/// Versions kept of each system worker, besides the live one.
const KEEP: usize = 3;
/// How long nodes get to load a new version before it counts as taken.
const SETTLE: Duration = Duration::from_secs(90);

/// What a deploy uploads: the manifest and its files.
pub struct Package {
    pub manifest: WorkerManifest,
    pub upload: Upload,
}

impl Package {
    /// As a .tar.gz: `package.json`, `main/<main module>`,
    /// `modules/<name>` and `assets/<path>`.
    pub fn pack(&self) -> Result<Vec<u8>> {
        let gz = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
        let mut tar = tar::Builder::new(gz);
        let mut add = |path: &str, data: &[u8]| -> Result<()> {
            let mut h = tar::Header::new_gnu();
            h.set_size(data.len() as u64);
            h.set_mode(0o644);
            h.set_cksum();
            tar.append_data(&mut h, path, data)?;
            Ok(())
        };
        add("package.json", &serde_json::to_vec_pretty(&self.manifest)?)?;
        if !self.manifest.main_module.is_empty() {
            add(&format!("main/{}", self.manifest.main_module), &self.upload.code)?;
        }
        for (n, b) in &self.upload.modules {
            add(&format!("modules/{n}"), b)?;
        }
        for (p, b) in &self.upload.assets {
            add(&format!("assets/{p}"), b)?;
        }
        Ok(tar.into_inner()?.finish()?)
    }

    pub fn unpack(tgz: &[u8]) -> Result<Self> {
        let mut files = BTreeMap::new();
        let mut tar = tar::Archive::new(flate2::read::GzDecoder::new(tgz));
        for entry in tar.entries()? {
            let mut e = entry?;
            if !e.header().entry_type().is_file() {
                continue;
            }
            let path = e.path()?.to_string_lossy().into_owned();
            let mut b = Vec::new();
            e.read_to_end(&mut b)?;
            files.insert(path, b);
        }
        let manifest: WorkerManifest = serde_json::from_slice(files.get("package.json").context("no package.json in the package")?)?;
        let take = |prefix: &str| -> Vec<(String, Bytes)> {
            files.iter().filter_map(|(p, b)| Some((p.strip_prefix(prefix)?.to_string(), Bytes::from(b.clone())))).collect()
        };
        let code = match manifest.main_module.as_str() {
            "" => Bytes::new(),
            m => Bytes::from(files.get(&format!("main/{m}")).with_context(|| format!("no main module {m} in the package"))?.clone()),
        };
        let upload = Upload { code, modules: take("modules/"), assets: take("assets/") };
        Ok(Self { manifest, upload })
    }
}

/* ---------- Kitesurf, from its image ---------- */

/// ghcr.io, anonymously, as `docker pull` does for a public image.
struct Registry {
    client: reqwest::Client,
    token: String,
}

impl Registry {
    async fn new() -> Result<Self> {
        let client = reqwest::Client::builder().user_agent(concat!("celeiro/", env!("CARGO_PKG_VERSION"))).timeout(Duration::from_secs(600)).build()?;
        #[derive(Deserialize)]
        struct Token {
            token: String,
        }
        let url = format!("{REGISTRY}/token?scope=repository:{KITESURF}:pull");
        let t: Token = client.get(&url).send().await?.error_for_status().with_context(|| format!("GET {url}"))?.json().await?;
        Ok(Self { client, token: t.token })
    }

    async fn get(&self, path: &str, accept: &str) -> Result<Vec<u8>> {
        let url = format!("{REGISTRY}/v2/{KITESURF}/{path}");
        let r = self.client.get(&url).bearer_auth(&self.token).header(reqwest::header::ACCEPT, accept).send().await.with_context(|| format!("GET {url}"))?;
        Ok(r.error_for_status().with_context(|| format!("GET {url}"))?.bytes().await?.to_vec())
    }

    /// The newest release tag (`2026.12.7`).
    async fn latest(&self) -> Result<String> {
        #[derive(Deserialize)]
        struct Tags {
            tags: Vec<String>,
        }
        let t: Tags = serde_json::from_slice(&self.get("tags/list?n=10000", "application/json").await?)?;
        t.tags.into_iter().filter_map(|t| Some((CeleiroVersion::parse(&t)?, t))).max().map(|(_, t)| t).context("Kitesurf has no release tags")
    }

    /// The files under `/opt/kitesurf` in the image of `tag`.
    async fn files(&self, tag: &str) -> Result<BTreeMap<String, Vec<u8>>> {
        #[derive(Deserialize)]
        struct Index {
            manifests: Vec<Entry>,
        }
        #[derive(Deserialize)]
        struct Entry {
            digest: String,
            platform: Option<Platform>,
        }
        #[derive(Deserialize)]
        struct Platform {
            architecture: String,
        }
        #[derive(Deserialize)]
        struct Image {
            layers: Vec<Layer>,
        }
        #[derive(Deserialize)]
        struct Layer {
            digest: String,
        }
        let index: Index = serde_json::from_slice(&self.get(&format!("manifests/{tag}"), "application/vnd.oci.image.index.v1+json").await?)?;
        // The worker is JavaScript and WebAssembly: any architecture's will do.
        let digest = &index.manifests.iter().find(|m| m.platform.as_ref().is_some_and(|p| p.architecture == "amd64")).context("no linux/amd64 image")?.digest;
        let image: Image = serde_json::from_slice(&self.get(&format!("manifests/{digest}"), "application/vnd.oci.image.manifest.v1+json").await?)?;
        let mut files = BTreeMap::new();
        for layer in image.layers {
            let blob = self.get(&format!("blobs/{}", layer.digest), "*/*").await?;
            if sha256_hex(&blob) != layer.digest.trim_start_matches("sha256:") {
                bail!("layer {} does not match its digest", layer.digest);
            }
            let mut tar = tar::Archive::new(flate2::read::GzDecoder::new(&blob[..]));
            for entry in tar.entries()? {
                let mut e = entry?;
                let path = e.path()?.to_string_lossy().into_owned();
                let Some(rest) = path.trim_start_matches("./").strip_prefix("opt/kitesurf/") else { continue };
                if e.header().entry_type().is_file() {
                    let mut b = Vec::new();
                    e.read_to_end(&mut b)?;
                    files.insert(rest.to_string(), b);
                }
            }
        }
        Ok(files)
    }
}

/// Kitesurf's image as a worker: its `config.capnp` (generated by Kitesurf's
/// `scripts/workerd-config.mjs`) says the modules, bindings and assets, and
/// `env.sh` the vars' defaults. Anything else in it is refused: a change
/// celeiro must learn first (docs/scope.md, couplings).
pub fn kitesurf_package(files: &BTreeMap<String, Vec<u8>>, tag: &str) -> Result<Package> {
    let capnp = std::str::from_utf8(files.get("config.capnp").context("no config.capnp in the image")?)?;
    let env = std::str::from_utf8(files.get("env.sh").map(Vec::as_slice).unwrap_or_default())?;
    let quoted = |line: &str, key: &str| -> Option<String> {
        let rest = line.split_once(&format!("{key} = \""))?.1;
        Some(rest[..rest.find('"')?].to_string())
    };
    let mut m = WorkerManifest { name: "kitesurf".into(), ..Default::default() };
    let mut code = None;
    let mut modules = Vec::new();
    let mut assets_config = None;
    let mut public = None;
    for line in capnp.lines().map(str::trim) {
        if let Some(d) = quoted(line, "compatibilityDate") {
            m.compatibility_date = d;
        } else if let Some(flags) = line.strip_prefix("compatibilityFlags = [") {
            m.compatibility_flags = flags.split('"').skip(1).step_by(2).map(String::from).collect();
        } else if let Some(p) = quoted(line, "path") {
            public = Some(p.trim_start_matches("/opt/kitesurf/").to_string());
        } else if let Some(c) = line.strip_prefix("config = ") {
            let json: String = serde_json::from_str(c.trim_end_matches(','))?;
            assets_config = Some(serde_json::from_str::<serde_json::Value>(&json)?);
        } else if line.starts_with("(name = ") && line.contains(" = embed ") {
            let name = quoted(line, "name").context("module without a name")?;
            let file = line.split("embed \"").nth(1).and_then(|r| r.split('"').next()).context("module without a file")?;
            let bytes = files.get(file).with_context(|| format!("module {file} is not in the image"))?.clone();
            let kind = match line.split(", ").nth(1).and_then(|k| k.split(" =").next()) {
                Some("esModule") if code.is_none() => {
                    m.main_module = name;
                    code = Some(bytes);
                    continue;
                }
                Some("esModule") => ModuleKind::EsModule,
                Some("text") => ModuleKind::Text,
                Some("data") => ModuleKind::Data,
                Some("wasm") => ModuleKind::Wasm,
                Some("json") => ModuleKind::Json,
                k => bail!("module {name}: a kind celeiro does not know ({k:?})"),
            };
            m.modules.push(Module { name: name.clone(), kind });
            modules.push((name, Bytes::from(bytes)));
        } else if line.starts_with("(name = ") && line.contains("fromEnvironment") {
            let name = quoted(line, "name").context("binding without a name")?;
            let value = match name.as_str() {
                "KITESURF_VERSION" => tag.to_string(),
                _ => env_default(env, &name).unwrap_or_default(),
            };
            m.vars.insert(name, serde_json::Value::String(value));
        } else if line.starts_with("(name = ") && line.contains("workerLoader") {
            m.worker_loaders.push(celeiro_storage::WorkerLoaderBinding { binding: quoted(line, "name").context("binding without a name")? });
        } else if line.starts_with("(name = ") && line.contains("entrypoint = \"AssetWorker\"") {
            let binding = quoted(line, "name");
            m.assets.get_or_insert(Assets { binding: None, config: serde_json::Value::Null, files: 0 }).binding = binding;
        } else if line.starts_with("(name = \"") && !["(name = \"assets\"", "(name = \"kitesurf\"", "(name = \"internet\""].iter().any(|k| line.starts_with(k)) {
            bail!("Kitesurf's config has something celeiro does not know: {line}");
        }
    }
    let code = code.context("no main module in Kitesurf's config")?;
    let public = public.context("no assets in Kitesurf's config")?;
    let assets: Vec<(String, Bytes)> = files
        .iter()
        .filter_map(|(p, b)| Some((p.strip_prefix(&format!("{public}/"))?.to_string(), Bytes::from(b.clone()))))
        .filter(|(p, _)| !p.starts_with('.') && p != "_headers" && p != "_redirects")
        .collect();
    let a = m.assets.get_or_insert(Assets { binding: None, config: serde_json::Value::Null, files: 0 });
    a.config = assets_config.context("no assets config in Kitesurf's config")?;
    a.files = assets.len();
    if m.compatibility_date.is_empty() {
        bail!("no compatibility date in Kitesurf's config");
    }
    Ok(Package { manifest: m, upload: Upload { code: code.into(), modules, assets } })
}

/// `X='value'` in Kitesurf's env.sh.
fn env_default(env: &str, name: &str) -> Option<String> {
    let rest = env.split(&format!("|| {name}='")).nth(1)?;
    Some(rest[..rest.find('\'')?].to_string())
}

/* ---------- installing ---------- */

/// What `celeirod system install` names.
#[derive(Clone, Copy, PartialEq, Eq, Debug, clap::ValueEnum)]
pub enum Role {
    Api,
    Dashboard,
    Browser,
}

/// Every role, in the order they are installed and updated: the dashboard calls the API.
const ROLES: [Role; 3] = [Role::Api, Role::Dashboard, Role::Browser];

impl Role {
    pub fn as_str(self) -> &'static str {
        match self {
            Role::Api => celeiro_storage::API_ROLE,
            Role::Dashboard => "dashboard",
            Role::Browser => "browser",
        }
    }

    /// The release asset of a worker that comes with celeiro.
    fn asset(self) -> Option<&'static str> {
        match self {
            Role::Api => Some(API_ASSET),
            Role::Dashboard => Some(DASH_ASSET),
            Role::Browser => None,
        }
    }
}

/// The package of `role` at `version` (a celeiro version for the dashboard,
/// a Kitesurf tag for the browser worker), with its SHA-256.
async fn fetch(store: &Store, role: Role, version: &str) -> Result<(Package, String)> {
    let mirror = store.cluster_settings().await?.updates.and_then(|u| u.mirror);
    match role.asset() {
        Some(asset) => {
            let releases = Releases::new(mirror.as_deref())?;
            let tgz = releases.download(REPO, version, asset).await?;
            let sums = releases.download(REPO, version, &format!("{asset}.sha256")).await?;
            let sha = sha256_hex(&tgz);
            let want = String::from_utf8_lossy(&sums).split_whitespace().next().unwrap_or_default().to_string();
            if sha != want {
                bail!("{asset} of {version}: SHA-256 {sha}, the release says {want}");
            }
            Ok((Package::unpack(&tgz)?, sha))
        }
        None => {
            let files = Registry::new().await?.files(version).await?;
            let mut all = Vec::new();
            for (p, b) in &files {
                all.extend_from_slice(p.as_bytes());
                all.extend_from_slice(b);
            }
            Ok((kitesurf_package(&files, version)?, sha256_hex(&all)))
        }
    }
}

/// The worker celeiro installed as the API, if it did.
async fn api_worker(store: &Store) -> Result<Option<String>> {
    Ok(store.update_target(&system_key(Role::Api.as_str())).await?.and_then(|t| t.worker))
}

/// Deploys `pkg` as `name`, keeping what the admin set on the live worker.
/// Returns the version deployed.
async fn deploy(store: &Store, role: Role, name: &str, pkg: Package, hosts: &[String]) -> Result<String> {
    let Package { mut manifest, upload } = pkg;
    manifest.name = name.to_string();
    manifest.version = uuid::Uuid::now_v7().to_string();
    if let Some(live) = store.get_worker(name).await? {
        manifest.hosts = live.hosts;
        manifest.sys = live.sys;
        manifest.labels = live.labels;
        // The admin's values win, but for the version Kitesurf reports;
        // vars the new version dropped go.
        for (k, v) in live.vars {
            if k == "KITESURF_VERSION" {
                continue;
            }
            if let Some(slot) = manifest.vars.get_mut(&k) {
                *slot = v;
            }
        }
    }
    // What each needs, whatever it had: the API acts on the cluster for the
    // people it signs in; the dashboard only reads the nodes' heartbeats.
    manifest.sys = match role {
        Role::Api => Some(SysAccess::Admin),
        Role::Dashboard => Some(SysAccess::Read),
        Role::Browser => manifest.sys,
    };
    if role == Role::Dashboard {
        let api = api_worker(store).await?.context("the dashboard needs the API: `celeirod system install api` first")?;
        for s in manifest.services.iter_mut().filter(|s| s.binding == API_BINDING) {
            s.service = api.clone();
        }
    }
    for h in hosts {
        if !manifest.hosts.contains(h) {
            manifest.hosts.push(h.clone());
        }
    }
    manifest.labels.insert(SYSTEM_LABEL.into(), role.as_str().into());
    let m = store.deploy_upload(&manifest, upload, DeployMode::Upsert).await?;
    Ok(m.version)
}

/// `celeirod system install`: deploys `role` and has celeiro keep it up to date.
/// `setup_token_sha256` (the API's) is the hash of the token that makes the first admin.
pub async fn install(store: &Store, role: Role, name: Option<String>, hosts: &[String], version: Option<String>, package: Option<std::path::PathBuf>, setup_token_sha256: Option<String>) -> Result<()> {
    let key = system_key(role.as_str());
    if let Some(h) = &setup_token_sha256 {
        if role != Role::Api {
            bail!("--setup-token-sha256 is the API's");
        }
        if h.len() != 64 || !h.bytes().all(|b| b.is_ascii_hexdigit()) {
            bail!("--setup-token-sha256: expected the SHA-256 of the token, 64 hex digits");
        }
    }
    let name = match name {
        Some(n) => n,
        // Where it is installed already, or its usual name.
        None => match (store.update_target(&key).await?.and_then(|t| t.worker), role) {
            (Some(n), _) => n,
            (None, Role::Api) => "api".into(),
            (None, Role::Dashboard) => "dash".into(),
            (None, Role::Browser) => store_browser_default(),
        },
    };
    let (pkg, version, sha) = match (package, role.asset()) {
        (Some(p), _) => {
            let tgz = std::fs::read(&p).with_context(|| format!("reading {}", p.display()))?;
            let pkg = Package::unpack(&tgz)?;
            // A package built here: the version this celeiro is.
            (pkg, version.unwrap_or_else(|| VERSION.into()), sha256_hex(&tgz))
        }
        (None, Some(_)) => {
            let v = version.unwrap_or_else(|| VERSION.into());
            let (pkg, sha) = fetch(store, role, &v).await?;
            (pkg, v, sha)
        }
        (None, None) => {
            let v = match version {
                Some(v) => v,
                None => Registry::new().await?.latest().await?,
            };
            let (pkg, sha) = fetch(store, role, &v).await?;
            (pkg, v, sha)
        }
    };
    if role == Role::Browser && name != store_browser(store).await? {
        eprintln!("warning: browser bindings use {}; `celeirod settings browser {name}` points them here", store_browser(store).await?);
    }
    let deployed = deploy(store, role, &name, pkg, hosts).await?;
    if role == Role::Api {
        let has = store.get_worker(&name).await?.map(|m| m.secrets.iter().flat_map(|r| r.names.clone()).collect::<Vec<_>>()).unwrap_or_default();
        // The key its sessions are signed with: made once, known to nobody.
        if !has.iter().any(|n| n == AUTH_SECRET) {
            store.set_secret(&name, AUTH_SECRET, Some(&random_hex(32)?)).await.context("giving the API its session key (nodes need CELEIRO_KMS to hold secrets)")?;
        }
        if let Some(h) = &setup_token_sha256 {
            store.set_secret(&name, SETUP_SECRET, Some(&h.to_ascii_lowercase())).await?;
        }
    }
    store
        .change_update_target(&key, |t| {
            t.from = Some(t.version.clone()).filter(|v| !v.is_empty() && *v != version);
            t.version = version.clone();
            t.since_ms = now_ms();
            t.worker = Some(name.clone());
            t.binaries = BTreeMap::from([("package".into(), sha.clone())]);
            t.failed.retain(|f| f.version != version);
            true
        })
        .await?;
    let pruned = store.prune_versions(&name, KEEP).await?;
    println!("deployed {name} ({} {version}) version {deployed}; celeiro keeps it up to date{}", source(role), if pruned > 0 { format!(", {pruned} old versions deleted") } else { String::new() });
    Ok(())
}

/// `bytes` random bytes, in hex.
fn random_hex(bytes: usize) -> Result<String> {
    let mut b = vec![0u8; bytes];
    std::fs::File::open("/dev/urandom").and_then(|mut f| f.read_exact(&mut b)).context("reading /dev/urandom")?;
    Ok(b.iter().map(|x| format!("{x:02x}")).collect())
}

fn source(role: Role) -> &'static str {
    match role {
        Role::Api | Role::Dashboard => "celeiro",
        Role::Browser => "Kitesurf",
    }
}

fn store_browser_default() -> String {
    celeiro_storage::DEFAULT_BROWSER_WORKER.into()
}

async fn store_browser(store: &Store) -> Result<String> {
    Ok(store.cluster_settings().await?.browser.map(|b| b.worker).unwrap_or_else(store_browser_default))
}

/// `celeirod system`: what celeiro keeps up to date.
pub async fn status(store: &Store) -> Result<()> {
    let mode = store.cluster_settings().await?.updates.map(|u| u.system).unwrap_or_default();
    println!("system workers: {}", if mode == SystemMode::Auto { "kept up to date" } else { "not updated (celeirod settings system auto)" });
    for role in ROLES {
        match store.update_target(&system_key(role.as_str())).await? {
            Some(t) => {
                println!("\n{}: {} ({} {})", role.as_str(), t.worker.as_deref().unwrap_or("?"), source(role), t.version);
                if let Some(l) = t.latest.as_ref().filter(|l| **l != t.version) {
                    println!("  latest: {l}");
                }
                for f in &t.failed {
                    println!("  failed: {} on {}: {}", f.version, f.node, f.error);
                }
            }
            None => println!("\n{}: not installed by celeiro (`celeirod system install {}`)", role.as_str(), role.as_str()),
        }
    }
    Ok(())
}

/* ---------- on a node ---------- */

/// What a node is told to install by itself (`celeirod serve`): the hosts of
/// the API and the dashboard, and the hash of the first admin's setup token.
#[derive(Clone, Default)]
pub struct Bootstrap {
    pub api_host: Option<String>,
    pub dash_host: Option<String>,
    pub setup_token_sha256: Option<String>,
}

impl Bootstrap {
    fn wanted(&self) -> Vec<(Role, Option<&String>)> {
        let mut out = Vec::new();
        if self.api_host.is_some() || self.dash_host.is_some() {
            out.push((Role::Api, self.api_host.as_ref()));
        }
        if self.dash_host.is_some() {
            out.push((Role::Dashboard, self.dash_host.as_ref()));
        }
        out
    }
}

/// How often a node asked to install the API and the dashboard tries, until it has.
const BOOTSTRAP_RETRY: Duration = Duration::from_secs(30);

/// On the first node: installs what `boot` asks for and the cluster lacks.
/// Returns whether nothing is left to install. What is installed is never
/// touched: its hosts and the rest are the admin's from then on.
async fn bootstrap(store: &Store, node: &str, boot: &Bootstrap) -> Result<bool> {
    let mut missing = Vec::new();
    for (role, host) in boot.wanted() {
        if store.update_target(&system_key(role.as_str())).await?.and_then(|t| t.worker).is_none() {
            missing.push((role, host));
        }
    }
    if missing.is_empty() {
        return Ok(true);
    }
    let nodes = peers(store).await?;
    if !nodes.iter().any(|p| p.node == node) || place(&nodes, node) != 0 {
        return Ok(false);
    }
    for (role, host) in missing {
        tracing::info!(role = role.as_str(), host = host.map(String::as_str).unwrap_or("none"), "installing a system worker, as this node was told to");
        let setup = boot.setup_token_sha256.clone().filter(|_| role == Role::Api);
        install(store, role, None, host.map(std::slice::from_ref).unwrap_or_default(), None, None, setup).await?;
    }
    Ok(true)
}

/// On the first node: installs what `boot` asks for, then every `interval`
/// moves each system worker on.
pub async fn run(store: Store, node: String, interval: Duration, boot: Bootstrap) {
    if !boot.wanted().is_empty() {
        loop {
            tokio::time::sleep(BOOTSTRAP_RETRY).await;
            match bootstrap(&store, &node, &boot).await {
                Ok(true) => break,
                Ok(false) => {}
                Err(e) => tracing::warn!(error = %format!("{e:#}"), "installing the system workers failed; trying again"),
            }
        }
    }
    loop {
        tokio::time::sleep(interval).await;
        if let Err(e) = step(&store, &node).await {
            tracing::warn!(error = %format!("{e:#}"), "system worker update failed; trying again later");
        }
    }
}

async fn step(store: &Store, node: &str) -> Result<()> {
    let settings = store.cluster_settings().await?.updates.unwrap_or_default();
    if settings.system == SystemMode::Off {
        return Ok(());
    }
    let nodes = peers(store).await?;
    if place(&nodes, node) != 0 {
        return Ok(());
    }
    for role in ROLES {
        let key = system_key(role.as_str());
        let Some(t) = store.update_target(&key).await? else { continue };
        let Some(name) = t.worker.clone() else { continue };
        let want = match role {
            // Once every node runs this celeiro: they may use what it added.
            Role::Api | Role::Dashboard if !nodes.iter().all(|p| p.celeiro_version == VERSION) => continue,
            // A dashboard from before the API: it stays as it is until the API is installed.
            Role::Dashboard if api_worker(store).await?.is_none() => {
                if t.version != VERSION {
                    tracing::warn!(worker = %name, "the dashboard is not updated: this version needs the API (`celeirod system install api`)");
                }
                continue;
            }
            Role::Api | Role::Dashboard => VERSION.to_string(),
            Role::Browser => {
                let latest = Registry::new().await?.latest().await?;
                if t.latest.as_deref() != Some(&latest) {
                    store.change_update_target(&key, |t| (t.latest.as_deref() != Some(&latest)).then(|| t.latest = Some(latest.clone())).is_some()).await?;
                }
                latest
            }
        };
        let newer = match (CeleiroVersion::parse(&want), CeleiroVersion::parse(&t.version)) {
            (Some(a), Some(b)) => a > b,
            _ => want != t.version,
        };
        if !newer || t.has_failed(&want) {
            continue;
        }
        tracing::info!(worker = %name, from = %t.version, to = %want, "updating a system worker");
        if let Err(e) = update(store, node, role, &key, &name, &t.version, &want).await {
            match e {
                Install::Retry(e) => return Err(e),
                Install::Bad(why) => {
                    tracing::error!(worker = %name, version = %want, error = %why, "system worker version refused; staying on the last one");
                    store.fail_update(&key, &want, node, &why, now_ms()).await?;
                }
            }
        }
    }
    Ok(())
}

/// Deploys `to`, waits for the nodes to load it, and rolls back if any refuses it.
async fn update(store: &Store, node: &str, role: Role, key: &str, name: &str, from: &str, to: &str) -> Result<(), Install> {
    let (pkg, sha) = match fetch(store, role, to).await {
        Ok(p) => p,
        // A release without the dashboard, or a Kitesurf config celeiro does not know.
        Err(e) if format!("{e:#}").contains("does not know") || format!("{e:#}").contains("404") => return Err(Install::Bad(format!("{e:#}"))),
        Err(e) => return Err(Install::Retry(e)),
    };
    agree_on_sha(store, key, to, "package", &sha).await?;
    let previous = store.get_worker(name).await?;
    let version = deploy(store, role, name, pkg, &[]).await.map_err(|e| Install::Bad(format!("{e:#}")))?;
    tokio::time::sleep(SETTLE).await;
    let refused = peers(store).await?.into_iter().find_map(|p| p.refused.get(name).filter(|r| r.version == version).map(|r| format!("workerd on {}: {}", p.node, r.error)));
    if let Some(why) = refused {
        if let Some(prev) = previous {
            store.activate(&prev).await?;
        }
        return Err(Install::Bad(why));
    }
    store
        .change_update_target(key, |t| {
            t.from = Some(from.to_string());
            t.version = to.to_string();
            t.since_ms = now_ms();
            true
        })
        .await?;
    let _ = store.prune_versions(name, KEEP).await;
    tracing::info!(worker = %name, version = %to, %node, "system worker updated");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_node_is_told_what_to_install() {
        let wanted = |api: Option<&str>, dash: Option<&str>| {
            let b = Bootstrap { api_host: api.map(String::from), dash_host: dash.map(String::from), setup_token_sha256: None };
            b.wanted().into_iter().map(|(r, h)| (r, h.cloned())).collect::<Vec<_>>()
        };
        assert_eq!(wanted(None, None), []);
        assert_eq!(wanted(Some("api.example.com"), None), [(Role::Api, Some("api.example.com".to_string()))]);
        // The dashboard calls the API: it comes first, with no host of its own.
        assert_eq!(wanted(None, Some("dash.example.com")), [(Role::Api, None), (Role::Dashboard, Some("dash.example.com".to_string()))]);
        assert_eq!(ROLES[0], Role::Api);
    }

    #[test]
    fn package_round_trips() {
        let manifest = WorkerManifest { name: "dash".into(), main_module: "index.js".into(), modules: vec![Module { name: "a.wasm".into(), kind: ModuleKind::Wasm }], ..Default::default() };
        let upload = Upload { code: Bytes::from_static(b"export default {}"), modules: vec![("a.wasm".into(), Bytes::from_static(b"\0asm"))], assets: vec![("index.html".into(), Bytes::from_static(b"<p>"))] };
        let p = Package::unpack(&Package { manifest, upload }.pack().unwrap()).unwrap();
        assert_eq!(p.manifest.main_module, "index.js");
        assert_eq!(&p.upload.code[..], b"export default {}");
        assert_eq!(p.upload.modules, vec![("a.wasm".to_string(), Bytes::from_static(b"\0asm"))]);
        assert_eq!(p.upload.assets, vec![("index.html".to_string(), Bytes::from_static(b"<p>"))]);
    }

    #[test]
    fn reads_kitesurfs_config() {
        let capnp = r#"using Workerd = import "/workerd/workerd.capnp";
const config :Workerd.Config = (
  services = [
    (
      name = "assets",
      assets = (
        path = "/opt/kitesurf/public",
        config = "{\"run_worker_first\":[\"/\"],\"headers\":\"/fonts/*\\n  Cache-Control: immutable\\n\"}",
        userWorker = (name = "kitesurf"),
      ),
    ),
    (name = "kitesurf", worker = .engine),
    (
      name = "internet",
      network = (allow = ["public"]),
    ),
  ],
);
const engine :Workerd.Worker = (
  compatibilityDate = "2026-09-11",
  compatibilityFlags = ["global_fetch_strictly_public", "experimental"],
  modules = [
    (name = "index.js", esModule = embed "dist/index.js"),
    (name = "x-core_bg.wasm", wasm = embed "dist/x-core_bg.wasm"),
    (name = "x-glue.js", text = embed "dist/x-glue.js"),
  ],
  bindings = [
    (name = "KITESURF_ENV", fromEnvironment = "KITESURF_ENV"),
    (name = "KITESURF_VERSION", fromEnvironment = "KITESURF_VERSION"),
    (name = "WEB_BOT_AUTH_JWK", fromEnvironment = "WEB_BOT_AUTH_JWK"),
    (name = "LOADER", workerLoader = ()),
    (name = "FONT_ASSETS", service = (name = "assets", entrypoint = "AssetWorker")),
  ],
);"#;
        let env = "[ \"${KITESURF_ENV+set}\" = set ] || KITESURF_ENV='production'; export KITESURF_ENV\n";
        let files: BTreeMap<String, Vec<u8>> = [
            ("config.capnp", capnp.as_bytes()),
            ("env.sh", env.as_bytes()),
            ("dist/index.js", b"export default {}".as_slice()),
            ("dist/x-core_bg.wasm", b"\0asm"),
            ("dist/x-glue.js", b"glue"),
            ("public/fonts/a.woff2", b"font"),
            ("public/_headers", b"/x"),
        ]
        .into_iter()
        .map(|(p, b)| (p.to_string(), b.to_vec()))
        .collect();
        let p = kitesurf_package(&files, "2026.12.7").unwrap();
        let m = &p.manifest;
        assert_eq!((m.main_module.as_str(), m.compatibility_date.as_str()), ("index.js", "2026-09-11"));
        assert_eq!(m.compatibility_flags, ["global_fetch_strictly_public", "experimental"]);
        assert_eq!(m.modules.iter().map(|m| (m.name.as_str(), m.kind)).collect::<Vec<_>>(), [("x-core_bg.wasm", ModuleKind::Wasm), ("x-glue.js", ModuleKind::Text)]);
        assert_eq!(m.vars["KITESURF_ENV"], "production");
        assert_eq!(m.vars["KITESURF_VERSION"], "2026.12.7");
        assert_eq!(m.vars["WEB_BOT_AUTH_JWK"], "");
        assert_eq!(m.worker_loaders.len(), 1);
        let a = m.assets.as_ref().unwrap();
        assert_eq!(a.binding.as_deref(), Some("FONT_ASSETS"));
        assert_eq!(a.config["run_worker_first"][0], "/");
        assert_eq!(p.upload.assets.iter().map(|(p, _)| p.as_str()).collect::<Vec<_>>(), ["fonts/a.woff2"]);

        let strange = capnp.replace("(name = \"LOADER\", workerLoader = ()),", "(name = \"KV\", kvNamespace = \"x\"),");
        let mut files = files;
        files.insert("config.capnp".into(), strange.into_bytes());
        assert!(kitesurf_package(&files, "2026.12.7").err().unwrap().to_string().contains("does not know"));
    }
}
