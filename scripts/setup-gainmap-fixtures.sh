#!/usr/bin/env bash
# Original Photoshop gain-map JPEG and its avifenc conversion. Provenance:
# https://github.com/AOMediaCodec/libavif/blob/fcb084c9387e367750f5375e462005ce298f57cc/tests/data/README.md
set -euo pipefail

root=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/.." && pwd)
fixture_dir=${ZENPIPE_GAINMAP_FIXTURES:-"$root/target/test-fixtures/gainmap"}
if [[ "$fixture_dir" != /* ]]; then
    fixture_dir="$root/$fixture_dir"
fi
mkdir -p -- "$fixture_dir"
# An override may name a protected corpus, including a read-only directory.
# Only our dedicated default cache is disposable.
if [[ -z "${ZENPIPE_GAINMAP_FIXTURES:-}" ]]; then
    printf '%s\n' 'Signature: 8a477f597d28d172789f06886806bc55' > "$fixture_dir/CACHEDIR.TAG"
fi
base=https://raw.githubusercontent.com/AOMediaCodec/libavif/fcb084c9387e367750f5375e462005ce298f57cc/tests/data

digest() {
    if command -v sha256sum >/dev/null 2>&1; then
        sha256sum "$1" | cut -d ' ' -f 1
    else
        shasum -a 256 "$1" | cut -d ' ' -f 1
    fi
}

download_tmp=
trap 'if [[ -n "$download_tmp" ]]; then rm -f -- "$download_tmp"; fi' EXIT
while read -r name expected; do
    destination="$fixture_dir/$name"
    if [[ ! -e "$destination" ]]; then
        download_tmp=$(mktemp "$fixture_dir/.download.XXXXXX")
        curl --fail --location --silent --show-error --retry 3 \
            --max-filesize 300000 "$base/$name" --output "$download_tmp"
        actual=$(digest "$download_tmp")
        if [[ "$actual" != "$expected" ]]; then
            echo "SHA-256 mismatch downloading $name: $actual (expected $expected)" >&2
            exit 1
        fi
        mv -- "$download_tmp" "$destination"
        download_tmp=
    fi
    actual=$(digest "$destination")
    if [[ "$actual" != "$expected" ]]; then
        echo "SHA-256 mismatch in $destination: $actual (expected $expected)" >&2
        exit 1
    fi
    printf '%s  %s\n' "$actual" "$destination"
done <<'DIGESTS'
seine_sdr_gainmap_srgb.jpg 1aaf0a1afa91a485c13e4ad696a3da1fe1ddd2675417e3812a23a9d13f765262
seine_sdr_gainmap_srgb.avif e0ebdb2f1f44c7d901e6b5f817eb2520eace344624cab0d57aaa929d05d6d971
seine_hdr_gainmap_srgb.avif 9bf9c6a7606951de07e4079cd63c2cfe379d95139cd99ab9142d8a6ee22d28c7
DIGESTS
