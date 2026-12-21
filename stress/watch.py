#!/usr/bin/env python3
"""Print each node's state as the nodes push it: watch.py [PORT].

A minimal OTLP/HTTP (JSON) receiver for celeiro's metrics, on PORT (4318 by
default). Point the cluster at it, metrics only:

    celeirod settings otlp http://<this host>:4318 --no-traces --no-logs --metrics-interval 10

Every node pushes its own series; one node also pushes the cluster's,
including celeiro_node_up for every node. A line per node, per push.
"""
import json
import sys
import time
from http.server import BaseHTTPRequestHandler, HTTPServer

WANT = {
    "celeiro_node_up": "up",
    "celeiro_node_generation": "gen",
    "celeiro_node_workers_loaded": "loaded",
    "celeiro_workerd_processes": "workerd",
    "celeiro_workerd_restarts": "restarts",
    "celeiro_generation_failures": "genfail",
}
RSS = "celeiro_process_resident_memory_bytes"
state = {}


def points(metric):
    for kind in ("gauge", "sum"):
        if kind in metric:
            return metric[kind].get("dataPoints", [])
    return []


def attrs(p):
    return {a["key"]: a["value"].get("stringValue", "") for a in p.get("attributes", [])}


class Receiver(BaseHTTPRequestHandler):
    def do_POST(self):
        body = self.rfile.read(int(self.headers.get("content-length", 0)))
        self.send_response(200)
        self.end_headers()
        if self.path != "/v1/metrics":
            return
        seen = set()
        for rm in json.loads(body).get("resourceMetrics", []):
            for sm in rm.get("scopeMetrics", []):
                for m in sm.get("metrics", []):
                    name = m["name"]
                    for p in points(m):
                        a = attrs(p)
                        node = a.get("node")
                        if not node:
                            continue
                        key = WANT.get(name) or (f"rss_{a.get('process')}" if name == RSS else None)
                        if key:
                            state.setdefault(node, {})[key] = p.get("asDouble", 0)
                            seen.add(node)
        for n in sorted(seen):
            d = state[n]
            g = lambda k: d.get(k, 0)
            print(f"{time.strftime('%H:%M:%S')} {n}: up={g('up'):.0f} gen={g('gen'):.0f} loaded={g('loaded'):.0f} "
                  f"workerd={g('workerd'):.0f} rss_workerd={g('rss_workerd') / 2**20:.0f}MiB "
                  f"rss_celeiro={g('rss_celeiro') / 2**20:.0f}MiB "
                  f"restarts={g('restarts'):.0f} genfail={g('genfail'):.0f}", flush=True)

    def log_message(self, *_):
        pass


port = int(sys.argv[1]) if len(sys.argv) > 1 else 4318
HTTPServer(("", port), Receiver).serve_forever()
