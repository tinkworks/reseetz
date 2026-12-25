#!/usr/bin/env bash
# Prints the image sources to tag as one index, `IMAGE@sha256:...` one per line. Fails and prints none
# unless DIR holds exactly one valid digest for each architecture: a tag made from fewer would leave
# users of the missing one without an image, and the job would be green.
#
#   scripts/release/image-digests.sh DIR IMAGE
set -euo pipefail
[[ $# -eq 2 ]] || { echo "usage: $0 DIR IMAGE" >&2; exit 2; }
dir=$1 image=$2

# The architectures of release.yml's `docker` job (image-digests.test.sh compares them).
arches=(
  amd64
  arm64
)

bad() { echo "::error::$*, so nothing is tagged: rerun the image jobs" >&2; exit 1; }

sources=()
for arch in "${arches[@]}"; do
  [[ -f "$dir/$arch" ]] || bad "no image digest for $arch"
  digest=$(<"$dir/$arch")
  [[ "$digest" =~ ^sha256:[0-9a-f]{64}$ ]] || bad "the image digest for $arch isn't a sha256 digest"
  sources+=("$image@$digest")
done
for f in "$dir"/*; do
  [[ " ${arches[*]} " == *" ${f##*/} "* ]] || bad "an image digest for an unknown architecture, ${f##*/}"
done
printf '%s\n' "${sources[@]}"
