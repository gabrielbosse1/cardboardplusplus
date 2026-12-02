#!/usr/bin/env python3
"""mcp_client.py: minimal MCP (streamable HTTP) client for the Slint embedded test server.

Usage:
  python scripts/mcp_client.py initialize
  python scripts/mcp_client.py call <tool> '<json-args>'
  python scripts/mcp_client.py screenshot <out.png>   # shorthand for take_snapshot

Talks to scripts/mcp_harness.py on 127.0.0.1:65441 (fixed PORT below).
Output: JSON-RPC replies on stdout; screenshot writes the PNG path given.
Side effects: none besides the output file. Dependencies: Python 3 standard
library and a running harness. OS: any. Working directory: any. Idempotent:
read-only calls are; `call` runs whatever UI action the tool performs.

Experimental local UI tooling, not used by CI. Needs the session toolchain
described in UI_REFINE_TODO.md: /tmp/slintenv (Python slint + slint-dev with
the system-testing/headless backend) and stub X libraries in /tmp/slintstubs.
"""
import json
import sys
import urllib.request

PORT = 65441
SID = None


def rpc(method, params=None, id=1):
    global SID
    body = json.dumps({"jsonrpc": "2.0", "id": id, "method": method,
                       "params": params or {}}).encode()
    req = urllib.request.Request(
        f"http://127.0.0.1:{PORT}/mcp", data=body,
        headers={"Content-Type": "application/json",
                 "Accept": "application/json, text/event-stream"})
    if SID:
        req.add_header("Mcp-Session-Id", SID)
    resp = urllib.request.urlopen(req, timeout=30)
    if SID is None:
        SID = resp.headers.get("Mcp-Session-Id")
    raw = resp.read().decode()
    # SSE framing possible: lines like "data: {...}"
    for line in raw.splitlines():
        if line.startswith("data:"):
            raw = line[5:].strip()
            break
    return json.loads(raw) if raw else None


def notify(method):
    body = json.dumps({"jsonrpc": "2.0", "method": method}).encode()
    req = urllib.request.Request(
        f"http://127.0.0.1:{PORT}/mcp", data=body,
        headers={"Content-Type": "application/json",
                 "Accept": "application/json, text/event-stream"})
    if SID:
        req.add_header("Mcp-Session-Id", SID)
    try:
        urllib.request.urlopen(req, timeout=10).read()
    except Exception:
        pass


def call_tool(name, args, id=10):
    res = rpc("tools/call", {"name": name, "arguments": args}, id=id)
    return res


def main():
    cmd = sys.argv[1] if len(sys.argv) > 1 else "initialize"
    if cmd == "initialize":
        r = rpc("initialize", {"protocolVersion": "2024-11-05", "capabilities": {},
                               "clientInfo": {"name": "cardboard-mcp", "version": "0"}})
        notify("notifications/initialized")
        print(json.dumps(r, indent=2)[:2000])
        return
    # ensure session
    rpc("initialize", {"protocolVersion": "2024-11-05", "capabilities": {},
                       "clientInfo": {"name": "cardboard-mcp", "version": "0"}})
    notify("notifications/initialized")
    if cmd == "screenshot":
        out = sys.argv[2]
        r = call_tool("take_snapshot", {"windowHandle": sys.argv[3] if len(sys.argv) > 3 else None})
        # image content: {"content":[{"type":"image","data":"<b64>","mimeType":"image/png"}]}
        content = r.get("result", {}).get("content", [])
        import base64
        for c in content:
            if c.get("type") == "image":
                open(out, "wb").write(base64.b64decode(c["data"]))
                print("wrote", out)
                return
        print("no image:", json.dumps(r)[:500])
    elif cmd == "call":
        name = sys.argv[2]
        args = json.loads(sys.argv[3]) if len(sys.argv) > 3 else {}
        r = call_tool(name, args)
        print(json.dumps(r, indent=2)[:4000])
    elif cmd == "raw":
        method = sys.argv[2]
        params = json.loads(sys.argv[3]) if len(sys.argv) > 3 else {}
        print(json.dumps(rpc(method, params), indent=2)[:4000])
    else:
        print("unknown cmd", cmd)


if __name__ == "__main__":
    main()
