# Product

<!-- impeccable:product-schema 1 -->

## Platform

adaptive

## Users

- **Primary:** Anyone with a Google Cardboard headset and a gaming PC running SteamVR. Ranges from complete "normies" who need guided setup to experienced developers and VR tinkerers who want a skip button.
- **Secondary:** Developers building VR projects on a cheap, open, hackable platform.

## Product Purpose

Cardboard++ brings high-end VR features (camera hand tracking with a full finger skeleton, SteamVR compatibility) to the cheapest VR hardware: Google Cardboard. The desktop app (Cardboard++) is the installer, hub, and control plane for the entire system. It walks first-time users through setup, installs the driver and app, and lives as the ongoing monitoring and settings surface.

## Positioning

Cardboard++ is the only open-source, full-package solution that turns Google Cardboard into a SteamVR-compatible VR system with hand and finger tracking. Alternatives like ALVR or Vridge mirror screens; Cardboard++ is a complete product with a desktop hub, SteamVR driver, and Android app working together — one install, everything works (goal; today it is development-only, see Constraints below).

## Operating Context

- User has a gaming PC (Windows; Linux is experimental) with SteamVR installed, a Google Cardboard headset, and an Android phone.
- First-time flow: download via QR code → installer → guided walkthrough (install driver, launch SteamVR, connect phone).
- Ongoing use: Cardboard++ desktop app stays open as the hub — monitoring connection status, adjusting stream/tracking settings, viewing diagnostics.
- Developer flow: skip the walkthrough, go straight to the hub.

## Capabilities and Constraints

Implementation status (details in `ARCHITECTURE.md`):

- Implemented: SteamVR driver (C++ DLL / .so) composes, encodes H.264 and streams to the phone over UDP.
- Implemented: Android app decodes H.264, renders VR with Cardboard lens distortion, sends rotation telemetry and camera JPEGs.
- Implemented: desktop hub (Rust + Slint) installs the driver/APK, monitors the system and edits settings. The driver owns and persists the stream settings (protocol v2, TCP 42075); the hub is their client.
- Implemented: hand tracking via MediaPipe on the Bridge (TCP sidecar); the driver publishes two hand devices with pose and a 31-bone finger skeleton.
- Not implemented: gesture buttons. Controls-tab bindings are saved locally and not sent to the driver.
- Planned: Xbox-compatible gamepads (connected to the phone or the PC) and hand gestures, both mapped through configurable bindings to emulated Meta Quest controllers and usable at the same time. See `docs/PROJECT_VISION.md`, "Input: controllers and gestures (planned)".
- Not implemented: audio (none in any component), automatic adaptive bitrate, 6DoF positional tracking.
- Experimental: Linux (see `docs/LINUX_PORT.md`).
- Video stays on UDP. Shared memory carries driver telemetry to the hub.
- Not yet ready for end users; installers exist (Windows Inno Setup/MSI, Linux scripts and packages) but the project is development-stage.

## Brand Commitments

- Name: Cardboard++ (final, not changing)
- Logo: `logo.png` in repo root

## Evidence on Hand

- `logo.png` — product logo
- `docs/PROJECT_VISION.md` — product vision; `ARCHITECTURE.md` — current implementation
- Working prototype: Bridge UI, SteamVR driver, Android app

## Product Principles

1. **The hub is the product.** Cardboard++ (the desktop app) owns everything — installs, settings, monitoring, the on/off switch. No feature is done until it works from the hub.
2. **Stream and tracking ship together.** Hand/finger tracking and video streaming always activate together. A stream with no tracking is not a working feature.
3. **Guide the normie, skip for the expert.** First-time users get a walkthrough. Experienced users get a skip button. No forced paths.
4. **Open and hackable.** GPL-licensed, community-driven. Every component is inspectable and modifiable.
5. **Cheap VR should feel premium.** The UX should be polished, not "good enough for a hack." Dark theme default, light theme option, clean layout.

## Controls input refinement

The Controls surface remains an Operate-mode desktop task surface. Independent
capacitive curl and Full hand capabilities share always-on bindings. Desktop
mock tests and CI Slint captures are evidence, not hardware validation. Preserve
the existing tokens, icons, app identity, EN/PT localization and unrelated tabs.
