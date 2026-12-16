//! What `celeiro deploy` does with a project's files before uploading:
//! runs `build.command`, bundles `main` with esbuild as wrangler and
//! workerd do, and collects the `assets` directory.
//!
//! Bundling follows workerd's wrangler reader (`server/cli/wrangler.rs`,
//! `bundle`): the same esbuild (`WORKERD_ESBUILD`, else the project's
//! `node_modules/.bin/esbuild`, else `esbuild` on `PATH`), platform,
//! conditions, externals and loaders. The bundle is `index.js`; `.wasm`
//! files esbuild copies, and the project's own ones `import source` keeps
//! external, are modules beside it.
//!
//! Under `"no_bundle": true`, as in workerd's reader (`unbundled`), `main`
//! must be an ES module, and every file in its directory and below (but
//! dot-files and `node_modules`) whose extension a module rule names is a
//! module beside it, named by its path from there: the chunks a framework's
//! build leaves next to its entry.

use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::{Context, Result, bail};
use celeiro_storage::wrangler::{AssetsConfig, Build, Esbuild};
use celeiro_storage::{Assets, MAX_ASSET_BYTES, MAX_ASSET_FILES, MAX_MODULES, ModuleKind, validate_file_path};
use serde_json::Value;

/// Files by path, with their bytes.
pub type Files = Vec<(String, Vec<u8>)>;

/// The bundle: the main module's name and code, and the other modules.
pub struct Bundle {
    pub main_module: String,
    pub code: Vec<u8>,
    pub modules: Vec<(String, ModuleKind, Vec<u8>)>,
}

/// Runs `build.command` in the config's directory (or `build.cwd` there),
/// through the shell, as wrangler does.
pub fn run_build(build: &Build, root: &Path) -> Result<()> {
    let Some(command) = build.command.as_deref().filter(|c| !c.trim().is_empty()) else {
        return Ok(());
    };
    let cwd = build.cwd.as_ref().map_or_else(|| root.to_path_buf(), |c| root.join(c));
    eprintln!("running build: {command}");
    let status = Command::new("sh")
        .arg("-c")
        .arg(command)
        .current_dir(&cwd)
        .status()
        .with_context(|| format!("running the build command in {}", cwd.display()))?;
    if !status.success() {
        bail!("the build command failed ({status})");
    }
    Ok(())
}

/// Runs the project's `cf build`, which writes its Build Output
/// (`.cloudflare/output/v1/`), as `cf deploy` does before it deploys.
pub fn cf_build(root: &Path) -> Result<()> {
    let cf = root
        .ancestors()
        .map(|dir| dir.join("node_modules/.bin/cf"))
        .find(|p| p.is_file())
        .with_context(|| format!("{} has a cloudflare.config.ts, but no node_modules/.bin/cf: install its dependencies, or pass --prebuilt", root.display()))?;
    eprintln!("running build: cf build");
    let status = Command::new(&cf)
        .arg("build")
        .current_dir(root)
        .status()
        .with_context(|| format!("running {}", cf.display()))?;
    if !status.success() {
        bail!("cf build failed ({status})");
    }
    Ok(())
}

/// A Build Output's bundle: `main` and the modules its manifest lists, by
/// their names relative to `main`'s directory, uploaded as they are.
pub fn prebuilt(main: &Path, modules: &[(String, ModuleKind)]) -> Result<Bundle> {
    let base = main.parent().context("main has no directory")?;
    let code = std::fs::read(main).with_context(|| format!("reading {}", main.display()))?;
    if modules.len() > MAX_MODULES {
        bail!("{} has {} modules beside main; at most {MAX_MODULES}", base.display(), modules.len());
    }
    let mut out = Vec::with_capacity(modules.len());
    for (name, kind) in modules {
        validate_file_path("module name", name)?;
        let p = base.join(name);
        out.push((name.clone(), *kind, std::fs::read(&p).with_context(|| p.display().to_string())?));
    }
    let main_module = main.file_name().and_then(|n| n.to_str()).context("main has no file name")?.to_string();
    Ok(Bundle { main_module, code, modules: out })
}

/// The esbuild workerd would use for a project in `root`.
fn esbuild_path(root: &Path) -> PathBuf {
    if let Some(p) = std::env::var_os("WORKERD_ESBUILD").filter(|p| !p.is_empty()) {
        return p.into();
    }
    root.ancestors()
        .map(|dir| dir.join("node_modules/.bin/esbuild"))
        .find(|p| p.is_file())
        .unwrap_or_else(|| "esbuild".into())
}

