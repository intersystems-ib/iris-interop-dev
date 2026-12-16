#!/usr/bin/env bash
# #513: verify that <dir>/SHA256SUMS covers every other file in <dir>, exactly once, with the right hash.
#
# `sha256sum -c` alone checks only the lines that are THERE. A file nobody hashed is not reported,
# so a SHA256SUMS written before the SBOM was downloaded, or one that lost a line, verifies clean
# while a published asset has no checksum at all. So coverage is checked first, in both directions,
# and then every hash.
#
# release.yml runs this twice: in the `checksums` job right after writing the file, and in the
# `release` job on the downloaded copies just before they are uploaded, which is what ties the
# hashes to the bytes actually published.
#
# Usage:   verify-checksums.sh <dir>
#
# scripts/test-verify-checksums.sh drives this with synthetic directories, including the cases that
# must fail.
set -euo pipefail

dir="${1:?usage: verify-checksums.sh <dir>}"
sums="$dir/SHA256SUMS"

if [ ! -d "$dir" ]; then
  echo "::error::'$dir' does not exist"
  exit 1
fi
if [ ! -f "$sums" ]; then
  echo "::error::$sums does not exist"
  exit 1
fi

hash_of() {
  if command -v sha256sum >/dev/null 2>&1; then
    sha256sum "$1" | awk '{print $1}'
  else
    shasum -a 256 "$1" | awk '{print $1}'
  fi
}

tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT

(cd "$dir" && find . -maxdepth 1 -type f ! -name SHA256SUMS | sed 's|^\./||' | LC_ALL=C sort) >"$tmp/files"

# POSITIVE CONTROL: with nothing to cover, every check below passes vacuously.
n_files=$(wc -l <"$tmp/files" | tr -d ' ')
if [ "$n_files" -eq 0 ]; then
  echo "::error::'$dir' holds no files besides SHA256SUMS, so this check would pass without verifying anything"
  exit 1
fi

bad=0
# Every line must be "<64 hex>  <name>" (sha256sum's text mode). A line in any other shape would be
# skipped by the name extraction below and read as "not listed", which names the wrong problem.
if grep -nvE '^[0-9a-f]{64}  [^ /]+$' "$sums" >"$tmp/malformed"; then
  while IFS= read -r l; do echo "::error::malformed line in SHA256SUMS: $l"; done <"$tmp/malformed"
  bad=1
fi
sed -E 's/^[0-9a-f]{64}  //' "$sums" | LC_ALL=C sort >"$tmp/listed_all"
LC_ALL=C sort -u "$tmp/listed_all" >"$tmp/listed"

dups=$(LC_ALL=C uniq -d "$tmp/listed_all")
if [ -n "$dups" ]; then
  while IFS= read -r d; do echo "::error::$d is listed more than once in SHA256SUMS"; done <<<"$dups"
  bad=1
fi
unhashed=$(LC_ALL=C comm -23 "$tmp/files" "$tmp/listed")
if [ -n "$unhashed" ]; then
  while IFS= read -r u; do echo "::error::$u is in $dir but has NO line in SHA256SUMS"; done <<<"$unhashed"
  bad=1
fi
orphans=$(LC_ALL=C comm -13 "$tmp/files" "$tmp/listed")
if [ -n "$orphans" ]; then
  while IFS= read -r o; do echo "::error::$o is listed in SHA256SUMS but is not in $dir"; done <<<"$orphans"
  bad=1
fi

checked=0
while IFS= read -r line; do
  want="${line%%  *}"
  name="${line#*  }"
  [ -f "$dir/$name" ] || continue # already reported as an orphan
  got=$(hash_of "$dir/$name")
  if [ "$got" != "$want" ]; then
    echo "::error::$name hashes to $got, but SHA256SUMS says $want"
    bad=1
  fi
  checked=$((checked + 1))
done < <(grep -E '^[0-9a-f]{64}  [^ /]+$' "$sums" || true)

if [ "$bad" -ne 0 ]; then
  exit 1
fi
echo "SHA256SUMS ok: $checked file(s) hashed, all $n_files file(s) in $dir covered"
