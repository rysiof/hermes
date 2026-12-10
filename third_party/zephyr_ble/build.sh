#!/bin/bash
# Builds the Zephyr ELFs in elves/ again, from Zephyr's own source at the commit below, for the nRF52840 DK: Zephyr's
# Bluetooth host and its controller, as the other end of Hermes's Bluetooth tests on Renode (docs/DESIGN.md §7.73).
# They're kept in the tree, stripped, as building Zephyr needs CMake, Ninja, a Python with Zephyr's build packages,
# an arm-none-eabi GCC and Zephyr's modules, none of which Bazel has; this is how they were made, with the host's
# arm-none-eabi-gcc 15.2 (Fedora 43) and Zephyr's minimal C library. LICENSE says what's in them.
#
#   third_party/zephyr_ble/build.sh WORKDIR     # fetches into WORKDIR, builds, and copies the ELFs into elves/
#
# Each ELF's sha256 is in elves/SHA256SUMS; the same source and compiler give the same bytes.
set -euo pipefail
ZEPHYR=d1d74eba22d6565eaead5840d2352b74fb4039ff # v4.5.0-rc3-31
GCC_VERSION=15.2.0
WORK=$(realpath "${1:?a work directory}")
HERE=$(cd "$(dirname "$0")" && pwd)
mkdir -p "$WORK/modules"

# Another compiler gives other bytes, and the sums wouldn't hold.
have=$(arm-none-eabi-gcc -dumpversion)
if [ "$have" != "$GCC_VERSION" ]; then
  echo "build.sh: arm-none-eabi-gcc is $have; these were built with $GCC_VERSION" >&2
  exit 1
fi

fetch() { # repository revision sha256 into
  local repo=$1 rev=$2 sum=$3 into=$4
  [ -d "$into" ] && return
  local tmp
  tmp=$(mktemp -d "$WORK/fetch.XXXXXX")
  curl -sfL "https://codeload.github.com/zephyrproject-rtos/$repo/tar.gz/$rev" -o "$tmp/src.tar.gz"
  echo "$sum  $tmp/src.tar.gz" | sha256sum -c --quiet - || {
    rm -rf "$tmp"
    exit 1
  }
  mkdir "$tmp/src"
  tar -xzf "$tmp/src.tar.gz" -C "$tmp/src" --strip-components=1
  mv "$tmp/src" "$into"
  rm -rf "$tmp"
}
fetch zephyr "$ZEPHYR" 80a3573ac8f7300a2c4b9d3ae92fbc0613821cf9b4600b988aeef6f53a6113b2 "$WORK/zephyr"
# The revisions Zephyr's west.yml names at that commit.
fetch hal_nordic c708b9fe1b7a36090c468374811a6e934b97e54a \
  f764e758797fd541240516adcdcb77a5f86b2886b3d70b6af9b61f60c1ccfcd8 "$WORK/modules/hal_nordic"
fetch CMSIS_6 1c1840af7a7e757d6e2fec3ddb0e5ce0dfcc93c8 \
  4ee154a85f45bdd27b35c7341ce4ac487a863a2c9c513d3baa19302f77934649 "$WORK/modules/CMSIS_6"
fetch mbedtls c43f34b93797e81fd0257c30004dcd0ae332ae51 \
  68545f60ac5f18e4d32cf8f17057f2ae7969536ea70d5b6388cc70e1c6905975 "$WORK/modules/mbedtls"
fetch tf-psa-crypto 765af96a20a2b408474dcd950372ba9af4d26b62 \
  5ffd30eb38f556730dd4d8bf9759d739daa7a7d398ab69875165bf573339b5c6 "$WORK/modules/tf-psa-crypto"
[ -d "$WORK/venv" ] || python3 -m venv "$WORK/venv"
"$WORK/venv/bin/pip" -q install anytree==2.13.0 attrs==26.1.0 colorama==0.4.6 docopt==0.6.2 intelhex==2.3.0 \
  jsonschema==4.26.0 jsonschema-specifications==2025.9.1 packaging==26.4 psutil==7.2.2 pyelftools==0.33 \
  pykwalify==1.8.0 python-dateutil==4.0.0 PyYAML==6.0.4 referencing==0.37.0 rpds-py==2026.9.1 \
  ruamel.yaml==0.19.1 tzdata==2026.6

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
# Mesh, docs/DESIGN.md §7.74. Zephyr's samples, their code unchanged, with no settings, as Renode's nRF52840 has no
# NVMC to keep them in, and their PSA crypto's heap; the provisioner provisions what it hears without waiting for
# its button. And Hermes's own app on Zephyr's mesh API, a node with a Generic OnOff Server and Client.
MESH_NO_SETTINGS=(-DCONFIG_BT_SETTINGS=n -DCONFIG_SETTINGS=n -DCONFIG_NVS=n -DCONFIG_FLASH=n -DCONFIG_FLASH_MAP=n
  -DCONFIG_SECURE_STORAGE=n -DCONFIG_COMMON_LIBC_MALLOC_ARENA_SIZE=8192)
# The long workqueue makes provisioning's P-256 key, and the mesh workqueue sends: at their defaults, 1024 and 776
# bytes in the provisioner and mesh_onoff, each overflowed now and then on Renode (§7.74).
MESH_STACKS=(-DCONFIG_BT_LONG_WQ_STACK_SIZE=2048 -DCONFIG_BT_MESH_ADV_STACK_SIZE=2048)
build "$WORK/zephyr/samples/bluetooth/mesh_provisioner" mesh_provisioner "${MESH_NO_SETTINGS[@]}" "${MESH_STACKS[@]}" \
  -DCONFIG_MESH_PROVISIONER_USE_SW0=n
build "$WORK/zephyr/samples/bluetooth/mesh" mesh "${MESH_NO_SETTINGS[@]}" "${MESH_STACKS[@]}"
build "$HERE/mesh_onoff" mesh_onoff
(cd "$HERE/elves" && sha256sum ./*.elf > SHA256SUMS)
