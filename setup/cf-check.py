#!/usr/bin/env python3
# SPDX-License-Identifier: Apache-2.0
"""Check the Cloudflare token in /etc/microvm/cloudflare.ini (never prints the token).
usage: sudo setup/cf-check.py <zone>      e.g. sudo setup/cf-check.py example.com"""
import json
import re
import sys
import urllib.error
import urllib.request

if len(sys.argv) != 2:
    sys.exit(__doc__)
ZONE = sys.argv[1]
PATH = "/etc/microvm/cloudflare.ini"


def get(token, url):
    req = urllib.request.Request(url, headers={"Authorization": "Bearer " + token})
    try:
        with urllib.request.urlopen(req, timeout=15) as r:
            return json.load(r)
    except urllib.error.HTTPError as e:
        try:
            return json.load(e)
        except Exception:
            return {"success": False, "errors": [{"message": f"HTTP {e.code}"}]}


try:
    text = open(PATH).read()
except PermissionError:
    sys.exit(f"cannot read {PATH}: run with sudo")
m = re.search(r"^\s*dns_cloudflare_api_token\s*=\s*(\S+)", text, re.M)
if not m:
    sys.exit(f"{PATH}: no line of the form 'dns_cloudflare_api_token = <token>'")
token = m.group(1)
print(f"token found ({len(token)} chars)")

v = get(token, "https://api.cloudflare.com/client/v4/user/tokens/verify")
print("token status:", (v.get("result") or {}).get("status"), "| errors:", v.get("errors") or "none")

z = get(token, f"https://api.cloudflare.com/client/v4/zones?name={ZONE}")
zones = [x["name"] for x in z.get("result") or []]
print(f"zone lookup {ZONE}: success={z.get('success')} zones={zones} errors={z.get('errors') or 'none'}")
if ZONE in zones:
    zid = z["result"][0]["id"]
    d = get(token, f"https://api.cloudflare.com/client/v4/zones/{zid}/dns_records?per_page=1")
    print(f"dns records readable: {d.get('success')} | errors: {d.get('errors') or 'none'}")
    print("\nOK: token can manage DNS for", ZONE, "- re-run the installer.")
elif any(e.get("code") == 9109 for e in z.get("errors") or []):
    print("\nPROBLEM: the token has Client IP Address Filtering and this host's public IP is not allowed.\n"
          "  Dashboard -> My Profile -> API Tokens -> Edit -> Client IP Address Filtering:\n"
          "  add this IP (see the error above) or remove the filter (renewals break if a filtered home IP changes).")
else:
    print(f"\nPROBLEM: token cannot see zone {ZONE}. In the Cloudflare dashboard, edit the token:\n"
          f"  Permissions: Zone -> DNS -> Edit\n  Zone Resources: Include -> Specific zone -> {ZONE}")
