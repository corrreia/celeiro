//! `celeirod deploy`: build, bundle and upload a project.

use std::path::PathBuf;

use anyhow::{Context, Result};
use celeiro_storage::wrangler::Wrangler;
use celeiro_storage::{
    BucketArgs, DeployMode, Module, Store, SysAccess, Upload, WorkerManifest, parse_label, validate_worker_name,
};

use crate::{project, system};

#[derive(clap::Args)]
pub struct DeployArgs {
    /// The bucket, as for every command (`--bucket` of the others); not
    /// needed with `--out`, which writes none.
    #[arg(long, env = "CELEIRO_BUCKET")]
    bucket: Option<String>,
    /// The worker's entry module. Defaults to `main` in the config.
    script: Option<PathBuf>,
    /// The wrangler.jsonc or wrangler.json, or a project's directory: its
    /// Build Output if it has a cloudflare.config.ts (`cf build` is run
    /// first), else its wrangler config. Defaults to the current directory.
    #[arg(long, short = 'c')]
    config: Option<PathBuf>,
    /// Deploy the existing Build Output without running `cf build`, as
    /// `cf deploy --prebuilt`.
    #[arg(long)]
    prebuilt: bool,
    /// The worker's name. Defaults to `name` in the config.
    #[arg(long)]
    name: Option<String>,
    /// Hostname to route to this worker (repeatable), besides the custom
    /// domains in the config's `routes`.
    #[arg(long = "host")]
    hosts: Vec<String>,
    /// Overrides `compatibility_date`.
    #[arg(long)]
    compatibility_date: Option<String>,
    /// Added to `compatibility_flags` (repeatable).
    #[arg(long = "compatibility-flag")]
    compatibility_flags: Vec<String>,
    /// Give the worker celeiro's own API as `env.SYS` (read or admin).
    #[arg(long, value_enum)]
    sys: Option<SysAccess>,
    /// Set a label as key=value; key= removes it. Labels the worker
    /// already has are kept (repeatable).
    #[arg(long = "label", value_parser = parse_label)]
    labels: Vec<(String, String)>,
    /// Only create: fail if a worker of this name exists or ever existed.
    #[arg(long)]
    new: bool,
    /// Write what would be uploaded to this file (a .tar.gz) instead: how a
    /// release carries the API and the dashboard, built (`celeirod system install`).
    #[arg(long, hide = true)]
    out: Option<PathBuf>,
}

