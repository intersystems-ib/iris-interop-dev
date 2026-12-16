#!/usr/bin/env bash
# #513: verify the release SBOM before it is published.
#
# An SBOM that parses is not an SBOM that is right. The failures that matter all look like a valid
# file: an SBOM of the wrong crate, of the previous version, or of one platform only (a host-target
# SBOM made on the Linux runner leaves out every Windows-only crate in the .exe). A reviewer reads
# what is ABSENT from it as "not in the binary", so a missing crate is this repo's house bug: a
# failure answered with a negative fact. So this checks against two independent sources:
#
#   completeness:   every crate `cargo tree` places in the binary is listed in the SBOM
#   no invention:   every crate the SBOM lists is in Cargo.lock, at that version
#
# The two are not the same set. The SBOM also lists some crates that `cargo tree` does not place in
# the binary; all of them are in Cargo.lock (measured on v0.32.0). That over-listing is visible to a
# reader and is not checked here. Under-listing is not visible, which is why completeness is.
#
# Usage:   verify-sbom.sh <sbom.json> <crate-name> <version> <expected-list> <Cargo.lock>
#
# <expected-list> holds one "name@version" per line, as produced by:
#   cargo tree --locked -p <crate> --target all -e normal,build --prefix none --format '{p}' \
#     | awk '{print $1"@"$2}' | sed 's/@v/@/' | sort -u
#
# Taking the expected list as a FILE is what makes this testable without a release:
# scripts/test-verify-sbom.sh drives it with synthetic inputs, including the cases that must fail.
set -euo pipefail

sbom="${1:?usage: verify-sbom.sh <sbom.json> <crate-name> <version> <expected-list> <Cargo.lock>}"
crate="${2:?usage: verify-sbom.sh <sbom.json> <crate-name> <version> <expected-list> <Cargo.lock>}"
version="${3:?usage: verify-sbom.sh <sbom.json> <crate-name> <version> <expected-list> <Cargo.lock>}"
expected="${4:?usage: verify-sbom.sh <sbom.json> <crate-name> <version> <expected-list> <Cargo.lock>}"
lock="${5:?usage: verify-sbom.sh <sbom.json> <crate-name> <version> <expected-list> <Cargo.lock>}"

for f in "$sbom" "$expected" "$lock"; do
  if [ ! -f "$f" ]; then
    echo "::error::'$f' does not exist"
    exit 1
  fi
done

if ! jq -e . "$sbom" >/dev/null 2>&1; then
  echo "::error::$sbom is not valid JSON"
  exit 1
fi

format=$(jq -r '.bomFormat // ""' "$sbom")
if [ "$format" != "CycloneDX" ]; then
  echo "::error::$sbom has bomFormat '$format', not CycloneDX"
  exit 1
fi

root_name=$(jq -r '.metadata.component.name // ""' "$sbom")
root_version=$(jq -r '.metadata.component.version // ""' "$sbom")
if [ "$root_name" != "$crate" ] || [ "$root_version" != "$version" ]; then
  echo "::error::$sbom describes '$root_name@$root_version', but this release is '$crate@$version'"
  exit 1
fi

tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
jq -r '.components[]? | "\(.name)@\(.version)"' "$sbom" | LC_ALL=C sort -u >"$tmp/listed"
# The root is metadata.component, not a component, so it is taken out of the expected set.
grep -vxF "$crate@$version" "$expected" | LC_ALL=C sort -u >"$tmp/expected" || true
awk '/^name = /{n=$3} /^version = /{v=$3; gsub(/"/,"",n); gsub(/"/,"",v); print n"@"v}' "$lock" \
  | LC_ALL=C sort -u >"$tmp/lock"

# POSITIVE CONTROLS, before any comparison. An empty expected list makes completeness vacuously
# true, an SBOM with no components makes "no invention" vacuously true, and a Cargo.lock the awk
# above could not read makes every component look invented.
n_listed=$(wc -l <"$tmp/listed" | tr -d ' ')
n_expected=$(wc -l <"$tmp/expected" | tr -d ' ')
n_lock=$(wc -l <"$tmp/lock" | tr -d ' ')
echo "SBOM lists $n_listed component(s); cargo tree expects $n_expected; Cargo.lock has $n_lock package(s)"
if [ "$n_expected" -eq 0 ]; then
  echo "::error::the expected list is empty, so completeness would pass without checking anything"
  exit 1
fi
if [ "$n_listed" -eq 0 ]; then
  echo "::error::$sbom lists no components"
  exit 1
fi
if [ "$n_lock" -eq 0 ]; then
  echo "::error::no packages read from $lock"
  exit 1
fi

bad=0
missing=$(LC_ALL=C comm -23 "$tmp/expected" "$tmp/listed")
if [ -n "$missing" ]; then
  while IFS= read -r m; do echo "::error::$m is in the binary (cargo tree) but NOT in the SBOM"; done <<<"$missing"
  bad=1
fi
invented=$(LC_ALL=C comm -23 "$tmp/listed" "$tmp/lock")
if [ -n "$invented" ]; then
  while IFS= read -r m; do echo "::error::$m is in the SBOM but NOT in Cargo.lock"; done <<<"$invented"
  bad=1
fi
if [ "$bad" -ne 0 ]; then
  exit 1
fi
echo "SBOM ok: $crate@$version, every cargo-tree crate listed, every listed crate in Cargo.lock"
