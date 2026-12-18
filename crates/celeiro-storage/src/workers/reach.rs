//! How one worker reaches another, and who may reach the cluster's own:
//! a worker with admin access to SYS can deploy and delete every other, so
//! a worker without it reaching one would have that power too; and the
//! browser worker (Kitesurf) is reached through `browser` bindings, which
//! keep its limits, not directly.
//!
//! The API worker is the exception: it is there to be called, and asks each
//! request who sends it. Any worker may call it (the dashboard does); its
//! data stays its own.

use super::*;

/// How `a` reaches `b`, if it does: by calling it, by a Durable Object or
/// Workflow it defines, or by data both bind by the same name.
fn reaches(a: &WorkerManifest, b: &WorkerManifest) -> Option<String> {
    if a.name == b.name {
        return None;
    }
    if let Some(s) = a.services.iter().find(|s| s.service == b.name) {
        return Some(format!("service binding {}", s.binding));
    }
    if let Some(d) = a.durable_objects.iter().find(|d| d.worker.as_deref() == Some(b.name.as_str())) {
        return Some(format!("Durable Object binding {}", d.binding));
    }
    let shared = |what: &str, x: Vec<&str>, y: Vec<&str>| x.into_iter().find(|n| y.contains(n)).map(|n| format!("{what} {n}"));
    fn queues(m: &WorkerManifest) -> Vec<&str> {
        m.queues.iter().map(|q| q.queue.as_str()).chain(m.queue_consumers.iter().map(|q| q.queue.as_str())).collect()
    }
    shared("Workflow", a.workflows.iter().map(|w| w.name.as_str()).collect(), b.workflows.iter().map(|w| w.name.as_str()).collect())
        .or_else(|| shared("KV namespace", a.kv_namespaces.iter().map(|k| k.namespace.as_str()).collect(), b.kv_namespaces.iter().map(|k| k.namespace.as_str()).collect()))
        .or_else(|| shared("D1 database", a.d1_databases.iter().map(|d| d.database.as_str()).collect(), b.d1_databases.iter().map(|d| d.database.as_str()).collect()))
        .or_else(|| shared("R2 bucket", a.r2_buckets.iter().map(|r| r.bucket.as_str()).collect(), b.r2_buckets.iter().map(|r| r.bucket.as_str()).collect()))
        .or_else(|| shared("queue", queues(a), queues(b)))
}

fn admin(m: &WorkerManifest) -> bool {
    m.sys == Some(SysAccess::Admin)
}

/// The label marking the cluster's own workers, with their role.
pub const SYSTEM_LABEL: &str = "celeiro.system";
/// The role of the API worker (`system/api`).
pub const API_ROLE: &str = "api";

/// Whether only workers with admin access to SYS may call `m`: one that has
/// it itself, but the API worker, which asks each request who sends it.
pub fn admins_only(m: &WorkerManifest) -> bool {
    admin(m) && m.labels.get(SYSTEM_LABEL).map(String::as_str) != Some(API_ROLE)
}

/// Whether `how` is a call to the API worker, which authenticates its callers.
fn calls_api(to: &WorkerManifest, how: &str) -> bool {
    !admins_only(to) && how.starts_with("service binding ")
}

