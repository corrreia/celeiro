#!/usr/bin/env python3
"""Print each node's state from the metrics Worker: watch.py URL [SECONDS].

URL is the metrics Worker, e.g. http://metrics.celeiro.example.com/metrics.
With SECONDS, repeats every SECONDS until stopped.
"""
import collections
import re
import sys
import time
import urllib.request

PAT = re.compile(r'celeiro_(node_up|node_generation|node_workers_loaded|workerd_restarts_total|generation_failures_total'
                 r'|workerd_processes|process_resident_memory_bytes|machine_memory_bytes|machine_load1|machine_cpus)'
                 r'\{node="([^"]+)"(?:,(?:process|kind)="([^"]+)")?\} (\S+)')


def once(url):
    try:
        txt = urllib.request.urlopen(url, timeout=30).read().decode()
    except Exception as e:
        print(time.strftime("%H:%M:%S"), "metrics unreachable:", e, flush=True)
        return
    v = collections.defaultdict(dict)
    for line in txt.splitlines():
        m = PAT.match(line)
        if m:
            v[m.group(2)][m.group(1) + ("." + m.group(3) if m.group(3) else "")] = float(m.group(4))
    print("==", time.strftime("%H:%M:%S"), flush=True)
    for n, d in sorted(v.items()):
        g = lambda k: d.get(k, 0)
        print(f"{n}: up={g('node_up'):.0f} gen={g('node_generation'):.0f} loaded={g('node_workers_loaded'):.0f} "
              f"workerd={g('workerd_processes'):.0f} rss_workerd={g('process_resident_memory_bytes.workerd') / 2**20:.0f}MiB "
              f"rss_celeiro={g('process_resident_memory_bytes.celeiro') / 2**20:.0f}MiB "
              f"avail={g('machine_memory_bytes.available') / 2**20:.0f}MiB load={g('machine_load1'):.1f}/{g('machine_cpus'):.0f} "
              f"restarts={g('workerd_restarts_total'):.0f} genfail={g('generation_failures_total'):.0f}", flush=True)


url = sys.argv[1]
every = float(sys.argv[2]) if len(sys.argv) > 2 else 0
while True:
    once(url)
    if not every:
        break
    time.sleep(every)
