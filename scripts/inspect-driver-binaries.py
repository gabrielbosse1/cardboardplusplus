#!/usr/bin/env python3
"""Reports, as GitHub annotations, what a Windows driver binary can do.

Used by CI to compare virtual-microphone candidates from their actual release
binaries rather than their descriptions: for every .sys under the given
directories it lists the kernel imports that reveal a user-mode integration
interface (named device objects, symbolic links, sections) and the framework
the driver is built on (PortCls vs KMDF/ACX), plus named device strings.

Usage: python inspect-driver-binaries.py LABEL DIR [DIR...]
Requires: pefile (pip install pefile==2023.2.7).
"""
import pathlib
import re
import sys

import pefile

INTERESTING = {
    # user-mode reachable control paths
    "IoCreateDevice", "IoCreateDeviceSecure", "IoCreateSymbolicLink", "IoRegisterDeviceInterface",
    "ZwCreateSection", "ZwOpenSection", "ZwMapViewOfSection", "MmMapViewInSystemSpace",
    "ZwCreateNamedPipeFile", "ZwCreateEvent", "ZwOpenEvent",
    # frameworks
    "PcAddAdapterDevice", "PcInitializeAdapterDriver", "PcDispatchIrp", "PcNewPort",
    "WdfVersionBind", "WdfVersionUnbind",
}


def note(label: str, msg: str) -> None:
    print(f"::notice title={label}::{msg[:900]}")


def analyse(label: str, path: pathlib.Path) -> None:
    pe = pefile.PE(str(path))
    machine = hex(pe.FILE_HEADER.Machine)
    imports = {}
    for entry in getattr(pe, "DIRECTORY_ENTRY_IMPORT", []):
        dll = entry.dll.decode(errors="replace")
        names = [i.name.decode(errors="replace") for i in entry.imports if i.name]
        imports[dll] = names
    flat = {n for names in imports.values() for n in names}
    found = sorted(flat & INTERESTING)
    note(label, f"{path.name}: {path.stat().st_size} bytes, machine {machine}, imports from {', '.join(sorted(imports))}")
    note(label, f"{path.name}: integration-relevant imports: {', '.join(found) or 'none'}")
    sec_dir = pe.OPTIONAL_HEADER.DATA_DIRECTORY[pefile.DIRECTORY_ENTRY["IMAGE_DIRECTORY_ENTRY_SECURITY"]]
    note(label, f"{path.name}: embedded Authenticode blob: {sec_dir.Size} bytes")
    data = path.read_bytes()
    wide = re.findall(rb"(?:[\x20-\x7e]\x00){6,}", data)
    strings = {w.decode("utf-16le") for w in wide}
    devices = sorted(s for s in strings if s.startswith(("\\Device\\", "\\DosDevices\\", "\\??\\", "\\BaseNamedObjects", "\\Sessions\\")))
    sddl = sorted(s for s in strings if s.startswith("D:P"))
    note(label, f"{path.name}: named device/object strings: {', '.join(devices) or 'none'}; SDDL strings: {', '.join(sddl) or 'none'}")


def main() -> int:
    label = sys.argv[1]
    seen = 0
    for root in sys.argv[2:]:
        for sys_file in sorted(pathlib.Path(root).rglob("*.sys")):
            analyse(f"{label} {sys_file.parent.name}", sys_file)
            seen += 1
    if seen == 0:
        print(f"::error::{label}: no .sys files found under {sys.argv[2:]}")
        return 1
    return 0


if __name__ == "__main__":
    sys.exit(main())
