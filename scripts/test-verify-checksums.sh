#!/usr/bin/env bash
# #513: drive verify-checksums.sh with synthetic directories, including the cases that MUST fail.
#
# The guard runs in release.yml only on a tag push or a workflow_dispatch, so its logic is tested
# here, in CI's ordinary `test` job, where it cannot rot unnoticed until the next release. Each case
# asserts the exit status AND that the message names the offending file.
set -uo pipefail
cd "$(dirname "$0")/.." || exit 1
GUARD=scripts/verify-checksums.sh
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
fails=0

hash_of() {
  if command -v sha256sum >/dev/null 2>&1; then sha256sum "$1" | awk '{print $1}'; else shasum -a 256 "$1" | awk '{print $1}'; fi
}

check() { # name expected_status pattern_that_must_appear
  local name="$1" want="$2" pattern="${3:-}"
  local out status
  out=$(bash "$GUARD" "$tmp/dist" 2>&1)
  status=$?
  if [ "$status" -ne "$want" ]; then
    echo "FAIL [$name]: expected exit $want, got $status"
    echo "$out" | sed 's/^/    /'
    fails=1
    return
  fi
  if [ -n "$pattern" ] && ! grep -qF -- "$pattern" <<<"$out"; then
    echo "FAIL [$name]: output does not mention '$pattern'"
    echo "$out" | sed 's/^/    /'
    fails=1
    return
  fi
  echo "ok   [$name]"
}

# Three assets and a correct SHA256SUMS over all of them, in sha256sum's text format.
reset() {
  rm -rf "$tmp/dist"
  mkdir -p "$tmp/dist"
  echo linux >"$tmp/dist/iris-interop-dev-linux-x64"
  echo windows >"$tmp/dist/iris-interop-dev-windows-x64.exe"
  echo '{"bomFormat":"CycloneDX"}' >"$tmp/dist/iris-interop-dev-0.0.0.cdx.json"
  : >"$tmp/sums"
  for f in iris-interop-dev-0.0.0.cdx.json iris-interop-dev-linux-x64 iris-interop-dev-windows-x64.exe; do
    printf '%s  %s\n' "$(hash_of "$tmp/dist/$f")" "$f" >>"$tmp/sums"
  done
  cp "$tmp/sums" "$tmp/dist/SHA256SUMS"
}

# 1. POSITIVE control: without it, a guard that always failed would satisfy every case below.
reset
check "every file covered and correct" 0 "all 3 file(s) in"

# 2. One asset's bytes changed after hashing -> fail, naming it.
reset
echo tampered >>"$tmp/dist/iris-interop-dev-linux-x64"
check "a changed asset" 1 "iris-interop-dev-linux-x64 hashes to"

# 3. An asset with no line: `sha256sum -c` alone passes this.
reset
grep -v 'cdx.json' "$tmp/sums" >"$tmp/dist/SHA256SUMS"
check "an unhashed asset" 1 "iris-interop-dev-0.0.0.cdx.json is in"

# 4. A line for a file that is not there.
reset
rm "$tmp/dist/iris-interop-dev-windows-x64.exe"
check "a listed file that is missing" 1 "iris-interop-dev-windows-x64.exe is listed in SHA256SUMS but is not in"

# 5. The same file listed twice.
reset
head -1 "$tmp/sums" >>"$tmp/dist/SHA256SUMS"
check "a duplicate line" 1 "is listed more than once"

# 6. A line in another format (BSD `shasum` tag style) is reported as malformed, not as unlisted.
reset
printf 'SHA256 (iris-interop-dev-linux-x64) = %s\n' "$(hash_of "$tmp/dist/iris-interop-dev-linux-x64")" >>"$tmp/dist/SHA256SUMS"
check "a malformed line" 1 "malformed line in SHA256SUMS"

# 7. No SHA256SUMS at all.
reset
rm "$tmp/dist/SHA256SUMS"
check "no SHA256SUMS" 1 "SHA256SUMS does not exist"

# 8. Nothing to cover: must not pass vacuously.
rm -rf "$tmp/dist"
mkdir -p "$tmp/dist"
: >"$tmp/dist/SHA256SUMS"
check "nothing to cover" 1 "holds no files besides SHA256SUMS"

if [ "$fails" -ne 0 ]; then
  echo "verify-checksums.sh: some cases FAILED"
  exit 1
fi
echo "verify-checksums.sh: all cases passed"
