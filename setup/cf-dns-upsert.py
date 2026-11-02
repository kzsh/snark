#!/usr/bin/env python3
# SPDX-License-Identifier: Apache-2.0
"""Upsert a DNS-only A record on Cloudflare.  usage: cf-dns-upsert.py <credentials.ini> <fqdn> <ipv4>

Finds the zone by trying successively shorter suffixes of <fqdn>. Lookups that fail (e.g. 403 for names
outside a zone-scoped token's permissions) are skipped rather than fatal.
"""
import ipaddress
import json
import re
import sys
import urllib.error
import urllib.request

API = "https://api.cloudflare.com/client/v4"


def call(token, method, path, body=None):
    req = urllib.request.Request(API + path, method=method,
                                 data=json.dumps(body).encode() if body is not None else None,
                                 headers={"Authorization": f"Bearer {token}", "Content-Type": "application/json"})
    try:
        with urllib.request.urlopen(req, timeout=20) as r:
            return r.status, json.load(r)
    except urllib.error.HTTPError as e:
        try:
            return e.code, json.load(e)
        except Exception:
            return e.code, {"success": False, "errors": [{"message": e.reason}]}


def errs(resp):
    return "; ".join(f"{x.get('code', '')} {x.get('message', '')}".strip() for x in resp.get("errors", [])) or "unknown error"


def main():
    cred, fqdn, ip = sys.argv[1:4]
    ipaddress.IPv4Address(ip)
    m = re.search(r"^\s*dns_cloudflare_api_token\s*=\s*(\S+)", open(cred).read(), re.M)
    if not m:
        sys.exit(f"{cred}: no dns_cloudflare_api_token line")
    token = m.group(1)

    zone, tried = None, []
    labels = fqdn.rstrip(".").split(".")
    for i in range(len(labels) - 1):
        name = ".".join(labels[i:])
        code, resp = call(token, "GET", f"/zones?name={name}")
        if code == 200 and resp.get("success") and resp.get("result"):
            zone = resp["result"][0]
            break
        tried.append(f"{name}: HTTP {code}" + ("" if code == 200 else f" ({errs(resp)})"))
    if not zone and any("9109" in t for t in tried):
        sys.exit("Cloudflare rejected the token from this host's IP (error 9109): the token has Client IP Address "
                 "Filtering. Allow this host's public IP on the token or remove the filter. Tried: " + ", ".join(tried))
    if not zone:
        sys.exit("no Cloudflare zone for %s visible to this token. Tried: %s.\n"
                 "The token needs Zone -> DNS -> Edit with Zone Resources including the parent zone." % (fqdn, ", ".join(tried)))

    zid = zone["id"]
    code, resp = call(token, "GET", f"/zones/{zid}/dns_records?type=A&name={fqdn}")
    if code != 200 or not resp.get("success"):
        sys.exit(f"listing records in zone {zone['name']} failed: HTTP {code} {errs(resp)}")
    body = {"type": "A", "name": fqdn, "content": ip, "ttl": 300, "proxied": False, "comment": "microvm-host"}
    recs = resp["result"]
    if not recs:
        code, resp = call(token, "POST", f"/zones/{zid}/dns_records", body)
        action = "created"
    elif recs[0]["content"] != ip or recs[0].get("proxied"):
        code, resp = call(token, "PUT", f"/zones/{zid}/dns_records/{recs[0]['id']}", body)
        action = f"updated (was {recs[0]['content']}{', proxied' if recs[0].get('proxied') else ''})"
    else:
        print(f"DNS A {fqdn} -> {ip} already set (zone {zone['name']}, DNS-only)")
        return
    if code not in (200, 201) or not resp.get("success"):
        sys.exit(f"writing DNS record failed: HTTP {code} {errs(resp)}")
    print(f"DNS A {fqdn} -> {ip} {action} (zone {zone['name']}, DNS-only)")


if __name__ == "__main__":
    main()
