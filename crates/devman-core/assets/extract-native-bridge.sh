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
need truncate coreutils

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

# Copy <count> bytes at <offset> of <src> to <offset2> of <dest>.
copy_range() { # src offset count dest dest_offset
    dd if="$1" of="$4" bs=4M iflag=skip_bytes,count_bytes oflag=seek_bytes \
        skip="$2" count="$3" seek="$5" conv=notrunc 2>/dev/null
}
u32() { od -An -tu4 -j "$2" -N 4 "$1" | tr -d ' \n'; }
u64() { od -An -tu8 -j "$2" -N 8 "$1" | tr -d ' \n'; }

# Dynamic partitions (liblp "super"): copy the partition <name> (its linear
# extents, in order) to <dest>. Only a single block device is supported.
# Fails (status 1) when the metadata is not understood or <name> is absent.
lp_unpack() { # super name dest
    # Primary metadata, slot 0: reserved 4096 + two geometry copies.
    h=12288
    [ "$(magic_at "$1" $h 4)" = "30504c41" ] || return 1
    base=$((h + $(u32 "$1" $((h + 8)))))
    p_off=$(u32 "$1" $((h + 80))); p_num=$(u32 "$1" $((h + 84))); p_es=$(u32 "$1" $((h + 88)))
    x_off=$(u32 "$1" $((h + 92))); x_num=$(u32 "$1" $((h + 96))); x_es=$(u32 "$1" $((h + 100)))
    [ "$p_num" -le 256 ] && [ "$p_es" -ge 52 ] && [ "$x_es" -ge 24 ] || return 1
    i=0
    while [ "$i" -lt "$p_num" ]; do
        e=$((base + p_off + i * p_es))
        pname=$(dd if="$1" bs=1 skip="$e" count=36 2>/dev/null | tr -d '\000')
        if [ "$pname" = "$2" ]; then
            first=$(u32 "$1" $((e + 40)))
            n=$(u32 "$1" $((e + 44)))
            [ $((first + n)) -le "$x_num" ] || return 1
            : > "$3"
            pos=0
            j=0
            while [ "$j" -lt "$n" ]; do
                x=$((base + x_off + (first + j) * x_es))
                sectors=$(u64 "$1" "$x")
                type=$(u32 "$1" $((x + 8)))
                data=$(u64 "$1" $((x + 12)))
                source=$(u32 "$1" $((x + 20)))
                len=$((sectors * 512))
                case "$type" in
                    0) [ "$source" = 0 ] || return 1
                       copy_range "$1" $((data * 512)) "$len" "$3" "$pos" || return 1 ;;
                    1) truncate -s $((pos + len)) "$3" ;;
                    *) return 1 ;;
                esac
                pos=$((pos + len))
                j=$((j + 1))
            done
            [ -s "$3" ]
            return
        fi
        i=$((i + 1))
    done
    return 1
}

# Candidates: the whole image, then each partition of a partition table;
# a super image is replaced by its system partition.
parts="$raw"
if command -v partx >/dev/null 2>&1; then
    n=0
    for line in $(partx -g -o START,SECTORS "$raw" 2>/dev/null | awk '{print $1":"$2}'); do
        n=$((n + 1))
        start=${line%:*}
        sectors=${line#*:}
        copy_range "$raw" $((start * 512)) $((sectors * 512)) "$work/p$n.img" 0
        parts="$parts $work/p$n.img"
    done
fi
cands=""
super_failed=""
for c in $parts; do
    if [ "$(fs_type "$c")" = super ]; then
        k=0
        got=""
        for name in system system_a; do
            k=$((k + 1))
            if lp_unpack "$c" "$name" "$c.lp$k"; then
                cands="$cands $c.lp$k"
                got=1
                break
            fi
        done
        [ -n "$got" ] || super_failed=1
    else
        cands="$cands $c"
    fi
done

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
if [ -z "$found" ] && [ -n "$super_failed" ]; then
    echo "devman: unsupported image layout: dynamic partitions (super) without a readable system partition" >&2
    exit 4
fi
[ -n "$found" ] || { echo "devman: no native bridge found in the image" >&2; exit 5; }
set -- $found
t=$1
fs=$2
# Empty for a plain system partition (word splitting drops it).
p=${3-}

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
    # Only the arm64 entries: 64-bit-only images still list arm (32-bit)
    # entries whose runner is not in the image.
    mkdir -p "$out/system/etc/binfmt_misc"
    for f in $(list_dir "$t" "$fs" "$p/etc/binfmt_misc"); do
        case "$f" in arm64_*) get_file "$t" "$fs" "$p/etc/binfmt_misc/$f" "$out/system/etc/binfmt_misc/$f" || true ;; esac
    done
    for f in $(list_dir "$t" "$fs" "$p/bin"); do
        case "$f" in *ndk_translation_program_runner*) get_file "$t" "$fs" "$p/bin/$f" "$out/system/bin/$f" || true ;; esac
    done
fi

grep -E '^ro\.(dalvik\.vm\.native\.bridge|dalvik\.vm\.isa\.arm64|product\.cpu\.abilist(32|64)?|ndk_translation\.[A-Za-z0-9_.]+)=' \
    "$work/build.prop" > "$out/props.txt" || true
echo "ro.enable.native.bridge.exec=$binfmt" >> "$out/props.txt"
echo "devman: extracted $bridge ($t)"
