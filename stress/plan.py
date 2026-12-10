#!/usr/bin/env python3
"""Plan a swarm of stress-test apps: plan.py N [--domain D] [--prefix P] [--seed S].

Each app gets a profile: which bindings it has (over shared pools of D1
databases, KV namespaces, R2 buckets and queues) and which actions of
app.js the load sends it, with weights. Writes plan.json.
"""
import argparse
import json
import random
from collections import Counter

ap = argparse.ArgumentParser()
ap.add_argument("n", type=int)
ap.add_argument("--domain", default="celeiro.example.com")
ap.add_argument("--prefix", default="swarm")
ap.add_argument("--seed", type=int, default=42)
ap.add_argument("--out", default="plan.json")
ap.add_argument("--peers", action="store_true",
                help="gateways also fetch() other apps; needs the apps' hostnames to resolve to public addresses")
a = ap.parse_args()
random.seed(a.seed)
P = a.prefix
POOLS = {"d1": 20, "kv": 20, "r2": 10, "queue": 20, "dlq": 4}

# Actions every app answers.
BASE = {"ok": 1, "cpu": 0.3, "boom": 0.02}

# profile: share of apps, bindings, actions and their weights.
PROFILES = {
    "web": (0.20, ["kv", "d1"], {"api.get": 6, "api.put": 1, "kv.get": 2, "d1.read": 1}),
    "media": (0.12, ["r2"], {"r2.get": 5, "r2.range": 2, "r2.head": 2, "r2.put": 2, "r2.list": 1,
                             "r2.delete": 0.5, "r2.cond": 1, "r2.big": 0.2, "r2.multipart": 0.03}),
    "data": (0.12, ["d1"], {"d1.read": 4, "d1.write": 3, "d1.batch": 1, "d1.raw": 1, "d1.exec": 0.3, "d1.slow": 0.3}),
    "stateful": (0.12, ["do"], {"do.sql": 4, "do.kv": 3, "do.alarm": 1, "do.list": 1, "do.many": 1, "do.reset": 0.1,
                                 "do.wide": 6}),
    "pipeline": (0.10, ["queue", "d1"], {"q.send": 4, "q.batch": 1, "q.delay": 1, "d1.read": 1}),
    "flow": (0.08, ["workflow", "kv", "d1"], {"wf.start": 2, "wf.event": 1, "wf.status": 2, "wf.stop": 0.2}),
    "gateway": (0.08, ["ratelimit", "kv"], {"rl.check": 4, "kv.get": 2}),
    "cache": (0.06, ["kv"], {"kv.get": 6, "kv.put": 2, "kv.meta": 1, "kv.list": 1, "kv.delete": 0.5, "kv.big": 0.1}),
    "mixed": (0.08, None, None),
    "static": (0.04, [], {}),
}
ACTIONS = {b: {k: w for p in PROFILES.values() if p[1] and b in p[1] for k, w in p[2].items()
               if k.split(".")[0] == {"d1": "d1", "kv": "kv", "r2": "r2", "do": "do", "queue": "q",
                                      "workflow": "wf", "ratelimit": "rl"}[b]}
           for b in ["d1", "kv", "r2", "do", "queue", "workflow", "ratelimit"]}


def config(name, bindings):
    """The app's wrangler config: the same fields wrangler.jsonc has."""
    c = {"compatibility_date": "2026-12-01"}
    for b in bindings:
        if b == "kv":
            c["kv_namespaces"] = [{"binding": "KV", "id": f"{P}-kv-{random.randrange(POOLS['kv'])}"}]
        elif b == "d1":
            c["d1_databases"] = [{"binding": "DB", "database_id": f"{P}-db-{random.randrange(POOLS['d1'])}"}]
        elif b == "r2":
            c["r2_buckets"] = [{"binding": "FILES", "bucket_name": f"{P}-r2-{random.randrange(POOLS['r2'])}"}]
        elif b == "do":
            c["durable_objects"] = {"bindings": [{"name": "COUNTER", "class_name": "Counter"}]}
        elif b == "queue":
            c.setdefault("queues", {})["producers"] = [{"binding": "JOBS", "queue": f"{P}-q-{random.randrange(POOLS['queue'])}"}]
        elif b == "workflow":
            c["workflows"] = [{"binding": "FLOW", "name": f"{name}-flow", "class_name": "Flow"}]
        elif b == "ratelimit":
            c["ratelimits"] = [{"name": "LIMIT", "namespace_id": name,
                                "simple": {"limit": random.choice([5, 20, 100]), "period": random.choice([10, 60])}}]
    return c


if a.peers:
    PROFILES["gateway"][2]["peer"] = 2

names, shares = zip(*[(k, v[0]) for k, v in PROFILES.items()])
apps = []
for i in range(a.n):
    name = f"{P}-{i:03d}"
    profile = random.choices(names, shares)[0]
    _, bindings, acts = PROFILES[profile]
    if profile == "mixed":
        bindings = random.sample(list(ACTIONS), random.randint(2, 5))
        acts = {k: w for b in bindings for k, w in ACTIONS[b].items()}
    app = {"name": name, "host": f"{name}.{a.domain}", "profile": profile, "bindings": bindings,
           "acts": {**BASE, **acts}, "config": config(name, bindings)}
    if ("d1" in bindings or "kv" in bindings) and random.random() < 0.1:
        app["config"]["triggers"] = {"crons": [random.choice(["* * * * *", "*/2 * * * *", "*/5 * * * *", "0 * * * *"])]}
    apps.append(app)

# Each queue gets a consumer, preferring pipeline apps; each dead letter queue too.
consumers = [x for x in apps if x["profile"] == "pipeline"] + [x for x in apps if x["profile"] == "data"]
for qi in range(POOLS["queue"] + POOLS["dlq"]):
    c = consumers[qi % len(consumers)]
    if qi < POOLS["queue"]:
        spec = {"queue": f"{P}-q-{qi}", "max_batch_size": 25, "max_batch_timeout": 2, "max_retries": 2,
                "dead_letter_queue": f"{P}-q-dlq-{qi % POOLS['dlq']}"}
    else:
        spec = {"queue": f"{P}-q-dlq-{qi - POOLS['queue']}", "max_batch_size": 50, "max_batch_timeout": 5}
    c["config"].setdefault("queues", {}).setdefault("consumers", []).append(spec)

json.dump(apps, open(a.out, "w"), indent=1)
print(a.n, "apps:", dict(Counter(x["profile"] for x in apps)))
print("bindings:", dict(Counter(b for x in apps for b in x["bindings"])),
      "crons:", sum("triggers" in x["config"] for x in apps),
      "consumers:", sum(len(x["config"].get("queues", {}).get("consumers", [])) for x in apps))
