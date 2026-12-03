# Cardboard++

![License](https://img.shields.io/github/license/gabrielbosse1/cardboardplusplus)
![Last Commit](https://img.shields.io/github/last-commit/gabrielbosse1/cardboardplusplus)

> **This README is pending a complete rewrite.** The previous text was out of
> date and has been removed. Cardboard++ is a development-stage project (a
> SteamVR driver, a desktop Bridge app and an Android app that turn a Google
> Cardboard phone into a SteamVR headset); it is not ready for end users.

Until the rewrite lands, the current documentation is:

- [ARCHITECTURE.md](ARCHITECTURE.md): components, data paths and ports
- [PROTOCOL.md](PROTOCOL.md): wire, shared-memory and settings protocols
- [CONTRIBUTING.md](CONTRIBUTING.md): building, testing and contributing
- [docs/LINUX_SETUP_GUIDE.md](docs/LINUX_SETUP_GUIDE.md) and
  [docs/LINUX_PORT.md](docs/LINUX_PORT.md): Linux install and port status
- [docs/AUDIO.md](docs/AUDIO.md): PC → phone audio, phone microphone,
  network monitor and bandwidth management
- [docs/VIRTUAL_MIC.md](docs/VIRTUAL_MIC.md): the phone microphone as a PC
  recording device. Windows needs VB-Audio's VB-CABLE
  ([vb-cable.com](https://www.vb-cable.com/), donationware), Linux uses the
  running PipeWire/PulseAudio server
- [SECURITY.md](SECURITY.md): exposed ports and reporting vulnerabilities
- [AGENTS.md](AGENTS.md): full engineering reference

## License

[GNU General Public License v3.0](LICENSE). Third-party notices: [NOTICE](NOTICE).

This project links against FFmpeg (libavcodec, libavutil, libswscale), which includes libx264. Since libx264 is GPL v2+, the combined work is licensed under GPL v3.
