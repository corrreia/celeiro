#!/usr/bin/env python3
"""Deploy, or remove, the apps of plan.json with celeirod, the node binary.

  deploy.py up [START END]   deploy apps [START, END) (all by default)
  deploy.py down             delete every worker labelled test=stress

Needs CELEIRO_BUCKET and the bucket's credentials (AWS_*, GOOGLE_* or AZURE_*), as the
node does. CELEIRO_BIN names the binary (default: celeirod on the PATH).
"""
import json
import os
import subprocess
import sys
import tempfile
import time

cli = os.environ.get("CELEIRO_BIN", "celeirod")
here = os.path.dirname(os.path.abspath(__file__))


def run(*args):
    return subprocess.run([cli, *args], capture_output=True, text=True)


if sys.argv[1] == "up":
    apps = json.load(open("plan.json"))
    if len(sys.argv) > 3:
        apps = apps[int(sys.argv[2]):int(sys.argv[3])]
    t0, bad = time.time(), 0
    for a in apps:
        with tempfile.NamedTemporaryFile("w", suffix=".json") as cfg:
            json.dump(a["config"], cfg)
            cfg.flush()
            r = run("deploy", os.path.join(here, "app.js"), "--config", cfg.name, "--name", a["name"],
                    "--host", a["host"], "--label", "test=stress", "--label", f"profile={a['profile']}")
        if r.returncode:
            bad += 1
            print(a["name"], "failed:", (r.stderr or r.stdout).strip().splitlines()[-1][:300], flush=True)
    print(f"deployed {len(apps) - bad}/{len(apps)} in {time.time() - t0:.0f}s", flush=True)
elif sys.argv[1] == "down":
    r = run("list", "--label", "test=stress")
    names = [line.split()[0] for line in r.stdout.splitlines() if line.strip()]
    for n in names:
        r = run("delete", n)
        print(n, "deleted" if r.returncode == 0 else "failed: " + r.stderr.strip()[-200:], flush=True)
    print(len(names), "workers; their data stays in the bucket (orphaned until removed)")
else:
    sys.exit(__doc__)
