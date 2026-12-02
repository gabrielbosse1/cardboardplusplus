#!/usr/bin/env python3
"""shot.py: takes PNG screenshots of the harness window via the embedded MCP server.

Usage: python3 scripts/shot.py <out.png> [more out.png ...]
Requires scripts/mcp_harness.py running (fixed port 65441).
Output: the PNG files given. Side effects: none else. Dependencies: Python 3
standard library. OS: any. Working directory: any. Idempotent: yes.

Experimental local UI tooling, not used by CI. Needs the session toolchain
described in UI_REFINE_TODO.md: /tmp/slintenv (Python slint + slint-dev with
the system-testing/headless backend) and stub X libraries in /tmp/slintstubs.
"""
import base64
import json
import sys
import urllib.request

PORT = 65441
_sid = None


def rpc(method, params=None, id=1):
    global _sid
    body = json.dumps({"jsonrpc": "2.0", "id": id, "method": method,
                       "params": params or {}}).encode()
    req = urllib.request.Request(
        f"http://127.0.0.1:{PORT}/mcp", data=body,
        headers={"Content-Type": "application/json",
                 "Accept": "application/json, text/event-stream"})
    if _sid:
        req.add_header("Mcp-Session-Id", _sid)
    resp = urllib.request.urlopen(req, timeout=30)
    if _sid is None:
        _sid = resp.headers.get("Mcp-Session-Id")
    raw = resp.read().decode()
    for line in raw.splitlines():
        if line.startswith("data:"):
            raw = line[5:].strip()
            break
    return json.loads(raw) if raw else None


def main():
    rpc("initialize", {"protocolVersion": "2024-11-05", "capabilities": {},
                       "clientInfo": {"name": "shot", "version": "0"}})
    r = rpc("tools/call", {"name": "list_windows", "arguments": {}}, id=2)
    wh = json.loads(r["result"]["content"][0]["text"])["windowHandles"][0]
    for out in sys.argv[1:]:
        r = rpc("tools/call", {"name": "take_screenshot",
                               "arguments": {"windowHandle": wh}}, id=3)
        for c in r["result"]["content"]:
            if c.get("type") == "image":
                open(out, "wb").write(base64.b64decode(c["data"]))
                print("wrote", out)
                return
        print("ERROR:", json.dumps(r)[:300])
        sys.exit(1)


if __name__ == "__main__":
    main()
