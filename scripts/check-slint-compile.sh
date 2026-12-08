#!/usr/bin/env bash
# Compile every .slint file with the standalone Slint compiler.
#
# The Rust build compiles the UI as a side effect of `cargo build`, which means
# a Slint error only surfaces after the whole workspace has resolved and
# compiled, and it surfaces as a panic inside a build script rather than as a
# readable diagnostic. This gate runs the compiler directly so a markup error
# fails in seconds with the real message and a file:line:column.
#
# The compiler binary comes from the npm package `slint-compiler`, which ships
# a prebuilt binary per platform. Only recent releases are published there, so
# the version is resolved as the newest published release whose major.minor is
# at or below the crate's, falling back to the oldest published release.
set -euo pipefail

REPO_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
UI_DIR="$REPO_ROOT/bridge/crates/cardboard-bridge/ui"
CARGO_TOML="$REPO_ROOT/bridge/Cargo.toml"
HERE="$REPO_ROOT/scripts"

WORK="$(mktemp -d)"
trap 'rm -rf "$WORK"' EXIT

WANT_MINOR="$(grep -oE '^slint = "[0-9]+\.[0-9]+' "$CARGO_TOML" | grep -oE '[0-9]+\.[0-9]+$' || true)"
if [ -z "$WANT_MINOR" ]; then
    echo "could not read the slint version from bridge/Cargo.toml" >&2
    exit 1
fi

if [ -z "${SLINT_VERSION:-}" ]; then
    curl -fsSL https://registry.npmjs.org/slint-compiler -o "$WORK/index.json"
    SLINT_VERSION="$(python3 "$HERE/slint_compiler_version.py" "$WANT_MINOR" "$WORK/index.json")"
fi
if [ -z "${SLINT_VERSION:-}" ]; then
    echo "no published slint-compiler at all" >&2
    exit 1
fi
COMPILER_MINOR="$(printf '%s' "$SLINT_VERSION" | cut -d. -f1-2)"
if [ "$COMPILER_MINOR" != "$WANT_MINOR" ]; then
    echo "::warning::slint-compiler $SLINT_VERSION is newer than the crate's $WANT_MINOR; a warning from it may not apply to the pinned runtime"
fi

COMPILER="${SLINT_COMPILER:-}"
if [ -z "$COMPILER" ] || [ ! -x "$COMPILER" ]; then
    HOST="$(uname -s)"
    case "$HOST" in
        MINGW*|MSYS*|CYGWIN*) HOST="Windows" ;;
    esac
    case "$HOST-$(uname -m)" in
        Linux-x86_64)   PKG="@slint-ui/slint-compiler-linux-x64-gnu" ;;
        Linux-aarch64)  PKG="@slint-ui/slint-compiler-linux-arm64-gnu" ;;
        Darwin-arm64)   PKG="@slint-ui/slint-compiler-darwin-arm64" ;;
        Windows-x86_64) PKG="@slint-ui/slint-compiler-win32-x64-msvc" ;;
        Windows-aarch64) PKG="@slint-ui/slint-compiler-win32-arm64-msvc" ;;
        *) echo "no prebuilt slint-compiler for $HOST-$(uname -m)" >&2; exit 1 ;;
    esac
    echo "fetching $PKG@$SLINT_VERSION"
    URL="https://registry.npmjs.org/$PKG/-/$(basename "$PKG")-$SLINT_VERSION.tgz"
    curl -fsSL "$URL" -o "$WORK/pkg.tgz"
    tar xzf "$WORK/pkg.tgz" -C "$WORK"
    COMPILER="$WORK/package/slint-compiler"
    # The Windows package ships slint-compiler.exe, which Git Bash can run
    # directly but does not find by the extensionless name.
    if [ ! -f "$COMPILER" ] && [ -f "$COMPILER.exe" ]; then
        COMPILER="$COMPILER.exe"
    fi
    chmod +x "$COMPILER"
fi
if [ ! -f "$COMPILER" ]; then
    echo "slint-compiler not found at $COMPILER" >&2
    exit 1
fi
if ! "$COMPILER" --version >/dev/null 2>&1; then
    echo "SKIP: the prebuilt slint-compiler does not run on this host" >&2
    exit 0
fi

# app.slint is the root: it imports every page, so compiling it compiles the
# whole graph including widgets, tokens and i18n.
echo "slint-compiler $SLINT_VERSION (crate wants $WANT_MINOR)"
set +e
"$COMPILER" -f rust "$UI_DIR/app.slint" -o "$WORK/app.rs" > "$WORK/diag.txt" 2>&1
STATUS=$?
set -e
# Strip ANSI so the log and the annotations are greppable.
sed 's/\x1b\[[0-9;]*m//g' "$WORK/diag.txt" > "$WORK/diag-clean.txt"
ERRORS="$(grep -cE '^error' "$WORK/diag-clean.txt" || true)"
grep -E '^(error|warning): ' -A4 "$WORK/diag-clean.txt" | head -200 || true
if [ "$STATUS" -ne 0 ] || [ "${ERRORS:-0}" -ne 0 ]; then
    if [ "${ERRORS:-0}" -eq 0 ]; then
        printf '::error::slint-compiler exited %s without an error line\n' "$STATUS"
    fi
    # The checks API keeps only a handful of annotations, so fold the whole
    # diagnostic into a few long lines instead of one per line.
    fold -w 3000 "$WORK/diag-clean.txt" | tail -6 | while IFS= read -r line; do
        printf '::error::%s\n' "$line"
    done
    exit 1
fi
echo "OK: every .slint file compiles"
