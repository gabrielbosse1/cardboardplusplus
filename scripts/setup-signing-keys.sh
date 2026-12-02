#!/usr/bin/env bash
# setup-signing-keys.sh: creates the Android signing keys and stores them as GitHub secrets.
#
# Generates the two Android signing keys (debug + release) with fully random
# passwords and stores them on GitHub as encrypted Actions secrets. The
# keystore files never enter the repo or chat; only their base64 form and
# passwords are uploaded, encrypted at rest, and materialized only on CI
# runners (.github/workflows/{gradle,release}.yml).
#
# Toolchain: uses `keytool` (JDK) when present; otherwise falls back to
# `openssl` to build PKCS12 keystores. Both produce a standard PKCS12 file
# that Gradle's signingConfig (storeType PKCS12) reads.
#
# Secrets written to GitHub:
#   CBPP_DEBUG_KEYSTORE_B64      base64 of the debug keystore
#   CBPP_DEBUG_STORE_PASSWORD    debug keystore password
#   CBPP_DEBUG_KEY_PASSWORD      debug key password
#   CBPP_RELEASE_KEYSTORE_B64    base64 of the release keystore
#   CBPP_RELEASE_STORE_PASSWORD  release keystore password
#   CBPP_RELEASE_KEY_ALIAS       release key alias
#   CBPP_RELEASE_KEY_PASSWORD    release key password
#
# Usage:
#   bash scripts/setup-signing-keys.sh                 # auto-detect repo
#   bash scripts/setup-signing-keys.sh --repo owner/name
#   bash scripts/setup-signing-keys.sh --dry-run       # print, do not upload
#
# Dependencies: bash, openssl, base64, gh (authenticated; not needed for
#   --dry-run), keytool (optional). OS: Linux or Git Bash (GNU base64 -w).
# Side effects: overwrites the seven repository secrets (rotates both keys:
#   APKs signed with the old release key can no longer be upgraded in place).
#   Keystores live only in a temp dir that is removed on exit.
# Working directory: any. Idempotent: NO (every run mints new keys).
set -euo pipefail

REPO=""
DRY_RUN=0
while [[ $# -gt 0 ]]; do
  case "$1" in
    --repo) REPO="${2:-}"; shift 2 ;;
    --dry-run) DRY_RUN=1; shift ;;
    -h|--help) sed -n '2,30p' "$0"; exit 0 ;;
    *) echo "Unknown argument: $1" >&2; exit 2 ;;
  esac
done

if [[ -z "$REPO" ]]; then
  origin="$(git remote get-url origin 2>/dev/null || true)"
  origin="${origin%.git}"
  if [[ "$origin" =~ ^https://github\.com/([^/]+)/([^/]+)$ ]]; then
    REPO="${BASH_REMATCH[1]}/${BASH_REMATCH[2]}"
  elif [[ "$origin" =~ ^git@github\.com:([^/]+)/([^/]+)$ ]]; then
    REPO="${BASH_REMATCH[1]}/${BASH_REMATCH[2]}"
  fi
fi
if [[ -z "$REPO" ]]; then
  echo "Could not resolve GitHub repo. Pass --repo owner/name." >&2
  exit 1
fi

DEBUG_ALIAS="androiddebugkey"
RELEASE_ALIAS="cardboardplusplus"
VALIDITY="${CBPP_RELEASE_KEY_VALIDITY:-10000}"

# Random password generator: hex chars from openssl rand (terminates cleanly).
random_password() {
  local len="${1:-24}"
  # 32 hex chars per 16 bytes; take the requested length.
  openssl rand -hex 16 | tr -d '\n' | cut -c1-"$len"
}

# --- pick a keystore generator -------------------------------------------------
gen_keystore() {
  # $1 = output path, $2 = alias, $3 = password, $4 = dname
  local out="$1" alias="$2" pw="$3" dname="$4"
  if command -v keytool >/dev/null 2>&1; then
    rm -f "$out"
    keytool -genkeypair \
      -keystore "$out" \
      -storetype PKCS12 \
      -alias "$alias" \
      -keyalg RSA \
      -keysize 2048 \
      -validity "$VALIDITY" \
      -storepass "$pw" \
      -keypass "$pw" \
      -dname "$dname"
  else
    command -v openssl >/dev/null 2>&1 || {
      echo "Neither keytool nor openssl found — install a JDK or openssl." >&2
      exit 1
    }
    local key="${out}.key" cert="${out}.crt"
    rm -f "$out" "$key" "$cert"
    # Self-signed cert + key, exported as PKCS12. The export password is the
    # store password; the key is protected by the same password.
    openssl req -x509 -newkey rsa:2048 -nodes \
      -keyout "$key" -out "$cert" \
      -days "$VALIDITY" -subj "/CN=$alias, O=CardboardPlusPlus, C=BR" \
      >/dev/null 2>&1
    openssl pkcs12 -export \
      -inkey "$key" -in "$cert" \
      -out "$out" -name "$alias" \
      -passout "pass:$pw" >/dev/null 2>&1
    rm -f "$key" "$cert"
  fi
  [[ -s "$out" ]] || { echo "Keystore generation failed: $out" >&2; exit 1; }
}

set_secret() {
  local name="$1" value="$2"
  if [[ "$DRY_RUN" == "1" ]]; then
    echo "  [dry-run] gh secret set $name --repo \"$REPO\" --value <redacted>"
    return
  fi
  # gh reads the value from stdin to avoid it appearing in process listings.
  printf '%s' "$value" | gh secret set "$name" --repo "$REPO"
  echo "  set $name"
}

echo "==> GitHub repo: $REPO"
echo "==> Generating debug + release keystores (random passwords)…"

WORK="$(mktemp -d)"
trap 'rm -rf "$WORK"' EXIT

DEBUG_PW="$(random_password)"
RELEASE_PW="$(random_password)"

gen_keystore "$WORK/debug.keystore" "$DEBUG_ALIAS" "$DEBUG_PW" "CN=androiddebugkey, O=CardboardPlusPlus, C=BR"
gen_keystore "$WORK/release.keystore" "$RELEASE_ALIAS" "$RELEASE_PW" "CN=CardboardPlusPlus Release, O=CardboardPlusPlus, C=BR"

DEBUG_B64="$(base64 -w 0 "$WORK/debug.keystore")"
RELEASE_B64="$(base64 -w 0 "$WORK/release.keystore")"

echo "==> Uploading secrets to GitHub (encrypted at rest):"
set_secret CBPP_DEBUG_KEYSTORE_B64 "$DEBUG_B64"
set_secret CBPP_DEBUG_STORE_PASSWORD "$DEBUG_PW"
set_secret CBPP_DEBUG_KEY_PASSWORD "$DEBUG_PW"
set_secret CBPP_RELEASE_KEYSTORE_B64 "$RELEASE_B64"
set_secret CBPP_RELEASE_STORE_PASSWORD "$RELEASE_PW"
set_secret CBPP_RELEASE_KEY_ALIAS "$RELEASE_ALIAS"
set_secret CBPP_RELEASE_KEY_PASSWORD "$RELEASE_PW"

cat <<EOF

Done. Both signing keys are stored on GitHub as encrypted Actions secrets.
The keystore files were generated in a temp dir and removed; they never entered
Git or chat. CI decodes the base64 onto the runner and signs with them.

Password preview (full values are in the GitHub secrets, not printed here):
  debug  store/key password: ${DEBUG_PW:0:4}… (${#DEBUG_PW} chars)
  release store/key password: ${RELEASE_PW:0:4}… (${#RELEASE_PW} chars)

Next: push this branch and open a PR; the workflows will sign with these keys.
EOF