/// Builds and bundles the project, then uploads it and makes it live.
pub async fn deploy(a: DeployArgs) -> Result<()> {
    let DeployArgs {
        bucket,
        script,
        config,
        name,
        hosts,
        compatibility_date,
        compatibility_flags,
        sys,
        labels,
        new,
        prebuilt,
        out,
    } = a;
    let cfg = find_config(config, prebuilt)?;
    if let Some((c, dir)) = &cfg
        && dir.as_path() != std::env::current_dir()?.as_path()
    {
        match c.prebuilt() {
            Some(_) => eprintln!("deploying the Build Output in {}", dir.display()),
            None => eprintln!("using the config in {}", dir.display()),
        }
    }
    let name = name
        .or_else(|| cfg.as_ref().and_then(|(c, _)| c.name.clone()))
        .context("no worker name: set `name` in the config or pass --name")?;
    validate_worker_name(&name)?;
    if let Some((c, dir)) = &cfg
        && let Some(b) = &c.build
    {
        project::run_build(b, dir)?;
    }
    let script = match (script, &cfg) {
        (Some(s), _) => Some(s),
        (None, Some((c, dir))) => c.main.as_ref().map(|m| dir.join(m)),
        (None, None) => None,
    };
    if script.as_ref().is_some_and(|s| s.extension().is_some_and(|e| e == "py")) {
        anyhow::bail!("Python Workers are not supported by celeiro: main is a .py file");
    }
    let bundle = match (&script, &cfg) {
        (Some(script), Some((c, _))) if c.prebuilt().is_some() => project::prebuilt(script, c.prebuilt().unwrap_or_default())?,
        (Some(script), Some((c, dir))) if c.bundles() => {
            let main = script.strip_prefix(dir).unwrap_or(script);
            project::bundle(dir, main, &c.esbuild, &c.loaders()?)?
        }
        (Some(script), Some((c, _))) => project::unbundled(script, &c.rule_kinds()?)?,
        (Some(script), None) => project::Bundle {
            main_module: script
                .file_name()
                .and_then(|n| n.to_str())
                .context("script path has no file name")?
                .to_string(),
            code: tokio::fs::read(script)
                .await
                .with_context(|| format!("reading {}", script.display()))?,
            modules: Vec::new(),
        },
        // No `main`: a worker of assets alone, as wrangler deploys one.
        (None, Some((c, _))) if c.assets.is_some() => {
            project::Bundle { main_module: String::new(), code: Vec::new(), modules: Vec::new() }
        }
        (None, Some(_)) => anyhow::bail!("no script: the config has neither `main` nor `assets`"),
        (None, None) => anyhow::bail!("no script: pass one, or a config with `main`"),
    };
    let (assets, asset_files) = match &cfg {
        Some((c, dir)) => match &c.assets {
            Some(a) => {
                let (m, files) = project::collect_assets(a, dir)?;
                (Some(m), files)
            }
            None => (None, Vec::new()),
        },
        None => (None, Vec::new()),
    };
    let all_hosts = Wrangler::deploy_hosts(&hosts, cfg.as_ref().map(|(c, _)| c))?;
    let mut manifest = WorkerManifest {
        name,
        version: uuid::Uuid::now_v7().to_string(),
        hosts: all_hosts,
        main_module: bundle.main_module,
        sys,
        modules: bundle.modules.iter().map(|(name, kind, _)| Module { name: name.clone(), kind: *kind }).collect(),
        assets,
        ..Default::default()
    };
    if let Some((c, _)) = &cfg {
        for warning in c.ignored() {
            eprintln!("warning: {warning}");
        }
        c.apply(&mut manifest)?;
    }
    if let Some(d) = compatibility_date {
        manifest.compatibility_date = d;
    }
    for f in compatibility_flags {
        if !manifest.compatibility_flags.contains(&f) {
            manifest.compatibility_flags.push(f);
        }
    }
    let upload = Upload {
        code: bundle.code.into(),
        modules: bundle.modules.into_iter().map(|(n, _, b)| (n, b.into())).collect(),
        assets: asset_files.into_iter().map(|(p, b)| (p, b.into())).collect(),
    };
    if let Some(out) = out {
        std::fs::write(&out, system::Package { manifest, upload }.pack()?).with_context(|| format!("writing {}", out.display()))?;
        println!("wrote {}", out.display());
        return Ok(());
    }
    let store = Store::connect(&BucketArgs { bucket: bucket.context("--bucket or CELEIRO_BUCKET: the bucket to deploy to")? }.resolve()?)?;
    let mut all_labels = match new {
        true => Default::default(),
        false => store.get_worker(&manifest.name).await?.map(|m| m.labels).unwrap_or_default(),
    };
    for (k, v) in labels {
        if v.is_empty() {
            all_labels.remove(&k);
        } else {
            all_labels.insert(k, v);
        }
    }
    manifest.labels = all_labels;
    if cfg.as_ref().is_some_and(|(c, _)| c.keep_vars) {
        store.keep_live_vars(&mut manifest).await?;
    }
    let mode = if new { DeployMode::Create } else { DeployMode::Upsert };
    let manifest = store.deploy_upload(&manifest, upload, mode).await?;
    let required = cfg.as_ref().and_then(|(c, _)| c.secrets.as_ref()).map(|s| s.required.as_slice()).unwrap_or_default();
    let set: Vec<&String> = manifest.secrets.iter().flat_map(|s| &s.names).collect();
    for missing in required.iter().filter(|r| !set.contains(r)) {
        eprintln!("warning: secret {missing} is required but not set: `celeirod secret put {missing} --name {}`", manifest.name);
    }
    let to = match manifest.hosts.is_empty() {
        true => "no hostname: reached only through service bindings".to_string(),
        false => manifest.hosts.join(", "),
    };
    println!("deployed {} version {} → {to}", manifest.name, manifest.version);
    eprintln!("nodes start it within seconds; `celeirod list` says if workerd refuses it");
    Ok(())
}

/// The config to deploy and the directory its paths are relative to: the
/// file or directory `-c` names, else the current directory's, if any.
///
/// A directory with a `cloudflare.config.ts` is deployed from its Build
/// Output, after `cf build` unless `prebuilt`, as `cf deploy` deploys it;
/// one with a Build Output alone, from that; else from its wrangler config.
fn find_config(config: Option<PathBuf>, prebuilt: bool) -> Result<Option<(Wrangler, PathBuf)>> {
    let dir = match config {
        Some(path) if !path.is_dir() => return Ok(Some(Wrangler::load(&path)?)),
        Some(path) => path,
        None => std::env::current_dir()?,
    };
    let cf = Wrangler::is_cf_project(&dir);
    if cf && !prebuilt {
        project::cf_build(&dir)?;
    }
    if let Some(out) = Wrangler::load_build_output(&dir)? {
        if !out.others.is_empty() {
            eprintln!("warning: deploying the default Worker only; the build also has {}", out.others.join(", "));
        }
        return Ok(Some((out.config, out.dir)));
    }
    if cf {
        anyhow::bail!("{} has a cloudflare.config.ts but no Build Output (.cloudflare/output/v1): run `cf build`", dir.display());
    }
    let found = Wrangler::redirect(&dir)?.is_some()
        || ["wrangler.jsonc", "wrangler.json"].iter().any(|f| dir.join(f).is_file());
    match found {
        true => Ok(Some(Wrangler::load(&dir)?)),
        false if dir == std::env::current_dir()? => Ok(None),
        false => anyhow::bail!("no wrangler.jsonc, wrangler.json or cloudflare.config.ts in {}", dir.display()),
    }
}
