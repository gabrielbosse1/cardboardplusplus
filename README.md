# Cardboard++

![Cardboard++](docs/images/missing-texture.png)
<!-- PLACEHOLDER: hero image. A 1280x640 banner showing the Bridge UI on the left
     and the phone-in-headset result on the right. Until then the missing-texture
     icon shows. File: docs/images/hero.png -->

Turn any **Google Cardboard**-compatible phone into a **SteamVR headset**. Cardboard++
streams PCVR to your phone, tracks your head with the phone's gyroscope, decodes
video on the phone itself, and can track your hands with the phone's camera. No
Quest, no base stations, no extra hardware beyond the cardboard viewer you already own.

<!-- PLACEHOLDER: GIF, ~10 s looping: put the phone in the headset → stereo video
     appears → turning your head turns the VR view. File: docs/images/demo.gif -->
![Demo](docs/images/missing-texture.png)

> **Status:** actively developed. The **Windows** experience is the polished one;
> the **Linux** port works but is experimental (see
> [Linux install](#linux)). Hand tracking is experimental and its tuning is still
> being refined.

## What you get

- **Stereo PCVR on your phone** — the PC renders the game, encodes H.264, and
  streams it straight to the phone. Video never passes through the desktop hub.
- **6DoF head tracking** — the phone's IMU drives the SteamVR HMD pose in real time.
- **Hand tracking** — the phone's camera feeds hand-pose detection on your PC;
  hands can act as VR controllers. *(experimental)*
- **Xbox controller support** — use a gamepad as the VR controller.
- **The Bridge** — a desktop app that guides you through setup: it installs the
  SteamVR driver for you, shows live stream stats, a video preview, hand-tracking
  tuning, and gives your phone a QR code to connect.
- **PC audio to the phone + phone microphone to the PC** — including a virtual
  microphone so apps on your PC can record your voice through the headset.

## How it works

Three parts work together:

| Part | What it does | Where it runs |
|------|--------------|----------------|
| **Bridge** | The setup hub: installs everything, shows status, tunes settings | Your PC |
| **SteamVR driver** | Presents games to SteamVR and streams them to the phone | Your PC (inside SteamVR) |
| **Cardboard++ app** | Decodes the video, shows it in the viewer, sends head + hand data | Your Android phone |

<!-- PLACEHOLDER: diagram, ~900x400: PC (SteamVR → driver → UDP video) ⇄ phone
     (app → viewer), with the Bridge alongside sending settings. Simple boxes and
     arrows; direction labels on each arrow. File: docs/images/how-it-works.png -->
![How it works](docs/images/missing-texture.png)

## Requirements

**PC**

- Windows 10/11 (recommended) or Linux (experimental)
- [Steam](https://store.steampowered.com/) with [SteamVR](https://store.steampowered.com/app/250820/) (free)
- A Vulkan-capable GPU

**Phone**

- Any Android phone with **Android 8.0+**
- Google Play Services / Cardboard SDK support (the app uses the standard Cardboard renderer)
- A cardboard-style viewer (the official Google Cardboard ones, or any clone that fits a phone)

**Network**

- PC and phone on the **same Wi-Fi network** (5 GHz strongly recommended for smooth video)

## Install

Everything you download is on the [latest release page](https://github.com/gabrielbosse1/cardboardplusplus/releases/latest).
The Bridge can install the SteamVR driver for you, so on both platforms the short
version is: **install the Bridge → open it → follow the wizard.**

### Windows

**Option A — one command (PowerShell).** Downloads and runs the latest Bridge
installer for you:

```powershell
Invoke-RestMethod https://api.github.com/repos/gabrielbosse1/cardboardplusplus/releases/latest |
  ForEach-Object { $_.assets } |
  Where-Object name -eq 'CardboardBridge-Setup.exe' |
  ForEach-Object { Invoke-WebRequest $_.browser_download_url -OutFile "$env:USERPROFILE\Downloads\CardboardBridge-Setup.exe" }
& "$env:USERPROFILE\Downloads\CardboardBridge-Setup.exe"
```

**Option B — download by hand.** Grab `CardboardBridge-Setup.exe` from the
[latest release](https://github.com/gabrielbosse1/cardboardplusplus/releases/latest)
and run it. Prefer a fully offline installer? Download `CardboardPlusPlus-Setup.msi`
instead (same thing, everything embedded).

### Linux

Download the latest `.tar.gz` from the
[release page](https://github.com/gabrielbosse1/cardboardplusplus/releases/latest)
and run its installer:

```bash
# from the folder you downloaded it into
tar -xzf CardboardPlusPlus-r*-linux-x86_64.tar.gz
cd CardboardPlusPlus-r*-linux-x86_64
./install.sh
```

`install.sh` installs your distro's packages (it will ask for sudo), the driver,
the Bridge, and the hand-tracking runtime, then registers the driver with SteamVR.

> Linux support is **experimental**: it builds, installs and runs on the hosts we
> test, but has not been verified end-to-end with a phone and HMD everywhere.
> SteamVR on Linux wants X11 or KDE/Sway/Hyprland Wayland — **GNOME Wayland is
> not supported by SteamVR**. Details: [docs/LINUX_PORT.md](docs/LINUX_PORT.md).

Prefer a package? The same release also ships `.deb` (Debian/Ubuntu) and
`.rpm` (Fedora) packages; after installing either, run `cardboard-plusplus` to
start the installer.

### The phone app

Install **Cardboard++** on your Android phone:

- **Direct APK:** [cardboardplusplus APK (latest release)](https://github.com/gabrielbosse1/cardboardplusplus/releases/latest) — download `cardboardplusplus-r*.apk`, enable *"install from unknown sources"* if Android asks, and open it.
- The Bridge shows a **QR code** on its General tab that points at the same place.

<!-- PLACEHOLDER: screenshot, ~300x600 phone-shaped: the QR-connect screen of the
     Bridge. File: docs/images/qr-setup.png -->
![QR setup](docs/images/missing-texture.png)

## Using it

1. **Start SteamVR** (make sure it's running at least once before installing).
2. **Open the Bridge.** On first launch it walks you through setup: it checks
   SteamVR, offers to install the SteamVR driver, and shows the phone-app QR code.
3. **Install the driver from the wizard** (one click) and restart SteamVR when it asks.
4. **Open the app on your phone** while you and the PC are on the same Wi-Fi.
   The Bridge lights up when the phone connects.
5. **Put the phone in the viewer** and launch any SteamVR game. The Bridge's
   Stream tab shows live framerate, bitrate and a preview window of what the
   phone sees.

<!-- PLACEHOLDER: screenshot, ~1100x600: the Bridge main window, Stream tab open,
     showing connected status + preview + fps. File: docs/images/bridge-main.png -->
![Bridge main window](docs/images/missing-texture.png)

Hand tracking is optional: enable it on the Bridge's **Hand Tracking** tab
(the phone camera must be able to see your hands). Controller-style input from
hand gestures is set up on the **Controls** tab.

## Troubleshooting

- **Phone not connecting:** both devices must be on the same network (not guest
  Wi-Fi, not a mobile hotspot isolation). Try 5 GHz.
- **Stuttering video:** lower bitrate/FPS in the Bridge's Stream tab; 5 GHz Wi-Fi
  helps more than anything else.
- **Linux:** read [docs/LINUX_PORT.md](docs/LINUX_PORT.md) for the current status
  and [docs/LINUX_SETUP_GUIDE.md](docs/LINUX_SETUP_GUIDE.md) for details.
- **Anything else:** open an [issue](https://github.com/gabrielbosse1/cardboardplusplus/issues),
  or start a [discussion](https://github.com/gabrielbosse1/cardboardplusplus/discussions).
  Logs live in the Bridge (Debug tab) and at
  [docs/LLM_DEBUG_GUIDE.md](docs/LLM_DEBUG_GUIDE.md) explains how to read them.

## For contributors

- [CONTRIBUTING.md](CONTRIBUTING.md) — how to build and test
- [ARCHITECTURE.md](ARCHITECTURE.md) — components, data paths, ports
- [PROTOCOL.md](PROTOCOL.md) — the wire protocols
- [AGENTS.md](AGENTS.md) — full engineering reference

## License

[GNU General Public License v3.0](LICENSE). Third-party notices: [NOTICE](NOTICE).

This project links against FFmpeg (libavcodec, libavutil, libswscale), which includes libx264. Since libx264 is GPL v2+, the combined work is licensed under GPL v3.
