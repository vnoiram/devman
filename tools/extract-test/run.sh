#!/bin/sh
# Exercise crates/devman-core/assets/extract-native-bridge.sh against
# synthetic system images (ext4, ext4 system-as-root, sparse ext4, erofs,
# GPT disk, super, no bridge). No Android SDK files are used: the fixture
# files are placeholders.
#
# Usage: sh tools/extract-test/run.sh [docker|podman] [/path/to/system.img]
# With an image, extract from it instead (read-only) and list the result.
# Runs in a throwaway Debian container; nothing is pushed or kept.
set -eu
engine=${1:-docker}
image=${2:-}
here=$(cd "$(dirname "$0")" && pwd)
root=$(cd "$here/../.." && pwd)
setup='export DEBIAN_FRONTEND=noninteractive; apt-get update -qq >/dev/null &&
    apt-get install -y -qq --no-install-recommends e2fsprogs erofs-utils \
        android-sdk-libsparse-utils fdisk util-linux >/dev/null 2>&1'
if [ -n "$image" ]; then
    image=$(cd "$(dirname "$image")" && pwd)/$(basename "$image")
    exec "$engine" run --rm \
        -v "$root/crates/devman-core/assets/extract-native-bridge.sh:/t/extract.sh:ro" \
        -v "$image:/t/system.img:ro" \
        docker.io/library/debian:trixie \
        sh -c "$setup"' && for b in 0 1; do
            rm -rf /out; sh /t/extract.sh /t/system.img /out $b || exit $?
            echo "--- binfmt=$b"; (cd /out && find . -type f | sort | head -n 80; echo "files: $(find . -type f | wc -l)"; cat props.txt)
        done'
fi
exec "$engine" run --rm \
    -v "$root/crates/devman-core/assets/extract-native-bridge.sh:/t/extract.sh:ro" \
    -v "$here/cases.sh:/t/cases.sh:ro" \
    docker.io/library/debian:trixie \
    sh -c "$setup && sh /t/cases.sh"