/// Why `m` may not go live beside `others`, if it may not.
pub fn check_reach(m: &WorkerManifest, others: &[WorkerManifest], browser_worker: &str) -> Result<()> {
    for o in others.iter().filter(|o| o.name != m.name) {
        if admin(o) && !admin(m) && let Some(how) = reaches(m, o).filter(|how| !calls_api(o, how)) {
            bail!("{how} reaches worker {}, which has admin access to SYS: only a worker with admin access may reach it", o.name);
        }
        if admin(m) && !admin(o) && let Some(how) = reaches(o, m).filter(|how| !calls_api(m, how)) {
            bail!("worker {} reaches this one ({how}), and this one has admin access to SYS: only a worker with admin access may reach it", o.name);
        }
    }
    if m.name != browser_worker {
        if let Some(s) = m.services.iter().find(|s| s.service == browser_worker) {
            bail!("service binding {}: worker {browser_worker} runs the cluster's browsers; reach it with a browser binding", s.binding);
        }
        if let Some(d) = m.durable_objects.iter().find(|d| d.worker.as_deref() == Some(browser_worker)) {
            bail!("Durable Object binding {}: worker {browser_worker} runs the cluster's browsers; reach it with a browser binding", d.binding);
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn worker(name: &str) -> WorkerManifest {
        serde_json::from_value(serde_json::json!({ "name": name, "version": "1", "hosts": [], "main_module": "w.js", "compatibility_date": "2026-12-01" })).unwrap()
    }

    #[test]
    fn only_admins_reach_admins() {
        let mut dash = worker("dash");
        dash.sys = Some(SysAccess::Admin);
        dash.d1_databases.push(D1Binding { binding: "DB".into(), database: "celeiro-dash".into() });
        let mut app = worker("app");
        app.services.push(ServiceBinding { binding: "D".into(), service: "dash".into(), entrypoint: None, props: None });
        let err = check_reach(&app, std::slice::from_ref(&dash), "kitesurf").unwrap_err().to_string();
        assert!(err.contains("service binding D reaches worker dash"), "{err}");
        // From dash's side: a deploy of dash fails while app reaches it.
        let err = check_reach(&dash, std::slice::from_ref(&app), "kitesurf").unwrap_err().to_string();
        assert!(err.contains("worker app reaches this one"), "{err}");

        let mut thief = worker("thief");
        thief.d1_databases.push(D1Binding { binding: "X".into(), database: "celeiro-dash".into() });
        assert!(check_reach(&thief, std::slice::from_ref(&dash), "kitesurf").unwrap_err().to_string().contains("D1 database celeiro-dash"));

        let mut ops = worker("ops");
        ops.sys = Some(SysAccess::Admin);
        ops.services.push(ServiceBinding { binding: "D".into(), service: "dash".into(), entrypoint: None, props: None });
        check_reach(&ops, std::slice::from_ref(&dash), "kitesurf").unwrap();
        check_reach(&worker("other"), &[dash], "kitesurf").unwrap();
    }

    #[test]
    fn any_worker_calls_the_api_but_none_shares_its_data() {
        let mut api = worker("api");
        api.sys = Some(SysAccess::Admin);
        api.labels.insert(SYSTEM_LABEL.into(), API_ROLE.into());
        api.d1_databases.push(D1Binding { binding: "DB".into(), database: "celeiro-api".into() });
        let mut dash = worker("dash");
        dash.sys = Some(SysAccess::Read);
        dash.services.push(ServiceBinding { binding: "API".into(), service: "api".into(), entrypoint: None, props: None });
        check_reach(&dash, std::slice::from_ref(&api), "kitesurf").unwrap();
        check_reach(&api, std::slice::from_ref(&dash), "kitesurf").unwrap();

        let mut thief = worker("thief");
        thief.d1_databases.push(D1Binding { binding: "X".into(), database: "celeiro-api".into() });
        assert!(check_reach(&thief, std::slice::from_ref(&api), "kitesurf").unwrap_err().to_string().contains("D1 database celeiro-api"));
        // The label alone opens nothing: an admin worker without it stays closed.
        api.labels.clear();
        assert!(check_reach(&dash, &[api], "kitesurf").is_err());
    }

    #[test]
    fn the_browser_worker_only_through_browser_bindings() {
        let mut app = worker("app");
        app.services.push(ServiceBinding { binding: "K".into(), service: "kitesurf".into(), entrypoint: None, props: None });
        assert!(check_reach(&app, &[], "kitesurf").unwrap_err().to_string().contains("browser binding"));
        check_reach(&app, &[], "chromium").unwrap();
    }
}
