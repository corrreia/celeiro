#!/usr/bin/python3
"""celeiro-azure-storage-key <client id> <vault uri> <secret> <file>: the
storage account key from Key Vault, with the VM's managed identity, written
as AZURE_STORAGE_KEY=... to <file> (root, 0600) for celeiro.service."""
import json
import os
import sys
import time
import urllib.parse
import urllib.request

client_id, vault, secret, path = sys.argv[1:5]


def token():
    q = urllib.parse.urlencode({"api-version": "2018-02-01", "resource": "https://vault.azure.net", "client_id": client_id})
    req = urllib.request.Request(f"http://169.254.169.254/metadata/identity/oauth2/token?{q}", headers={"Metadata": "true"})
    with urllib.request.urlopen(req, timeout=10) as r:
        return json.load(r)["access_token"]


# The identity's role on the vault can lag the VM by a minute or two.
for attempt in range(30):
    try:
        req = urllib.request.Request(
            f"{vault.rstrip('/')}/secrets/{secret}?api-version=7.4",
            headers={"Authorization": f"Bearer {token()}"},
        )
        with urllib.request.urlopen(req, timeout=10) as r:
            value = json.load(r)["value"]
        break
    except Exception as e:  # noqa: BLE001
        print(f"storage key not readable yet: {e}", file=sys.stderr)
        time.sleep(10)
else:
    sys.exit("gave up reading the storage key")

tmp = path + ".tmp"
fd = os.open(tmp, os.O_WRONLY | os.O_CREAT | os.O_TRUNC, 0o600)
with os.fdopen(fd, "w") as f:
    f.write(f"AZURE_STORAGE_KEY={value}\n")
os.replace(tmp, path)