/// Node's builtin modules, which workerd provides under `nodejs_compat`.
#[rustfmt::skip]
const NODE_BUILTINS: &[&str] = &[
    "assert", "async_hooks", "buffer", "child_process", "cluster", "console", "constants",
    "crypto", "dgram", "diagnostics_channel", "dns", "domain", "events", "fs", "http", "http2",
    "https", "inspector", "module", "net", "os", "path", "perf_hooks", "process", "punycode",
    "querystring", "readline", "repl", "stream", "string_decoder", "sys", "timers", "tls",
    "trace_events", "tty", "url", "util", "v8", "vm", "wasi", "worker_threads", "zlib",
];

/// A `require` for CommonJS dependencies' calls to builtins, as workerd's
/// reader adds (wrangler rewrites them with a plugin the CLI can't run).
const REQUIRE_BRIDGE: &str = r#"var require = (id) => {
  const builtin = process.getBuiltinModule(String(id));
  if (builtin === undefined) {
    const error = new Error(`Cannot find module '${id}'`);
    error.code = "MODULE_NOT_FOUND";
    throw error;
  }
  return builtin;
};"#;

/// Bundles `main` (relative to `root`, or absolute) with esbuild.
pub fn bundle(root: &Path, main: &Path, settings: &Esbuild, loaders: &[(String, &str)]) -> Result<Bundle> {
    let root = std::path::absolute(root)?;
    let out = root.join(format!(".wrangler/tmp/celeiro-bundle-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&out);
    std::fs::create_dir_all(&out).with_context(|| format!("creating {}", out.display()))?;
    let result = run_esbuild(&root, main, &out, settings, loaders);
    let _ = std::fs::remove_dir_all(&out);
    result
}

/// wrangler's default module rules, by extension (workerd's `kind_of`).
fn default_kind(ext: &str) -> Option<ModuleKind> {
    match ext {
        "js" | "mjs" => Some(ModuleKind::EsModule),
        "cjs" => Some(ModuleKind::CommonJs),
        "wasm" => Some(ModuleKind::Wasm),
        "txt" | "html" | "sql" => Some(ModuleKind::Text),
        "bin" => Some(ModuleKind::Data),
        _ => None,
    }
}

/// `main` and the modules beside it, as they are: `"no_bundle": true`.
/// `rules` come before wrangler's defaults.
pub fn unbundled(main: &Path, rules: &[(String, ModuleKind)]) -> Result<Bundle> {
    let main = std::path::absolute(main)?;
    let kind = |p: &Path| {
        let name = p.file_name()?.to_str()?;
        rules
            .iter()
            .find(|(ext, _)| name.ends_with(&format!(".{ext}")))
            .map(|(_, k)| *k)
            .or_else(|| default_kind(p.extension()?.to_str()?))
    };
    if !matches!(main.extension().and_then(|e| e.to_str()), Some("js" | "mjs")) {
        bail!("main: {}: must be a .js or .mjs ES module under \"no_bundle\"", main.display());
    }
    let code = std::fs::read(&main).with_context(|| format!("reading {}", main.display()))?;
    let base = main.parent().context("main has no directory")?;
    let mut files = Vec::new();
    scan(base, &mut files)?;
    let mut modules = Vec::new();
    for p in files.into_iter().filter(|p| *p != main) {
        let Some(kind) = kind(&p) else { continue };
        let name = p.strip_prefix(base)?.to_string_lossy().replace('\\', "/");
        validate_file_path("module name", &name)?;
        modules.push((name, kind, std::fs::read(&p).with_context(|| p.display().to_string())?));
    }
    if modules.len() > MAX_MODULES {
        bail!("{} has {} modules beside main; at most {MAX_MODULES}", base.display(), modules.len());
    }
    let main_module = main.file_name().and_then(|n| n.to_str()).context("main has no file name")?.to_string();
    Ok(Bundle { main_module, code, modules })
}

/// The files under `dir`, sorted, but dot-files and `node_modules`, as
/// workerd's `files`. Symlinks are not followed.
fn scan(dir: &Path, out: &mut Vec<PathBuf>) -> Result<()> {
    let mut entries: Vec<_> = std::fs::read_dir(dir)
        .with_context(|| dir.display().to_string())?
        .filter_map(Result::ok)
        .filter(|e| {
            let name = e.file_name();
            let name = name.to_string_lossy();
            !name.starts_with('.') && name != "node_modules"
        })
        .collect();
    entries.sort_by_key(|e| e.file_name());
    for e in entries {
        let t = e.file_type()?;
        if t.is_dir() {
            scan(&e.path(), out)?;
        } else if t.is_file() {
            out.push(e.path());
        }
    }
    Ok(())
}

fn run_esbuild(root: &Path, main: &Path, out: &Path, settings: &Esbuild, loaders: &[(String, &str)]) -> Result<Bundle> {
    let esbuild = esbuild_path(root);
    let metafile = out.join("meta.json");
    let out_name = out.strip_prefix(root).unwrap_or(out).to_string_lossy().replace('\\', "/");
    let real_root = std::fs::canonicalize(root)?;
    let command = |import_source: bool| {
        let mut c = Command::new(&esbuild);
        c.current_dir(root)
            .arg(main)
            .args([
                "--bundle",
                "--format=esm",
                "--platform=browser",
                "--target=es2024",
                "--conditions=workerd,worker,browser",
                "--log-level=warning",
                "--external:node:*",
                "--external:cloudflare:*",
                "--external:workerd:*",
                "--loader:.wasm=copy",
                "--loader:.txt=text",
                "--loader:.html=text",
                "--loader:.sql=text",
                "--loader:.bin=binary",
            ])
            .args(loaders.iter().map(|(ext, l)| format!("--loader:.{ext}={l}")))
            .args(NODE_BUILTINS.iter().flat_map(|m| [format!("--external:{m}"), format!("--external:{m}/*")]))
            .arg(format!("--banner:js={REQUIRE_BRIDGE}"))
            .arg("--outdir=.")
            .arg(format!("--entry-names={out_name}/index"))
            .arg(format!("--asset-names={out_name}/[name]-[hash]"))
            .arg(format!("--metafile={}", metafile.display()))
            .args(settings.define.iter().map(|(k, v)| format!("--define:{k}={v}")))
            .args(settings.alias.iter().map(|(k, v)| format!("--alias:{k}={v}")))
            .args(settings.jsx_factory.iter().map(|f| format!("--jsx-factory={f}")))
            .args(settings.jsx_fragment.iter().map(|f| format!("--jsx-fragment={f}")));
        if settings.minify == Some(true) {
            c.arg("--minify");
        }
        // wrangler keeps names unless told not to.
        if settings.keep_names != Some(false) {
            c.arg("--keep-names");
        }
        if import_source {
            c.arg("--supported:import-source=true")
                .arg(format!("--external:{}/*.wasm", real_root.display()));
        }
        c
    };
    let run = |mut c: Command| {
        c.output().map_err(|e| match e.kind() {
            std::io::ErrorKind::NotFound => anyhow::anyhow!(
                "esbuild not found ({}). Install it (`npm i -D esbuild`), set WORKERD_ESBUILD to its path, \
                 or set \"no_bundle\": true to upload `main` as one module.",
                esbuild.display()
            ),
            _ => anyhow::anyhow!("{}: {e}", esbuild.display()),
        })
    };
    let mut output = run(command(true))?;
    // esbuild before 0.25 has no `import source`.
    if !output.status.success()
        && String::from_utf8_lossy(&output.stderr).contains(r#""import-source" is not a valid feature name"#)
    {
        output = run(command(false))?;
    }
    if !output.status.success() {
        bail!("esbuild failed:\n{}", String::from_utf8_lossy(&output.stderr).trim());
    }
    eprint!("{}", String::from_utf8_lossy(&output.stderr));

    let meta: Value = serde_json::from_slice(&std::fs::read(&metafile)?)?;
    let code = std::fs::read(out.join("index.js")).context("esbuild wrote no index.js")?;
    let mut modules = Vec::new();
    // .wasm files the copy loader copied beside the bundle.
    let mut copied: Vec<PathBuf> = std::fs::read_dir(out)?
        .filter_map(Result::ok)
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|e| e == "wasm"))
        .collect();
    copied.sort();
    for p in copied {
        let name = p.file_name().unwrap_or_default().to_string_lossy().into_owned();
        modules.push((name, ModuleKind::Wasm, std::fs::read(&p)?));
    }
    // The project's .wasm files, kept external for `import source`, by
    // their path from the project root.
    let mut external: Vec<&str> = meta["outputs"]
        .as_object()
        .into_iter()
        .flat_map(|o| o.values())
        .flat_map(|o| o["imports"].as_array().into_iter().flatten())
        .filter(|i| i["external"] == true)
        .filter_map(|i| i["path"].as_str()?.strip_prefix("./"))
        .filter(|n| n.ends_with(".wasm"))
        .collect();
    external.sort_unstable();
    external.dedup();
    for name in external {
        let file = root.join(name);
        modules.push((name.to_string(), ModuleKind::Wasm, std::fs::read(&file).with_context(|| file.display().to_string())?));
    }
    if modules.len() > MAX_MODULES {
        bail!("the bundle has {} modules; at most {MAX_MODULES}", modules.len());
    }
    Ok(Bundle { main_module: "index.js".into(), code, modules })
}

/// The files of `assets.directory` and the manifest's assets config. Like
/// workerd's assets service, `_headers`, `_redirects` and `.assetsignore`
/// are read into the config; every file is uploaded, and the service skips
/// those `.assetsignore` names when serving.
pub fn collect_assets(assets: &AssetsConfig, root: &Path) -> Result<(Assets, Files)> {
    let dir = root.join(&assets.directory);
    if !dir.is_dir() {
        bail!("assets.directory: {}: not a directory", dir.display());
    }
    let text = |f: &str| match std::fs::read_to_string(dir.join(f)) {
        Ok(t) => Ok(Some(t)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(anyhow::anyhow!("{}: {e}", dir.join(f).display())),
    };
    let config = assets.service_config(text("_headers")?, text("_redirects")?, text(".assetsignore")?)?;
    let mut files = Vec::new();
    walk(&dir, &dir, &mut files)?;
    if files.len() > MAX_ASSET_FILES {
        bail!("assets: {} files; at most {MAX_ASSET_FILES}", files.len());
    }
    let manifest = Assets { binding: assets.binding.clone(), config, files: files.len() };
    Ok((manifest, files))
}

fn walk(base: &Path, dir: &Path, out: &mut Files) -> Result<()> {
    let mut entries: Vec<_> = std::fs::read_dir(dir)
        .with_context(|| dir.display().to_string())?
        .filter_map(Result::ok)
        .collect();
    entries.sort_by_key(|e| e.file_name());
    for e in entries {
        let t = e.file_type()?;
        let path = e.path();
        if t.is_dir() {
            walk(base, &path, out)?;
        } else if t.is_file() {
            let rel = path.strip_prefix(base)?.to_string_lossy().replace('\\', "/");
            validate_file_path("asset path", &rel)?;
            let bytes = std::fs::read(&path)?;
            if bytes.len() > MAX_ASSET_BYTES {
                bail!("asset {rel}: {} bytes; at most {MAX_ASSET_BYTES}", bytes.len());
            }
            out.push((rel, bytes));
        }
        // Symlinks are skipped.
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unbundled_takes_the_modules_beside_main() {
        let dir = std::env::temp_dir().join(format!("celeiro-unbundled-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        for (path, text) in [
            ("index.js", "import './chunks/a.mjs'"),
            ("chunks/a.mjs", "export {}"),
            ("assets/b-1.js", "export {}"),
            ("schema.sql", "select 1"),
            ("notes.md", "# notes"),
            ("README", "x"),
            (".vite/manifest.json", "{}"),
            ("node_modules/x/index.js", ""),
        ] {
            let p = dir.join(path);
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(&p, text).unwrap();
        }
        let b = unbundled(&dir.join("index.js"), &[("md".into(), ModuleKind::Text)]).unwrap();
        assert_eq!(b.main_module, "index.js");
        let names: Vec<(&str, ModuleKind)> = b.modules.iter().map(|(n, k, _)| (n.as_str(), *k)).collect();
        assert_eq!(
            names,
            [
                ("assets/b-1.js", ModuleKind::EsModule),
                ("chunks/a.mjs", ModuleKind::EsModule),
                ("notes.md", ModuleKind::Text),
                ("schema.sql", ModuleKind::Text),
            ]
        );
        assert!(unbundled(&dir.join("schema.sql"), &[]).is_err(), "main must be an ES module");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
