# Security Policy

## Supported Versions

Only the latest `master` is supported with security updates.

## Reporting a Vulnerability

Do not open a public issue for vulnerabilities. Use GitHub's private
vulnerability reporting (Security tab → Report a vulnerability) so details
stay private until a fix is available.

## Design Notes

Cardboard++ is a LAN-local system with no authentication on its internal
channels:

- The bridge REST API (`127.0.0.1:8567`) binds localhost only — do not expose
  it to the network.
- UDP ports 42069–42074 carry unauthenticated video, telemetry, and control
  traffic. The driver binds 42070 (discovery/control) and 42074 (sensor
  intake) on all interfaces, so any host on the LAN can send to them. Only run
  on a trusted local network.
- The driver's settings control server (TCP 42075, protocol v2) is
  unauthenticated and binds all interfaces (`ControlServer.cpp`). Any LAN host
  that reaches it can read and change driver settings. Block it at the
  firewall if the PC is on an untrusted network.
- The MediaPipe sidecar (TCP 42073) binds `127.0.0.1` only.

Nothing in the project carries audio.
