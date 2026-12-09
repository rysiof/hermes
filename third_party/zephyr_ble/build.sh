#!/bin/bash
# Builds the Zephyr ELFs in elves/ again, from Zephyr's own source at the commit below, for the nRF52840 DK: Zephyr's
# Bluetooth host and its controller, as the other end of Hermes's Bluetooth tests on Renode (docs/DESIGN.md §7.73).
# They're kept in the tree, stripped, as building Zephyr needs CMake, Ninja, a Python with Zephyr's build packages,
# an arm-none-eabi GCC and Zephyr's modules, none of which Bazel has; this is how they were made, with the host's
# arm-none-eabi-gcc 15.2 (Fedora 43) and Zephyr's minimal C library.
#
#   third_party/zephyr_ble/build.sh WORKDIR     # fetches into WORKDIR, builds, and copies the ELFs into elves/
#
# Each ELF's sha256 is in elves/SHA256SUMS; the same source and compiler give the same bytes.
set -euo pipefail
ZEPHYR=d1d74eba22d6565eaead5840d2352b74fb4039ff # v4.5.0-rc3-31
WORK=$(realpath "${1:?a work directory}")
HERE=$(cd "$(dirname "$0")" && pwd)
mkdir -p "$WORK/modules"

fetch() { # name revision into
  if [ ! -d "$3" ]; then
    mkdir -p "$3"
    curl -sL "https://codeload.github.com/zephyrproject-rtos/$1/tar.gz/$2" | tar -xz -C "$3" --strip-components=1
  fi
}
fetch zephyr "$ZEPHYR" "$WORK/zephyr"
# The revisions Zephyr's west.yml names at that commit.
fetch hal_nordic c708b9fe1b7a36090c468374811a6e934b97e54a "$WORK/modules/hal_nordic"
fetch CMSIS_6 1c1840af7a7e757d6e2fec3ddb0e5ce0dfcc93c8 "$WORK/modules/CMSIS_6"
fetch mbedtls c43f34b93797e81fd0257c30004dcd0ae332ae51 "$WORK/modules/mbedtls"
fetch tf-psa-crypto 765af96a20a2b408474dcd950372ba9af4d26b62 "$WORK/modules/tf-psa-crypto"
[ -d "$WORK/venv" ] || python3 -m venv "$WORK/venv"
"$WORK/venv/bin/pip" -q install pyelftools pyyaml jsonschema packaging pykwalify anytree intelhex colorama psutil

build() { # app name [kconfig...]
  local app=$1 name=$2
  shift 2
  ZEPHYR_BASE="$WORK/zephyr" ZEPHYR_TOOLCHAIN_VARIANT=cross-compile CROSS_COMPILE=/usr/bin/arm-none-eabi- \
    PATH="$WORK/venv/bin:$PATH" cmake -S "$app" -B "$WORK/build/$name" -GNinja -DBOARD=nrf52840dk/nrf52840 \
    -DZEPHYR_MODULES="$WORK/modules/hal_nordic;$WORK/modules/CMSIS_6;$WORK/modules/mbedtls;$WORK/modules/tf-psa-crypto" \
    -DPython3_EXECUTABLE="$WORK/venv/bin/python3" -DCONFIG_MINIMAL_LIBC=y -DBUILD_VERSION=v4.5.0-rc3-31-gd1d74eba22d6 "$@" >/dev/null
  ninja -j 4 -C "$WORK/build/$name" >/dev/null
  arm-none-eabi-strip --strip-all -o "$HERE/elves/$name.elf" "$WORK/build/$name/zephyr/zephyr.elf"
}

# Hermes's own app on Zephyr's API: an L2CAP echo server.
build "$HERE/l2cap_echo" l2cap_echo
# Zephyr's sample, its code unchanged; its host's PSA crypto wants a heap, which its prj.conf doesn't give.
build "$WORK/zephyr/samples/bluetooth/l2cap_coc_initiator" l2cap_coc_initiator -DCONFIG_COMMON_LIBC_MALLOC_ARENA_SIZE=4096
(cd "$HERE/elves" && sha256sum ./*.elf > SHA256SUMS)
