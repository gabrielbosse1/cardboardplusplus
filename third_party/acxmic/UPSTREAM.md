# Upstream

* Project: acxmic, virtual microphone driver (KMDF + ACX) by Nezucloud
* Repository: https://github.com/nezucloud/acxmic (previously published as
  NezucloudResearch/acxmic; GitHub redirects the old name)
* Pinned commit: `22db6c4` (2026-10-09, "Test tool: record another process's
  bursts and time a virtual audio cable")
* Licence: MIT (`LICENSE`); parts derived from Microsoft's ACX audio samples
  under MS-PL (`THIRD_PARTY_NOTICES.md`)

## Local changes

Only identifiers and strings, so the driver can coexist with upstream builds
and carries this project's names. Driver logic, ring buffer, IOCTLs and SDDL
match upstream.

| File | Change |
|---|---|
| `driver/driver.cpp` | `\Device\PadDisplayMic` → `\Device\CbppPhoneMic`, `\DosDevices\Global\PadDisplayMic` → `\DosDevices\Global\CbppPhoneMic` (and the matching comment) |
| `include/padmic_public.h` | `PADMIC_USER_PATH` → `\\.\CbppPhoneMic` |
| `driver/padmic.inx` | hardware ID `ROOT\CbppPhoneMic`; provider "Cardboard++ Project"; device "Cardboard++ Virtual Microphone"; endpoint "Cardboard++ Phone Microphone" |
| `README.md`, `SECURITY.md`, `docs/SIGNING.md` | names and install paths adapted to Cardboard++ |

To re-check: clone upstream at the pinned commit and `diff -r` it against
this directory. Only the files above differ.
