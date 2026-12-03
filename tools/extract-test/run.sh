#!/bin/sh
# Exercise crates/devman-core/assets/extract-native-bridge.sh against
# synthetic system images (ext4, ext4 system-as-root, sparse ext4, erofs,
# GPT disk, super, no bridge). No Android SDK files are used: the fixture
# files are placeholders.
#
# Usage: sh tools/extract-test/run.sh [docker|podman]
# Runs in a throwaway Debian container; nothing is pushed or kept.
set -eu
engine=${1:-docker}
here=$(cd "$(dirname "$0")" && pwd)
root=$(cd "$here/../.." && pwd)
exec "$engine" run --rm \
    -v "$root/crates/devman-core/assets/extract-native-bridge.sh:/t/extract.sh:ro" \
    -v "$here/cases.sh:/t/cases.sh:ro" \
    docker.io/library/debian:trixie \
    sh -c 'export DEBIAN_FRONTEND=noninteractive; apt-get update -qq >/dev/null &&
        apt-get install -y -qq --no-install-recommends e2fsprogs erofs-utils \
            android-sdk-libsparse-utils fdisk util-linux >/dev/null &&
        sh /t/cases.sh'
