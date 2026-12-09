#!/usr/bin/env python3
"""Random activity against the apps of plan.json.

  load.py --nodes 192.0.2.1:8080,192.0.2.2:8080 --duration 3600

Requests go straight to the nodes, spread at random, with each app's Host.
The rate follows a random walk between --min and --max requests per second,
with bursts of 2.5 times for 30 s now and then. Apps are picked Zipf-like
(a few hot, a long tail) and each request is one of the app's actions,
weighted as plan.json says. The number of apps under load is read from the
file `active` every minute (all of plan.json if it is missing), so more can be
deployed while this runs.

One JSON line of stats per minute; at the end a summary by action and by
node, also written to --summary.
"""
import argparse
import collections
import http.client
import json
import random
import threading
import time
from concurrent.futures import ThreadPoolExecutor

ap = argparse.ArgumentParser()
ap.add_argument("--nodes", required=True, help="host:port,host:port,...")
ap.add_argument("--duration", type=int, default=3600)
ap.add_argument("--min", type=float, default=10)
ap.add_argument("--max", type=float, default=150)
ap.add_argument("--threads", type=int, default=128)
ap.add_argument("--plan", default="plan.json")
ap.add_argument("--summary", default="summary.json")
ap.add_argument("--only", help="comma-separated actions: only apps that have one get load, and only those actions")
ap.add_argument("--steps", help="fixed rates instead of the random walk, e.g. 200,400,800: each held for --duration seconds")
a = ap.parse_args()
NODES = a.nodes.split(",")
plan = json.load(open(a.plan))
if a.only:
    only = set(a.only.split(","))
    plan = [{**x, "acts": {k: w for k, w in x["acts"].items() if k in only}} for x in plan]
    plan = [x for x in plan if x["acts"]]
    print(len(plan), "apps have", a.only, flush=True)
lock = threading.Lock()
local = threading.local()

minute = collections.Counter()
minute_lat = []
minute_fail = collections.Counter()
by_act = collections.defaultdict(lambda: {"n": 0, "fail": 0, "lat": []})
by_node = collections.defaultdict(lambda: {"n": 0, "fail": 0, "lat": []})
outcomes = collections.Counter()
samples = collections.defaultdict(list)


def connection(node):
    pool = getattr(local, "pool", None)
    if pool is None:
        pool = local.pool = {}
    if node not in pool:
        host, port = node.rsplit(":", 1)
        pool[node] = http.client.HTTPConnection(host, int(port), timeout=60)
    return pool[node]


def hit(app, act, n_apps):
    node = random.choice(NODES)
    port = node.rsplit(":", 1)[1]
    t = time.time()
    try:
        c = connection(node)
        c.request("GET", f"/{act}?peers={n_apps}", headers={"Host": f"{app['host']}:{port}"})
        r = c.getresponse()
        body = r.read()[:200].decode(errors="replace").strip()
        code = r.status
    except Exception as e:
        local.pool.pop(node, None)
        code, body = 0, f"{type(e).__name__}: {e}"
    ms = (time.time() - t) * 1000
    expected = act == "boom" and code == 500
    failed = not expected and (code == 0 or code >= 500 or code == 404)
    with lock:
        minute["n"] += 1
        minute["boom" if expected else f"{code // 100}xx" if code else "conn_err"] += 1
        if body == "limited":
            minute["limited"] += 1
        minute_lat.append(ms)
        for d in (by_act[act], by_node[node]):
            d["n"] += 1
            d["fail"] += failed
            d["lat"].append(ms)
        if failed:
            key = (act, body[:90])
            minute_fail[key] += 1
            outcomes[key] += 1
            if len(samples[act]) < 5:
                samples[act].append(f"{code} {app['name']}@{node}: {body[:150]}")


def pct(lat, p):
    lat = sorted(lat)
    return round(lat[int(p * (len(lat) - 1))]) if lat else 0


def active():
    try:
        return min(len(plan), int(open("active").read())) if not a.only else len(plan)
    except Exception:
        return len(plan)


def main():
    end = time.time() + a.duration
    rate, burst, next_minute = (a.min + a.max) / 3, 0, time.time() + 60
    n_apps = active()
    order = list(range(len(plan)))
    random.shuffle(order)
    zipf = [1 / (r + 1) ** 0.8 for r in range(len(plan))]
    pool = ThreadPoolExecutor(a.threads)
    steps = [float(x) for x in a.steps.split(",")] if a.steps else None
    if steps:
        end = time.time() + a.duration * len(steps)
        started = time.time()
    while time.time() < end:
        t0 = time.time()
        if steps:
            rate, burst = steps[min(len(steps) - 1, int((t0 - started) // a.duration))], 0
        else:
            rate = min(a.max, max(a.min, rate + random.gauss(0, a.max / 20)))
            if burst <= 0 and random.random() < 0.02:
                burst = 30
            burst -= 1
        ranked = [i for i in order if i < n_apps]
        for i in random.choices(ranked, zipf[: len(ranked)], k=int(rate * (2.5 if burst > 0 else 1))):
            app = plan[i]
            acts, weights = zip(*app["acts"].items())
            pool.submit(hit, app, random.choices(acts, weights)[0], n_apps)
        time.sleep(max(0, 1 - (time.time() - t0)))
        if time.time() >= next_minute:
            next_minute += 60
            n_apps = active()
            with lock:
                s, lat, f = dict(minute), list(minute_lat), minute_fail.most_common(3)
                minute.clear(), minute_lat.clear(), minute_fail.clear()
            n = s.pop("n", 0)
            print(time.strftime("%H:%M:%S"), json.dumps({
                "apps": n_apps, "target": round(rate), "rps": round(n / 60, 1), **s,
                "p50": pct(lat, 0.5), "p95": pct(lat, 0.95), "p99": pct(lat, 0.99), "max": pct(lat, 1),
                "top_fail": [f"{act}: {b} x{c}" for (act, b), c in f]}), flush=True)
    pool.shutdown(wait=True)
    summary = {
        "by_action": {k: {"n": v["n"], "failed": v["fail"], "p50": pct(v["lat"], 0.5), "p95": pct(v["lat"], 0.95),
                          "p99": pct(v["lat"], 0.99)} for k, v in sorted(by_act.items())},
        "by_node": {k: {"n": v["n"], "failed": v["fail"], "p50": pct(v["lat"], 0.5), "p95": pct(v["lat"], 0.95)}
                    for k, v in sorted(by_node.items())},
        "failures": [{"action": act, "body": b, "count": c} for (act, b), c in outcomes.most_common(30)],
        "samples": samples,
    }
    json.dump(summary, open(a.summary, "w"), indent=1)
    print(json.dumps(summary["by_action"]), flush=True)


main()
