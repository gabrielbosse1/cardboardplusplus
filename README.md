# Cardboard++

![License](https://img.shields.io/github/license/gabrielbosse1/cardboardplusplus)
![Last Commit](https://img.shields.io/github/last-commit/gabrielbosse1/cardboardplusplus)

Cardboard++ turns an Android phone in a Google Cardboard viewer into a SteamVR headset.

Your PC renders the game, streams it over Wi-Fi as H.264, and the phone decodes it and shows it in the viewer. Head tracking comes from the phone's gyroscope, so looking around works like a real headset. There's also optional hand tracking that uses the phone camera, and a Bridge app on your PC that walks you through the whole setup.

I mainly develop and test on Windows, so that's the smoothest experience. Linux works but is experimental, and hand tracking is still getting tuned.

![Bridge main window](docs/images/missing-texture.png)
<!-- Image slot: screenshot of the Bridge with a phone connected. Stream tab open,
     showing the connected pill, the preview window and the fps counter. Around
     1100x600. File: docs/images/bridge-main.png -->

![Demo](docs/images/missing-texture.png)
<!-- Image slot: short looping GIF, around 10 seconds. Phone goes into the
     headset, stereo video appears, turning your head turns the view in SteamVR.
     Keep it under 10 MB. File: docs/images/demo.gif -->

## What it does

- Streams PCVR to your phone. The video goes straight from the SteamVR driver to the phone, so the Bridge never gets in the way.
- 6DoF head tracking using the phone's IMU.
- Hand tracking through the phone camera (experimental). Your hands can act as VR controllers.
- Xbox controller support, if you'd rather use a gamepad.
- Audio from the PC to the phone, and the phone microphone back to the PC as a virtual mic for recording apps.

## How it works

Three pieces:

- **Bridge** (PC): the setup hub. Installs the SteamVR driver for you, shows stream stats and a preview, tunes settings, and gives your phone a QR code to connect.
- **SteamVR driver** (PC): presents games to SteamVR and streams them to the phone.
- **Cardboard++ app** (phone): decodes the video, shows it in the viewer, and sends head and hand data back.

## Requirements

PC:

- Windows 10/11, or Linux (experimental)
- Steam with SteamVR (free)
- A Vulkan-capable GPU

Phone:

- Android 8.0 or newer
- A cardboard-style viewer that fits your phone

Network:

- PC and phone on the same Wi-Fi network. 5 GHz is much better than 2.4 GHz for the video stream.

## Install

Everything comes from the [latest release page](https://github.com/gabrielbosse1/cardboardplusplus/releases/latest). The Bridge installs the SteamVR driver for you, so the short version is: install the Bridge, open it, follow the wizard.

### Windows

One command in PowerShell, downloads and runs the latest Bridge installer:

```powershell
Invoke-RestMethod https://api.github.com/repos/gabrielbosse1/cardboardplusplus/releases/latest |
  ForEach-Object { $_.assets } |
  Where-Object name -eq 'CardboardBridge-Setup.exe' |
  ForEach-Object { Invoke-WebRequest $_.browser_download_url -OutFile "$env:USERPROFILE\Downloads\CardboardBridge-Setup.exe" }
& "$env:USERPROFILE\Downloads\CardboardBridge-Setup.exe"
```

Or just download `CardboardBridge-Setup.exe` by hand from the release page and run it. If you want a fully offline installer instead, there's also `CardboardPlusPlus-Setup.msi`.

### Linux

Download the `.tar.gz` from the [release page](https://github.com/gabrielbosse1/cardboardplusplus/releases/latest) and run the installer inside it:

```bash
tar -xzf CardboardPlusPlus-r*-linux-x86_64.tar.gz
cd CardboardPlusPlus-r*-linux-x86_64
./install.sh
```

The script installs your distro's packages (it will ask for sudo), then the driver, the Bridge, and the hand tracking runtime, and registers the driver with SteamVR.

There are also `.deb` (Debian/Ubuntu) and `.rpm` (Fedora) packages on the release page. After installing either one, run `cardboard-plusplus` to start the installer.

Linux needs X11, or a Wayland session SteamVR supports (KDE, Sway, Hyprland). GNOME Wayland is not supported by SteamVR itself. See [docs/LINUX_PORT.md](docs/LINUX_PORT.md) for the current status.

### Phone app

Get **Cardboard++** on your Android phone from the [latest release](https://github.com/gabrielbosse1/cardboardplusplus/releases/latest) (download the `cardboardplusplus-r*.apk`). Android may ask you to allow installs from unknown sources; that's normal for APKs.

The Bridge also shows a QR code on its General tab that points at the same download.

![QR setup](docs/images/missing-texture.png)
<!-- Image slot: screenshot of the Bridge QR-connect screen, cropped to a
     phone-shaped area. File: docs/images/qr-setup.png -->

## Using it

1. Start SteamVR at least once before installing anything, so it's set up.
2. Open the Bridge. On first launch it checks SteamVR, offers to install the driver, and shows the phone QR code.
3. Install the driver from the wizard (one click) and restart SteamVR when it asks.
4. Open the app on your phone. Make sure phone and PC are on the same Wi-Fi. The Bridge shows the phone as connected.
5. Put the phone in the viewer and launch a game in SteamVR.

The Bridge's Stream tab shows live framerate, bitrate, and a small preview of what the phone is receiving.

Hand tracking is optional. Turn it on in the Hand Tracking tab (the phone camera needs to see your hands), and set up gesture bindings in the Controls tab.

## Troubleshooting

- **Phone won't connect:** both devices need to be on the same network. Guest Wi-Fi and hotspot isolation will block it.
- **Video stutters:** lower the bitrate or FPS in the Stream tab. Moving to 5 GHz Wi-Fi helps more than anything else.
- **Linux issues:** check [docs/LINUX_PORT.md](docs/LINUX_PORT.md) for status, and [docs/LINUX_SETUP_GUIDE.md](docs/LINUX_SETUP_GUIDE.md) for details.
- **Something else:** open an [issue](https://github.com/gabrielbosse1/cardboardplusplus/issues) or start a [discussion](https://github.com/gabrielbosse1/cardboardplusplus/discussions). [docs/LLM_DEBUG_GUIDE.md](docs/LLM_DEBUG_GUIDE.md) explains how to read the logs.

## Contributing

- [CONTRIBUTING.md](CONTRIBUTING.md): how to build and test
- [ARCHITECTURE.md](ARCHITECTURE.md): components, data paths, ports
- [PROTOCOL.md](PROTOCOL.md): the wire protocols
- [AGENTS.md](AGENTS.md): full engineering reference

## License

[GPL v3.0](LICENSE). Third-party notices in [NOTICE](NOTICE).

The project links against FFmpeg (libavcodec, libavutil, libswscale), which includes libx264. Since libx264 is GPL v2+, the combined work is licensed under GPL v3.
