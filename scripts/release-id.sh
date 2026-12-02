#!/usr/bin/env bash
# release-id.sh: the authoritative Cardboard++ commit number and release identity.
#
# Purpose
#   Computes <commit_number> for a commit and the human-facing identity built
#   from it. This is the single definition used by .github/workflows/release.yml
#   and documented in AGENTS.md ("Version naming").
#
#   <commit_number> = git rev-list --count <rev>
#     the number of commits reachable from <rev> (all parents, full history).
#     It matches every existing r<N> tag (r116 ... r294).
#
#   identity        = r<commit_number>   (--kind release, default)
#                     d<commit_number>   (--kind debug: debug / pre-release)
#   release title   = "<identity> (<short_sha>)"
#
# Usage
#   scripts/release-id.sh [--kind release|debug] [--rev <rev>] [--github-output]
#
# Inputs
#   --kind           release (default) or debug.
#   --rev            commit to describe (default HEAD).
#   --github-output  also append the key=value lines to "$GITHUB_OUTPUT".
#   Run from anywhere: git is invoked against the repository that contains
#   this script.
#
# Output (stdout, one key=value per line)
#   count=<commit_number>
#   sha=<full 40-char SHA>
#   short_sha=<abbreviated SHA>
#   id=<r|d><commit_number>
#   title=<id> (<short_sha>)
#
# Failure
#   Exits 2 with a message on stderr, printing nothing on stdout, when the
#   number cannot be determined honestly: git missing, not a git checkout,
#   unknown revision, or a shallow clone (its count would be wrong). There is
#   deliberately no fallback (no date, no default number).
#
# Dependencies: bash, git.  OS: Linux, macOS, Git Bash on Windows.
# Side effects: none, apart from appending to $GITHUB_OUTPUT with
# --github-output. Idempotent: same commit gives the same output.
set -euo pipefail

kind="release"
rev="HEAD"
github_output=0

die() { echo "release-id: $*" >&2; exit 2; }

while [ $# -gt 0 ]; do
    case "$1" in
        --kind) [ $# -ge 2 ] || die "--kind needs a value"; kind="$2"; shift 2 ;;
        --rev) [ $# -ge 2 ] || die "--rev needs a value"; rev="$2"; shift 2 ;;
        --github-output) github_output=1; shift ;;
        -h|--help) sed -n '2,42p' "${BASH_SOURCE[0]}"; exit 0 ;;
        *) die "unknown argument: $1" ;;
    esac
done

case "$kind" in
    release) prefix="r" ;;
    debug) prefix="d" ;;
    *) die "--kind must be 'release' or 'debug' (got '$kind')" ;;
esac

command -v git >/dev/null 2>&1 || die "git is not installed; the commit number cannot be determined"
root="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
git -C "$root" rev-parse --git-dir >/dev/null 2>&1 \
    || die "$root is not a git checkout; the commit number cannot be determined"
[ "$(git -C "$root" rev-parse --is-shallow-repository)" = "false" ] \
    || die "shallow clone: commit count would be wrong (run 'git fetch --unshallow' or check out with fetch-depth: 0)"
sha="$(git -C "$root" rev-parse --verify --quiet "${rev}^{commit}")" \
    || die "unknown revision '$rev'"
count="$(git -C "$root" rev-list --count "$sha")"
short_sha="$(git -C "$root" rev-parse --short "$sha")"
id="${prefix}${count}"

out="count=${count}
sha=${sha}
short_sha=${short_sha}
id=${id}
title=${id} (${short_sha})"

echo "$out"
if [ "$github_output" -eq 1 ]; then
    [ -n "${GITHUB_OUTPUT:-}" ] || die "--github-output given but GITHUB_OUTPUT is not set"
    echo "$out" >> "$GITHUB_OUTPUT"
fi
