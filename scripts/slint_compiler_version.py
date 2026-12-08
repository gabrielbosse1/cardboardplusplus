#!/usr/bin/env python3
"""Pick a slint-compiler npm release for a given crate minor version.

Usage: slint_compiler_version.py <crate-minor> <npm-index.json>

Prefers the newest published stable release whose major.minor is at or below
the crate's, so the compiler never accepts syntax the pinned runtime rejects.
When nothing at or below exists, falls back to the oldest published release and
lets the caller warn about it.
"""
import json
import sys


def key(version):
    return tuple(int(part) for part in version.split("."))


def main():
    want = key(sys.argv[1])
    with open(sys.argv[2]) as handle:
        versions = [v for v in json.load(handle)["versions"] if "-" not in v]
    if not versions:
        return
    at_or_below = [v for v in versions if key(v)[:2] <= want]
    if at_or_below:
        print(max(at_or_below, key=key))
    else:
        print(min(versions, key=key))


if __name__ == "__main__":
    main()
