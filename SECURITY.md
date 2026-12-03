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
- UDP ports 42069–42077 carry unauthenticated video, audio, telemetry, and
  control traffic. The driver binds 42070 (discovery/control) and 42074 (sensor
  intake) on all interfaces, so any host on the LAN can send to them. Only run
  on a trusted local network.
- The driver's settings control server (TCP 42075, protocol v2) is
  unauthenticated and binds all interfaces (`ControlServer.cpp`). Any LAN host
  that reaches it can read and change driver settings. Block it at the
  firewall if the PC is on an untrusted network.
- The MediaPipe sidecar (TCP 42073) binds `127.0.0.1` only.

Audio (see [docs/AUDIO.md](docs/AUDIO.md)) is unencrypted Opus over UDP:
PC system audio to the phone on 42076 and, only while the user has enabled
the phone microphone, the phone's microphone to the bridge on 42077. The
bridge accepts microphone datagrams only from the connected phone's IP
address, but that is not authentication: on an untrusted network, anyone who
can spoof that address can inject audio into the virtual microphone, and
anyone on the path can listen to both directions. The microphone is off by
default and the phone asks for the permission only when it is enabled.

On the PC, decoded microphone audio goes into a local virtual microphone
([docs/VIRTUAL_MIC.md](docs/VIRTUAL_MIC.md#security)). On Windows that is
VB-Audio's VB-CABLE: the bridge plays into "CABLE Input" like any media
player, through the standard Windows audio engine, and every application the
user runs can record "CABLE Output" (that is its purpose) and can also play
into "CABLE Input" itself. VB-CABLE is a shared cable, not an exclusive
device, so treat anything on it as visible to all local programs. Cardboard++
installs no driver and opens nothing besides the WASAPI stream. On Linux it
is a FIFO inside a `0700` directory owned by the bridge user.
