#!/bin/sh
# Extract the ARM native bridge (translation) files from an Android emulator
# x86_64 system image, for layering onto a Redroid image on this machine.
#
# Usage: sh extract-native-bridge.sh <system.img> <out dir> <binfmt 0|1>
#
# The image is only read: it is copied first (sparse images are expanded into
# the copy) and file systems are read with debugfs / fsck.erofs, never mounted.
# Output: <out>/system/... (files to copy into the image) and <out>/props.txt.
set -eu

img=$1
out=$2
binfmt=$3
case "$binfmt" in 0|1) ;; *) echo "devman: binfmt must be 0 or 1" >&2; exit 2 ;; esac
[ -f "$img" ] || { echo "devman: image not found: $img" >&2; exit 2; }

work=$(mktemp -d /tmp/devman-nb.XXXXXX)
trap 'rm -rf "$work"' EXIT INT TERM

need() {
    command -v "$1" >/dev/null 2>&1 || {
        echo "devman: missing tool: $1 (install the package: $2)" >&2
        exit 3
    }
}
need od coreutils
need dd coreutils

# Hex bytes of <file> at <offset>, <count> bytes.
magic_at() { od -An -tx1 -j "$2" -N "$3" "$1" 2>/dev/null | tr -d ' \n'; }

raw="$work/raw.img"
if [ "$(magic_at "$img" 0 4)" = "3aff26ed" ]; then
    need simg2img "android-sdk-libsparse-utils"
    simg2img "$img" "$raw"
else
    cp "$img" "$raw"
fi

fs_type() {
    if [ "$(magic_at "$1" 1080 2)" = "53ef" ]; then echo ext4; return; fi
    if [ "$(magic_at "$1" 1024 4)" = "e2e1f5e0" ]; then echo erofs; return; fi
    if [ "$(magic_at "$1" 4096 4)" = "67446c61" ]; then echo super; return; fi
    echo none
}

# Candidates: the whole image, then each partition of a partition table.
cands="$raw"
if command -v partx >/dev/null 2>&1; then
    n=0
    for line in $(partx -g -o START,SECTORS "$raw" 2>/dev/null | awk '{print $1":"$2}'); do
        n=$((n + 1))
        start=${line%:*}
        sectors=${line#*:}
        dd if="$raw" of="$work/p$n.img" bs=512 skip="$start" count="$sectors" 2>/dev/null
        cands="$cands $work/p$n.img"
    done
fi

# Read one file (<path> inside the file system) of <fs image> to <dest>.
get_file() { # type image path dest
    case "$1" in
        ext4) debugfs -R "dump -p $3 $4" "$2" >/dev/null 2>&1 || true ;;
        erofs) [ -f "$work/erofs$3" ] && cp "$work/erofs$3" "$4" || true ;;
    esac
    [ -s "$4" ]
}
# Copy a directory recursively.
get_dir() { # type image path destparent
    mkdir -p "$4"
    case "$1" in
        ext4) debugfs -R "rdump $3 $4" "$2" >/dev/null 2>&1 || true ;;
        erofs) [ -d "$work/erofs$3" ] && cp -r "$work/erofs$3" "$4/" || true ;;
    esac
}
# Names in a directory.
list_dir() { # type image path
    case "$1" in
        ext4) debugfs -R "ls -p $3" "$2" 2>/dev/null | awk -F/ 'NF>5 && $6 != "" {print $6}' ;;
        erofs) ls "$work/erofs$3" 2>/dev/null || true ;;
    esac
}

found=""
for c in $cands; do
    t=$(fs_type "$c")
    case "$t" in
        ext4) need debugfs e2fsprogs ;;
        erofs)
            need fsck.erofs erofs-utils
            rm -rf "$work/erofs"
            fsck.erofs --extract="$work/erofs" "$c" >/dev/null 2>&1 || continue
            ;;
        super)
            echo "devman: unsupported image layout: dynamic partitions (super)" >&2
            exit 4
            ;;
        *) continue ;;
    esac
    # System-as-root keeps the system files under /system.
    for prefix in /system ""; do
        if get_file "$t" "$c" "$prefix/build.prop" "$work/build.prop" &&
            grep -q '^ro.dalvik.vm.native.bridge=' "$work/build.prop"; then
            found="$t $c $prefix"
            break 2
        fi
        rm -f "$work/build.prop"
    done
done
[ -n "$found" ] || { echo "devman: no native bridge found in the image" >&2; exit 5; }
set -- $found
t=$1
fs=$2
p=$3

bridge=$(sed -n 's/^ro.dalvik.vm.native.bridge=//p' "$work/build.prop" | head -n 1)
case "$bridge" in
    *[!A-Za-z0-9_.-]* | "" | 0 | .*) echo "devman: unexpected native bridge name" >&2; exit 5 ;;
esac
stem=${bridge%.so}

mkdir -p "$out/system/lib64" "$out/system/bin" "$out/system/etc"
for f in $(list_dir "$t" "$fs" "$p/lib64"); do
    case "$f" in "$stem"*) get_file "$t" "$fs" "$p/lib64/$f" "$out/system/lib64/$f" || true ;; esac
done
[ -s "$out/system/lib64/$bridge" ] || { echo "devman: $bridge not found in the image" >&2; exit 5; }
get_dir "$t" "$fs" "$p/lib64/arm64" "$out/system/lib64"
get_dir "$t" "$fs" "$p/bin/arm64" "$out/system/bin"
for f in $(list_dir "$t" "$fs" "$p/etc"); do
    case "$f" in
        binfmt_misc) ;;
        *arm64* | *ndk_translation*) get_file "$t" "$fs" "$p/etc/$f" "$out/system/etc/$f" || true ;;
    esac
done
if [ "$binfmt" = 1 ]; then
    get_dir "$t" "$fs" "$p/etc/binfmt_misc" "$out/system/etc"
    for f in $(list_dir "$t" "$fs" "$p/bin"); do
        case "$f" in *ndk_translation_program_runner*) get_file "$t" "$fs" "$p/bin/$f" "$out/system/bin/$f" || true ;; esac
    done
fi

grep -E '^ro\.(dalvik\.vm\.native\.bridge|dalvik\.vm\.isa\.arm64|product\.cpu\.abilist(32|64)?|ndk_translation\.[A-Za-z0-9_.]+)=' \
    "$work/build.prop" > "$out/props.txt" || true
echo "ro.enable.native.bridge.exec=$binfmt" >> "$out/props.txt"
echo "devman: extracted $bridge ($t)"
