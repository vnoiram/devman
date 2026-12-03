#!/bin/sh
# Test cases for extract-native-bridge.sh; run by run.sh inside a container
# that has e2fsprogs, erofs-utils, android-sdk-libsparse-utils and fdisk.
set -u
X=/t/extract.sh
T=$(mktemp -d)
fail=0

# A system partition tree with placeholder translation files.
mk_system() { # dir
    d=$1
    mkdir -p "$d/lib64/arm64" "$d/bin/arm64" "$d/etc/binfmt_misc"
    cat > "$d/build.prop" <<'EOF'
ro.build.version.sdk=36
ro.product.cpu.abilist=x86_64,arm64-v8a
ro.product.cpu.abilist64=x86_64,arm64-v8a
ro.dalvik.vm.isa.arm64=x86_64
ro.dalvik.vm.native.bridge=libndk_translation.so
ro.ndk_translation.version=0.2.3
ro.secure=1
EOF
    echo bridge > "$d/lib64/libndk_translation.so"
    echo proxy > "$d/lib64/libndk_translation_proxy_libc.so"
    echo other > "$d/lib64/libc.so"
    echo guest > "$d/lib64/arm64/libc.so"
    echo linker > "$d/bin/arm64/linker64"
    echo cfg > "$d/etc/ld.config.arm64.txt"
    echo unrelated > "$d/etc/hosts"
    echo ':arm64_exe:M::x:y:/system/bin/runner:' > "$d/etc/binfmt_misc/arm64_exe"
    echo ':arm_exe:M::x:y:/system/bin/runner32:' > "$d/etc/binfmt_misc/arm_exe"
    echo runner > "$d/bin/ndk_translation_program_runner_binfmt_misc_arm64"
}

mkdir -p "$T/plain" "$T/sar/system"
mk_system "$T/plain"
mk_system "$T/sar/system"
mke2fs -q -t ext4 -d "$T/plain" "$T/ext4.img" 32M
mke2fs -q -t ext4 -d "$T/sar" "$T/sar.img" 32M
img2simg "$T/ext4.img" "$T/sparse.img"
mkfs.erofs "$T/erofs.img" "$T/sar" >/dev/null 2>&1
# GPT disk: one partition at sector 2048 holding the system-as-root ext4.
truncate -s 40M "$T/gpt.img"
printf 'label: gpt\nstart=2048, size=65536\n' | sfdisk -q "$T/gpt.img"
dd if="$T/sar.img" of="$T/gpt.img" bs=512 seek=2048 conv=notrunc 2>/dev/null
# super (liblp metadata 10.2): a "vendor" zero partition, then "system" as
# two linear extents stored in reverse order. The ext4 is 65536 sectors.
mk_super() { # out ext4 [name]
    truncate -s 64M "$1"
    perl -e '
        my ($out, $name) = @ARGV;
        open(my $f, "+<", $out) or die;
        binmode $f;
        sub put { my ($o, $d) = @_; seek($f, $o, 0); print $f $d; }
        put(4096, pack("V V a32 V V V", 0x616c4467, 52, "", 65536, 2, 4096));
        my $tables =
            pack("a36 V V V V", "vendor", 1, 0, 1, 0) .
            pack("a36 V V V V", $name, 1, 1, 2, 0) .
            pack("Q< V Q< V", 8, 1, 0, 0) .
            pack("Q< V Q< V", 32768, 0, 2048 + 32768, 0) .
            pack("Q< V Q< V", 32768, 0, 2048, 0) .
            pack("a36 V Q<", "default", 0, 0) .
            pack("Q< V V Q< a36 V", 2048, 1048576, 0, 64 << 20, "super", 0);
        my $hdr = pack("V v v V a32 V a32 VVV VVV VVV VVV V a124",
            0x414C5030, 10, 2, 256, "", length($tables), "",
            0, 2, 52,  104, 3, 24,  176, 1, 48,  224, 1, 64,  0, "");
        put(12288, $hdr . $tables);
    ' "$1" "${3:-system}"
    dd if="$2" of="$1" bs=512 skip=32768 seek=2048 count=32768 conv=notrunc 2>/dev/null
    dd if="$2" of="$1" bs=512 skip=0 seek=34816 count=32768 conv=notrunc 2>/dev/null
}
mk_super "$T/super.img" "$T/sar.img"
mk_super "$T/super-a.img" "$T/ext4.img" system_a
mk_super "$T/super-other.img" "$T/sar.img" product
# GPT disk whose only partition is super.
truncate -s 80M "$T/gpt-super.img"
printf 'label: gpt\nstart=2048, size=131072, name=super\n' | sfdisk -q "$T/gpt-super.img"
dd if="$T/super.img" of="$T/gpt-super.img" bs=512 seek=2048 conv=notrunc 2>/dev/null
# A file system without a bridge.
mkdir -p "$T/none"
echo 'ro.build.version.sdk=36' > "$T/none/build.prop"
mke2fs -q -t ext4 -d "$T/none" "$T/none.img" 8M

