#!/usr/bin/python3
"""celeiro-aws-credentials <file>: the instance role's credentials (IMDSv2),
written where AWS_CREDENTIALS_FILE points, readable by celeiro."""
import grp
import json
import os
import sys
import urllib.request

IMDS = "http://169.254.169.254/latest"


def get(path, token=None, method="GET", headers=None):
    h = dict(headers or {})
    if token:
        h["X-aws-ec2-metadata-token"] = token
    req = urllib.request.Request(IMDS + path, method=method, headers=h)
    with urllib.request.urlopen(req, timeout=5) as r:
        return r.read().decode()


token = get("/api/token", method="PUT", headers={"X-aws-ec2-metadata-token-ttl-seconds": "300"})
role = get("/meta-data/iam/security-credentials/", token).split()[0]
c = json.loads(get("/meta-data/iam/security-credentials/" + role, token))
path = sys.argv[1]
tmp = path + ".tmp"
with open(tmp, "w") as f:
    f.write(f"AWS_ACCESS_KEY_ID={c['AccessKeyId']}\n")
    f.write(f"AWS_SECRET_ACCESS_KEY={c['SecretAccessKey']}\n")
    f.write(f"AWS_SESSION_TOKEN={c['Token']}\n")
os.chmod(tmp, 0o640)
os.chown(tmp, 0, grp.getgrnam("celeiro").gr_gid)
os.replace(tmp, path)