has() { [ -s "$1" ] || { echo "  missing: ${1#"$T"/}"; return 1; }; }
lacks() { [ ! -e "$1" ] || { echo "  unexpected: ${1#"$T"/}"; return 1; }; }

check() { # name image binfmt
    o="$T/out-$1-$3"
    msg=$(sh "$X" "$2" "$o" "$3" 2>&1)
    rc=$?
    if [ $rc != 0 ]; then
        echo "FAIL $1 binfmt=$3: exit $rc ($msg)"
        fail=1
        return
    fi
    ok=0
    s="$o/system"
    for f in lib64/libndk_translation.so lib64/libndk_translation_proxy_libc.so \
        lib64/arm64/libc.so bin/arm64/linker64 etc/ld.config.arm64.txt; do
        has "$s/$f" || ok=1
    done
    lacks "$s/lib64/libc.so" || ok=1
    lacks "$s/etc/hosts" || ok=1
    if [ "$3" = 1 ]; then
        has "$s/etc/binfmt_misc/arm64_exe" || ok=1
        lacks "$s/etc/binfmt_misc/arm_exe" || ok=1
        has "$s/bin/ndk_translation_program_runner_binfmt_misc_arm64" || ok=1
    else
        lacks "$s/etc/binfmt_misc" || ok=1
        lacks "$s/bin/ndk_translation_program_runner_binfmt_misc_arm64" || ok=1
    fi
    p="$o/props.txt"
    grep -qx 'ro.dalvik.vm.native.bridge=libndk_translation.so' "$p" || { echo "  props: bridge"; ok=1; }
    grep -qx 'ro.ndk_translation.version=0.2.3' "$p" || { echo "  props: version"; ok=1; }
    grep -qx "ro.enable.native.bridge.exec=$3" "$p" || { echo "  props: exec"; ok=1; }
    ! grep -q '^ro.secure=\|^ro.build' "$p" || { echo "  props: unrelated property copied"; ok=1; }
    if [ $ok = 0 ]; then echo "ok   $1 binfmt=$3: $msg"; else echo "FAIL $1 binfmt=$3"; fail=1; fi
}

expect_exit() { # name image code
    sh "$X" "$2" "$T/out-$1" 0 >/dev/null 2>&1
    rc=$?
    if [ $rc = "$3" ]; then echo "ok   $1: exit $rc"; else echo "FAIL $1: exit $rc, want $3"; fail=1; fi
}

for b in 0 1; do
    check ext4 "$T/ext4.img" $b
    check system-as-root "$T/sar.img" $b
    check sparse "$T/sparse.img" $b
    check erofs "$T/erofs.img" $b
    check gpt "$T/gpt.img" $b
    check super "$T/super.img" $b
    check super-slot-a "$T/super-a.img" $b
    check gpt-super "$T/gpt-super.img" $b
done
expect_exit super-without-system "$T/super-other.img" 4
expect_exit no-bridge "$T/none.img" 5
expect_exit missing-image "$T/nothing.img" 2
# The source image is never modified.
before=$(sha256sum < "$T/ext4.img")
sh "$X" "$T/ext4.img" "$T/out-ro" 0 >/dev/null 2>&1
[ "$(sha256sum < "$T/ext4.img")" = "$before" ] && echo "ok   source unchanged" || { echo "FAIL source changed"; fail=1; }

[ $fail = 0 ] && echo "ALL PASSED" || echo "SOME FAILED"
exit $fail
