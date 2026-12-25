#!/bin/bash
# Lints the code for each board. Bazel aspects don't cross the board transition, so a
# plain `bazel build --config=lint //...` would only ever check the simulator.
#
#     ci/lint.sh                  # every board, and what isn't a board's
#     ci/lint.sh qemu_x86 ...     # only these boards' own part
set -uo pipefail
cd "$(dirname "$0")/.."

status=0

# Every mutation still has its text to break, or it tests nothing: a second or two, without Bazel.
echo "=== lint: mutation_test.py's text"
python3 ci/mutation_test.py --check-text || status=1

declare -A PLATFORMS=(
    [native_sim]=@platforms//host
    [qemu_riscv64]=//build/platforms:riscv64
    [qemu_riscv64_sv39]=//build/platforms:riscv64
    [qemu_riscv64_hyp]=//build/platforms:riscv64
    [qemu_riscv64_opensbi]=//build/platforms:riscv64
    [qemu_riscv64_sv48]=//build/platforms:riscv64
    [qemu_riscv64_aia]=//build/platforms:riscv64
    [qemu_riscv64_aia_smp]=//build/platforms:riscv64
    [qemu_riscv64_opensbi_smp]=//build/platforms:riscv64
    [qemu_riscv32_sv32]=//build/platforms:riscv32
    [qemu_riscv32]=//build/platforms:riscv32
    [qemu_arm64]=//build/platforms:arm64
    [qemu_arm64_smp]=//build/platforms:arm64
    [qemu_riscv64_smp]=//build/platforms:riscv64
    [qemu_x86_64_smp]=//build/platforms:x86_64
    [qemu_cortex_m0]=//build/platforms:cortex_m0
    [qemu_arm64_el3]=//build/platforms:arm64
    [qemu_arm64_el2]=//build/platforms:arm64
    [qemu_arm64_fp]=//build/platforms:arm64_fp
    [qemu_arm64_gicv2]=//build/platforms:arm64
    [qemu_zcu102]=//build/platforms:arm64
    [qemu_versal]=//build/platforms:arm64
    [qemu_sifive_u]=//build/platforms:riscv64
    [qemu_raspi3b]=//build/platforms:arm64
    [mps2_an385]=//build/platforms:cortex_m3
    [qemu_cortex_m4]=//build/platforms:cortex_m4
    [qemu_cortex_m4f]=//build/platforms:cortex_m4f
    [qemu_cortex_m7]=//build/platforms:cortex_m7
    [qemu_cortex_m33]=//build/platforms:cortex_m33
    [qemu_cortex_m33_ns]=//build/platforms:cortex_m33
    [qemu_cortex_m55]=//build/platforms:cortex_m55
    [qemu_cortex_m33f]=//build/platforms:cortex_m33f
    [qemu_cortex_m55f]=//build/platforms:cortex_m55f
    [qemu_riscv64_fp]=//build/platforms:riscv64_fp
    [qemu_x86_64]=//build/platforms:x86_64
    [qemu_cortex_a15]=//build/platforms:cortex_a
    [qemu_cortex_a15_smp]=//build/platforms:cortex_a
    [qemu_cortex_a9]=//build/platforms:cortex_a
    [qemu_cortex_a15f]=//build/platforms:cortex_a_hard_float
    [qemu_cortex_r52]=//build/platforms:cortex_r52
    [qemu_zynq_a9]=//build/platforms:cortex_a
    [qemu_cortex_a72]=//build/platforms:arm64
    [qemu_riscv32e]=//build/platforms:riscv32e
    [qemu_riscv32_xip]=//build/platforms:riscv32
    [qemu_malta]=//build/platforms:mips32
    [qemu_leon3]=//build/platforms:sparc32
    [qemu_x86]=//build/platforms:x86_32
    [qemu_x86_lakemont]=//build/platforms:x86_32
    [qemu_xtensa]=//build/platforms:xtensa
    [stm32f4_disco]=//build/platforms:cortex_m4f
    [nrf52840dk]=//build/platforms:cortex_m4f
    [hifive1_revb]=//build/platforms:riscv32
    [disco_l475_iot1]=//build/platforms:cortex_m4f
    [olimex_stm32_h405]=//build/platforms:cortex_m4f
    [stm32vl_disco]=//build/platforms:cortex_m3
    [mps2_an521_cpu0]=//build/platforms:cortex_m33
    [qemu_cortex_m3]=//build/platforms:cortex_m3
    [hifive_unleashed_u54]=//build/platforms:riscv64
    [hifive_unleashed_e51]=//build/platforms:riscv64
    [rpi_zero_2w]=//build/platforms:arm64
    [imx8mp_evk_a53]=//build/platforms:arm64
    [max78000fthr]=//build/platforms:cortex_m4f
    [rpi_4b]=//build/platforms:arm64
)

boards=("$@")
[[ ${#boards[@]} -eq 0 ]] && boards=("${!PLATFORMS[@]}")
for board in "${boards[@]}"; do
    echo "=== lint: ${board}"
    if [[ -z "${PLATFORMS[$board]:-}" ]]; then
        echo "no platform for ${board} above" >&2
        status=1
        continue
    fi
    bazel build --config=lint --keep_going \
        "--platforms=${PLATFORMS[$board]}" "--//build:board=//boards/${board}" \
        //arch/... //drivers/... //kernel/... || status=1
    # The 8 KB board has no room to spare, and only a link says whether something new cost RAM it doesn't
    # have: its smallest image, hello_world, linked, as §7.70 once broke it unseen (§7.70, afterwards).
    if [[ "${board}" == stm32vl_disco ]]; then
        bazel build //samples/hello_world:hello_world_test_stm32vl_disco //tests/kernel/irq_shared:irq_storm_stm32vl_disco || status=1
    fi
    # Several CPUs refuse most of what's below, and have this of their own.
    if [[ "${board}" == *_smp ]]; then
        bazel build --config=lint --keep_going \
            "--platforms=${PLATFORMS[$board]}" "--//build:board=//boards/${board}" \
            "--//build:kconfig_extra=TICKET_SPINLOCKS=y,LOG=y,TRACING=y,POLL=y,ZBUS=y" //kernel:kernel || status=1
        # Mapping by pages and paging with several CPUs, on those of them with an MMU: §7.80.
        case "${board}" in
            qemu_arm64_smp | qemu_cortex_a15_smp | qemu_riscv64_opensbi_smp | qemu_x86_64_smp)
                for extra in "MM=y" "MM=y,DEMAND_PAGING=y,DEMAND_PAGING_THREAD_STATS=y" "MM=y,DEMAND_PAGING=y,DEMAND_PAGING_EVICTION_NRU=y"; do
                    bazel build --config=lint --keep_going \
                        "--platforms=${PLATFORMS[$board]}" "--//build:board=//boards/${board}" \
                        "--//build:kconfig_extra=${extra}" //kernel:kernel //drivers/... || status=1
                done
                ;;
        esac
        continue
    fi
    # Logging and telemetry are off by default, which would otherwise hide all their code.
    for extra in "LOG=y,TELEMETRY=y,TELEMETRY_SNAPSHOT_PERIOD_MS=100,LOG_BACKEND_MEMORY=y,FILE_SYSTEM=y,LOG_BACKEND_FILE=y,ZBUS=y,TASK_WDT=y,POLL=y,CPU_LOAD=y,TRACING=y,GUI=y" \
        "LOG=y,LOG_DICTIONARY_SUPPORT=y,LOG_MODE_IMMEDIATE=y,TELEMETRY=y,FILE_SYSTEM=y,LOG_BACKEND_FILE=y" \
        "MULTITHREADING=n,POLL=y,TRACING=y" \
        "SHELL=y,SHELL_CMD_REBOOT=y,SHELL_CMD_FS_WRITE=y,SHELL_CMD_MODULE_LOAD=y,MODULE_SIG=y,MODULE_SIG_FORCE=y,LOG=y,TELEMETRY=y,FILE_SYSTEM=y,FLASH_MAP=y,NVS=y,SETTINGS=y" \
        "CONSOLE_INPUT=y,FLASH_MAP=y,NVS=y,SETTINGS=y,MULTITHREADING=n" \
        "CAN=y,NETWORKING=y,NET_SOCKETS=y,NET_TCP=y,NET_IPV4=y,MODBUS=y" \
        "CAN=y,CANOPEN=y,FLASH_MAP=y,NVS=y,SETTINGS=y,CANOPEN_STORAGE=y,ETHERCAT=y"; do
        # Cortex-M0's has room for little of this, and no loader or user mode. The R52's console
        # has no interrupt line, which input needs.
        [[ "${board}" == qemu_cortex_m0 && "${extra}" != MULTITHREADING=n,POLL=y,TRACING=y ]] && continue
        [[ "${board}" == qemu_cortex_r52 && "${extra}" == *CONSOLE_INPUT=y* ]] && continue
        [[ "${board}" == qemu_cortex_r52 && "${extra}" == *SHELL=y* ]] && continue
        # These have no loader for a shell to have a command for.
        case "${board}" in
            qemu_malta | qemu_leon3 | qemu_x86 | qemu_x86_lakemont | qemu_riscv32e | qemu_riscv32_xip | hifive1_revb | stm32vl_disco) extra="${extra/,SHELL_CMD_MODULE_LOAD=y,MODULE_SIG=y,MODULE_SIG_FORCE=y/}" ;;
        esac
        [[ "${board}" == qemu_xtensa && "${extra}" == *CONSOLE_INPUT=y* ]] && continue
        [[ "${board}" == qemu_xtensa && "${extra}" == *SHELL=y* ]] && continue
        bazel build --config=lint --keep_going \
            "--platforms=${PLATFORMS[$board]}" "--//build:board=//boards/${board}" \
            "--//build:kconfig_extra=${extra}" //kernel:kernel || status=1
    done
    # Mapping by pages and paging are off by default too, and only for what has an MMU.
    case "${board}" in
        qemu_arm64 | qemu_x86_64 | qemu_cortex_a15 | qemu_cortex_a15f | qemu_arm64_fp | qemu_riscv64_sv39 | qemu_riscv64_sv48 | qemu_riscv64_hyp | qemu_riscv32_sv32)
            for extra in "MM=y" "MM=y,DEMAND_PAGING=y,DEMAND_PAGING_THREAD_STATS=y"; do
                bazel build --config=lint --keep_going \
                    "--platforms=${PLATFORMS[$board]}" "--//build:board=//boards/${board}" \
                    "--//build:kconfig_extra=${extra}" //kernel:kernel || status=1
            done
            ;;
    esac
    # Semihosting is off by default, and only for the arches with its trap, §7.56: each trap, and the console by it.
    case "${board}" in
        qemu_cortex_m0 | mps2_an385 | qemu_cortex_a9 | qemu_cortex_a15 | qemu_cortex_r52 | qemu_arm64 | qemu_riscv32 | qemu_riscv64 | qemu_xtensa | disco_l475_iot1)
            bazel build --config=lint --keep_going \
                "--platforms=${PLATFORMS[$board]}" "--//build:board=//boards/${board}" \
                "--//build:kconfig_extra=SEMIHOST=y,SEMIHOST_CONSOLE=y" //kernel:kernel || status=1
            bazel build --config=lint --keep_going \
                "--platforms=${PLATFORMS[$board]}" "--//build:board=//boards/${board}" \
                "--//build:kconfig_extra=SEMIHOST=y,LOG=y,LOG_BACKEND_SEMIHOST=y,LOG_DICTIONARY_SUPPORT=y" //kernel:kernel || status=1
            ;;
    esac
    # The C library's Rust half, on the boards with a C toolchain (build/c.bzl's C_BOARDS): with the least an image
    # with C has, and with every option of POSIX's and CMSIS's, sockets too where there's networking.
    case "${board}" in
        native_sim | qemu_leon3 | qemu_xtensa) ;;
        *)
            c_all="POSIX_API=y,CMSIS_RTOS_V2=y,FILE_SYSTEM=y,ZVFS_EVENTFD=y,POSIX_THREAD_CPUTIME=y,COMMON_LIBC_THRD=y,BOOTARGS=y"
            [[ "${board}" == qemu_x86_64* ]] && c_all="${c_all},DYNAMIC_BOOTARGS=y"
            [[ "${board}" != qemu_cortex_m0 ]] && c_all="${c_all},NETWORKING=y,NET_IPV4=y,NET_IPV6=y,NET_UDP=y,NET_TCP=y,NET_SOCKETS=y,NET_LOOPBACK=y,NET_SOCKETS_POSIX_NAMES=y,DNS_RESOLVER=y,ZVFS_POLL=y,ZVFS_SELECT=y"
            # And with C++'s part of it, the guards and the atomics a compiler calls out for: §7.80.
            for extra in "DYNAMIC_THREAD=y" "${c_all}" "DYNAMIC_THREAD=y,CPP=y"; do
                bazel build --config=lint --keep_going \
                    "--platforms=${PLATFORMS[$board]}" "--//build:board=//boards/${board}" \
                    "--//build:kconfig_extra=${extra}" //lib/c:hermes_c || status=1
            done
            ;;
    esac
    # Networking's off by default, with most of its code in what it turns on, and industrial networking's
    # with it. Cortex-M0 can't have it.
    # And §7.66's groups, mDNS and DHCPv6, with all of them, and with the responder alone and IPv4 alone.
    if [[ "${board}" != qemu_cortex_m0 ]]; then
        for extra in "NETWORKING=y,NET_IPV4=y,NET_IPV6=y,NET_UDP=y,NET_TCP=y,NET_SOCKETS=y,NET_LOOPBACK=y,NET_DHCPV4=y,NET_IPV4_FRAGMENT=y,NET_IPV6_FRAGMENT=y,NET_IPV6_DAD=y,POLL=y,DNS_RESOLVER=y,SNTP=y,MQTT_LIB=y,COAP=y,HTTP_CLIENT=y,HTTP_SERVER=y,HTTP_SERVER_VERSION_2=y,HTTP2_CLIENT=y,WIREGUARD=y,LORAWAN=y,TFTP_LIB=y,WEBSOCKET_CLIENT=y,CSPRNG=y,NET_TLS=y,NET_TLS_SERVER=y,MQTT_LIB_TLS=y,MODBUS=y,OPCUA_SERVER=y,PTP=y,NET_L2_PTP=y,NET_GPTP=y,NET_IPV4_IGMP=y,NET_IPV4_IGMPV3=y,NET_IPV6_MLD=y,NET_DHCPV6=y,MDNS_RESPONDER=y,DNS_SD=y,MDNS_RESOLVER=y,LOG=y,LOG_BACKEND_NET=y" \
            "NETWORKING=y,NET_IPV4=y,NET_UDP=y,NET_SOCKETS=y,MDNS_RESPONDER=y"; do
            bazel build --config=lint --keep_going \
                "--platforms=${PLATFORMS[$board]}" "--//build:board=//boards/${board}" \
                "--//build:kconfig_extra=${extra}" //kernel:kernel || status=1
        done
    fi
    # The modem subsystem, PPP and LwM2M, on the boards with a modem UART in their devicetree: §7.43.
    case "${board}" in
        qemu_x86_64 | qemu_arm64 | mps2_an385)
            bazel build --config=lint --keep_going \
                "--platforms=${PLATFORMS[$board]}" "--//build:board=//boards/${board}" \
                "--//build:kconfig_extra=NETWORKING=y,NET_IPV4=y,NET_UDP=y,NET_TCP=y,NET_SOCKETS=y,UART_INTERRUPT_DRIVEN=y,MODEM_MODULES=y,NET_L2_PPP=y,NET_PPP=y,MODEM_CELLULAR=y,LWM2M=y,LWM2M_IPSO_TEMP_SENSOR=y" //kernel:kernel || status=1
            ;;
    esac
    # GDB's stub is off by default, and only for the arches that have one, on the boards with a UART for it: §7.58.
    # Stopping at boot and not, and with no threads.
    case "${board}" in
        qemu_x86 | qemu_x86_lakemont | qemu_cortex_a9 | qemu_cortex_a15 | qemu_cortex_a15f)
            for extra in "GDBSTUB=y" "GDBSTUB=y,GDBSTUB_ENTER_IMMEDIATELY=n,MULTITHREADING=n"; do
                bazel build --config=lint --keep_going \
                    "--platforms=${PLATFORMS[$board]}" "--//build:board=//boards/${board}" \
                    "--//build:kconfig_extra=${extra}" //arch/... //kernel:kernel || status=1
            done
            ;;
    esac
    # The shell over telnet, §7.76, on the boards its test runs on.
    case "${board}" in
        qemu_x86_64 | qemu_arm64 | qemu_riscv32 | qemu_riscv64)
            bazel build --config=lint --keep_going \
                "--platforms=${PLATFORMS[$board]}" "--//build:board=//boards/${board}" \
                "--//build:kconfig_extra=NETWORKING=y,NET_IPV4=y,NET_TCP=y,NET_SOCKETS=y,SHELL=y,SHELL_BACKEND_TELNET=y,CSPRNG=y,SSH_SERVER=y" \
                //kernel:kernel || status=1
            # And MCUmgr with no image group, its other groups all and none; and hawkBit.
            for extra in "MCUMGR=y,MCUMGR_TRANSPORT_UDP=y,FILE_SYSTEM=y,MCUMGR_GRP_FS=y,SETTINGS=y,MCUMGR_GRP_SETTINGS=y,TELEMETRY=y,MCUMGR_GRP_STAT=y,SHELL=y,MCUMGR_GRP_SHELL=y" \
                "MCUMGR=y,MCUMGR_TRANSPORT_UDP=y" "NET_TCP=y,HTTP_CLIENT=y,HAWKBIT=y"; do
                bazel build --config=lint --keep_going \
                    "--platforms=${PLATFORMS[$board]}" "--//build:board=//boards/${board}" \
                    "--//build:kconfig_extra=NETWORKING=y,NET_IPV4=y,NET_UDP=y,NET_SOCKETS=y,${extra}" \
                    //kernel:kernel || status=1
            done
            ;;
    esac
    # Zephyr's CTF, §7.76: to RAM on every board, with threads and without, and to the UART chosen for it where
    # there is one.
    for extra in "TRACING=y,TRACING_CTF=y,TRACING_BACKEND_RAM=y,THREAD_NAME=y" \
        "TRACING=y,TRACING_CTF=y,TRACING_BACKEND_RAM=y,MULTITHREADING=n"; do
        bazel build --config=lint --keep_going \
            "--platforms=${PLATFORMS[$board]}" "--//build:board=//boards/${board}" \
            "--//build:kconfig_extra=${extra}" //kernel:kernel || status=1
    done
    case "${board}" in
        qemu_x86_64 | qemu_arm64 | mps2_an385 | qemu_cortex_a15 | qemu_cortex_a15f)
            bazel build --config=lint --keep_going \
                "--platforms=${PLATFORMS[$board]}" "--//build:board=//boards/${board}" \
                "--//build:kconfig_extra=TRACING=y,TRACING_CTF=y,TRACING_BACKEND_UART=y" //kernel:kernel || status=1
            ;;
    esac
    # IEEE 802.15.4, 6LoWPAN and Thread: on the nRF52840 with its RADIO's 802.15.4 node enabled, with compression and
    # fragments and without, and on a 64-bit board with no radio, where only the stack's side builds. §7.50.
    case "${board}" in
        nrf52840dk | qemu_riscv64)
            lowpan="NETWORKING=y,NET_IPV6=y,NET_UDP=y,NET_SOCKETS=y,COAP=y,IEEE802154=y,NET_L2_IEEE802154=y"
            for extra in "${lowpan},NET_L2_THREAD=y" "${lowpan},NET_6LO=n,NET_L2_IEEE802154_FRAGMENT=n"; do
                overlay=()
                [[ "${board}" == nrf52840dk ]] && overlay=(--//build:app_overlay=//samples/lowpan:lowpan_overlay)
                bazel build --config=lint --keep_going \
                    "--platforms=${PLATFORMS[$board]}" "--//build:board=//boards/${board}" "${overlay[@]}" \
                    "--//build:kconfig_extra=${extra}" //kernel:kernel //drivers/... || status=1
            done
            ;;
    esac
    # Zero-latency and direct interrupts, on BASEPRI's cores, with one level kept and two: §7.57.
    case "${board}" in
        mps2_an385 | qemu_cortex_m33 | qemu_cortex_m4f | qemu_cortex_m33_ns)
            for extra in "SRAM_VECTOR_TABLE=y,IRQ_TEST_HOOK=y" "ZERO_LATENCY_IRQS=y,PM=y" "ZERO_LATENCY_IRQS=y,ZERO_LATENCY_LEVELS=2"; do
                bazel build --config=lint --keep_going \
                    "--platforms=${PLATFORMS[$board]}" "--//build:board=//boards/${board}" \
                    "--//build:kconfig_extra=${extra}" //arch/... //drivers/... //kernel:kernel || status=1
            done
            ;;
    esac
    # CPU frequency scaling needs P-states, from its tests' overlay, and has both policies: sifive_u's PLL as the
    # driver, and the stub on the others. §7.48.
    case "${board}" in
        qemu_sifive_u | qemu_riscv64 | mps2_an385)
            for policy in "" ",CPU_FREQ_POLICY_PRESSURE=y"; do
                bazel build --config=lint --keep_going \
                    "--platforms=${PLATFORMS[$board]}" "--//build:board=//boards/${board}" \
                    --//build:app_overlay=//tests/cpu_freq:on_demand_overlay \
                    "--//build:kconfig_extra=CPU_FREQ=y,TELEMETRY=y${policy}" //kernel:kernel //drivers/... || status=1
            done
            ;;
    esac
    # Bluetooth LE, on the one board with a radio, §7.49: every role and SMP, the least, and an observer alone with
    # channel selection #1.
    if [[ "${board}" == nrf52840dk ]]; then
        for extra in "BT=y,BT_PERIPHERAL=y,BT_CENTRAL=y,BT_GATT_CLIENT=y,BT_SMP=y" "BT=y" \
            "BT=y,BT_OBSERVER=y,BT_CTLR_CHAN_SEL_2=n,BT_BROADCASTER=n"; do
            bazel build --config=lint --keep_going \
                "--platforms=${PLATFORMS[$board]}" "--//build:board=//boards/${board}" \
                "--//build:kconfig_extra=${extra}" //kernel:kernel //drivers:drivers || status=1
        done
    fi
    # §7.71's drivers only exist in the images that enable their nodes, by their tests' overlays.
    case "${board}" in
        disco_l475_iot1) drivers3=("//tests/drivers/gpio:stm32_overlay") ;;
        rpi_4b) drivers3=("//tests/drivers/gpio:bcm2711_overlay" "//tests/drivers/i2c:bcm2711_overlay") ;;
        qemu_x86_64 | qemu_arm64) drivers3=("//tests/net:slirp_e1000_overlay" "//tests/gui:ramfb_overlay") ;;
        qemu_x86 | qemu_riscv64) drivers3=("//tests/net:slirp_e1000_overlay") ;;
        qemu_cortex_m3) drivers3=("//tests/net:raw_stellaris_overlay") ;;
        qemu_cortex_m0) drivers3=("//tests/drivers/gpio:nrf_overlay" "//tests/drivers/counter:nrf_overlay" "//tests/drivers/hwinfo:hwinfo_nrf_overlay") ;;
        *) drivers3=() ;;
    esac
    for overlay in "${drivers3[@]}"; do
        bazel build --config=lint --keep_going \
            "--platforms=${PLATFORMS[$board]}" "--//build:board=//boards/${board}" \
            "--//build:app_overlay=${overlay}" //drivers/... //kernel:kernel || status=1
    done
    # §7.81's 8042 with its keyboard and mouse, AHCI and the TPM are off in every board's devicetree, and on by their
    # tests' overlays.
    case "${board}" in
        qemu_x86_64) extras=("//tests/drivers/ps2:input_overlay" "//tests/storage:ahci_overlay" "//tests/drivers/tpm:tis_overlay") ;;
        qemu_x86) extras=("//tests/drivers/ps2:input_overlay") ;;
        qemu_arm64) extras=("//tests/drivers/tpm:tis_device_overlay") ;;
        *) extras=() ;;
    esac
    for overlay in "${extras[@]}"; do
        bazel build --config=lint --keep_going \
            "--platforms=${PLATFORMS[$board]}" "--//build:board=//boards/${board}" \
            "--//build:app_overlay=${overlay}" //drivers/... //kernel:kernel || status=1
    done
    # §7.78's Stellaris UART driven by its interrupts, which only the tests of that turn on.
    if [[ "${board}" == qemu_cortex_m3 ]]; then
        bazel build --config=lint --keep_going \
            "--platforms=${PLATFORMS[$board]}" "--//build:board=//boards/${board}" \
            "--//build:kconfig_extra=UART_INTERRUPT_DRIVEN=y" //drivers/... //kernel:kernel || status=1
    fi
    if [[ "${board}" == qemu_x86_64 ]]; then
        bazel build --config=lint --keep_going \
            "--platforms=${PLATFORMS[$board]}" "--//build:board=//boards/${board}" \
            "--//build:kconfig_extra=RTC_MC146818=n" //drivers/... //kernel:kernel || status=1
    fi
    # Virtio's drivers only exist in an image that enables their devices, which none does by default.
    if [[ "${board}" != native_sim && "${board}" != qemu_cortex_* && "${board}" != qemu_raspi3b && "${board}" != qemu_zynq_a9 && "${board}" != qemu_zcu102 && "${board}" != qemu_versal && "${board}" != qemu_sifive_u && "${board}" != qemu_riscv32e && "${board}" != qemu_riscv32_xip && "${board}" != qemu_malta && "${board}" != qemu_leon3 && "${board}" != qemu_x86 && "${board}" != qemu_x86_lakemont && "${board}" != qemu_xtensa && "${board}" != stm32f4_disco && "${board}" != nrf52840dk && "${board}" != hifive1_revb \
        && "${board}" != disco_l475_iot1 && "${board}" != olimex_stm32_h405 && "${board}" != stm32vl_disco && "${board}" != mps2_an385 \
        && "${board}" != mps2_an521_cpu0 && "${board}" != max78000fthr && "${board}" != rpi_4b \
        && "${board}" != hifive_unleashed_u54 && "${board}" != hifive_unleashed_e51 && "${board}" != rpi_zero_2w && "${board}" != imx8mp_evk_a53 ]]; then
        bazel build --config=lint --keep_going \
            "--platforms=${PLATFORMS[$board]}" "--//build:board=//boards/${board}" \
            --//build:app_overlay=//tests/drivers/virtio:absent_overlay //drivers/... //kernel:kernel || status=1
    fi
    # Nor do DMA's: a board's own controller if it has one, and the simulated one, as those are in overlays.
    case "${board}" in
        qemu_cortex_m33) dma_overlays=(pl08x emul) ;;
        qemu_zynq_a9) dma_overlays=(pl330 emul) ;;
        qemu_zcu102) dma_overlays=(zdma emul) ;;
        qemu_sifive_u) dma_overlays=(pdma emul) ;;
        qemu_x86_64) dma_overlays=(edu emul) ;;
        *) dma_overlays=(emul) ;;
    esac
    for overlay in "${dma_overlays[@]}"; do
        bazel build --config=lint --keep_going \
            "--platforms=${PLATFORMS[$board]}" "--//build:board=//boards/${board}" \
            "--//build:app_overlay=//tests/dma:${overlay}_overlay" //drivers/... //kernel:kernel || status=1
    done
    # Nor does the USB host: tests/usb's overlay enables the controller, on the boards with PCI. Then with
    # each class driver, and without any.
    case "${board}" in
        qemu_x86_64 | qemu_arm64 | qemu_riscv64)
            for extra in "SHELL=y,FILE_SYSTEM=y" "USBH_MSC_CLASS=n,USBH_HID=n,USBH_FTDI=n,USBH_CDC_ACM=n,USBH_HUB=n"; do
                bazel build --config=lint --keep_going \
                    "--platforms=${PLATFORMS[$board]}" "--//build:board=//boards/${board}" \
                    --//build:app_overlay=//tests/usb:storage_overlay "--//build:kconfig_extra=${extra}" \
                    //drivers/... //kernel:kernel || status=1
            done
            ;;
    esac
    # Nor does the USB device stack, §7.64: on the virtual bus with every class, on every board, and on usbredir's
    # controller on the boards with a second UART, chosen for it by tests/usbd's overlay, and with the shell.
    usbd="UDC_DRIVER=y,USB_DEVICE_STACK_NEXT=y,USBD_CDC_ACM_CLASS=y,USBD_HID_SUPPORT=y,USBD_MSC_CLASS=y"
    bazel build --config=lint --keep_going \
        "--platforms=${PLATFORMS[$board]}" "--//build:board=//boards/${board}" \
        "--//build:kconfig_extra=${usbd},UDC_VIRTUAL=y,UHC_VIRTUAL=y" //kernel:kernel || status=1
    case "${board}" in
        qemu_x86_64 | qemu_arm64 | mps2_an385)
            bazel build --config=lint --keep_going \
                "--platforms=${PLATFORMS[$board]}" "--//build:board=//boards/${board}" \
                --//build:app_overlay=//tests/usbd:acm_device_overlay \
                "--//build:kconfig_extra=${usbd},UART_INTERRUPT_DRIVEN=y,UDC_USBREDIR=y,FILE_SYSTEM=y" \
                //kernel:kernel || status=1
            # The classes of §7.77: the network classes, with the stack they're links of, and DFU, with no images
            # but where the board has the bootloader's slots.
            bazel build --config=lint --keep_going \
                "--platforms=${PLATFORMS[$board]}" "--//build:board=//boards/${board}" \
                --//build:app_overlay=//tests/usbd:acm_device_overlay \
                "--//build:kconfig_extra=UDC_DRIVER=y,USB_DEVICE_STACK_NEXT=y,UART_INTERRUPT_DRIVEN=y,UDC_USBREDIR=y,NETWORKING=y,NET_IPV4=y,NET_TCP=y,NET_SOCKETS=y,USBD_CDC_ECM_CLASS=y,USBD_CDC_NCM_CLASS=y,USBD_DFU=y,USBD_LOOPBACK_CLASS=y" \
                //kernel:kernel || status=1
            if [[ "${board}" == qemu_arm64 ]]; then
                bazel build --config=lint --keep_going \
                    "--platforms=${PLATFORMS[$board]}" "--//build:board=//boards/${board}" \
                    --//build:app_overlay=//tests/usbd:acm_device_overlay \
                    "--//build:kconfig_extra=UDC_DRIVER=y,USB_DEVICE_STACK_NEXT=y,UART_INTERRUPT_DRIVEN=y,UDC_USBREDIR=y,USBD_DFU=y,BOOTLOADER_MCUBOOT=y,IMG_MANAGER=y" \
                    //kernel:kernel || status=1
            fi
            # The shell has the console's input, which a UART driven by interrupts can't share.
            bazel build --config=lint --keep_going \
                "--platforms=${PLATFORMS[$board]}" "--//build:board=//boards/${board}" \
                "--//build:kconfig_extra=${usbd},UDC_VIRTUAL=y,SHELL=y" //kernel:kernel || status=1
            ;;
    esac
    # Nor does ivshmem, §7.65, nor what's on it: its doorbell with IPM and the shell, and the IPC service's
    # two backends on its mailbox, as their tests' overlays have them, on the boards with an ivshmem node.
    case "${board}" in
        qemu_x86_64 | qemu_arm64)
            for pair in "//tests/ivshmem:ipm_peer_overlay SHELL=y" \
                "//tests/ipc_service:icmsg_remote_overlay IPC_SERVICE=y" \
                "//tests/ipc_service:rpmsg_remote_overlay IPC_SERVICE=y,SHELL=y" \
                "//tests/ivshmem:plain_peer_overlay IVSHMEM_DOORBELL=n"; do
                bazel build --config=lint --keep_going \
                    "--platforms=${PLATFORMS[$board]}" "--//build:board=//boards/${board}" \
                    "--//build:app_overlay=${pair% *}" "--//build:kconfig_extra=${pair#* }" \
                    //drivers/... //kernel:kernel || status=1
            done
            ;;
    esac
done
if [[ $# -gt 0 ]]; then
    exit "${status}"
fi
# The safety profile (§7.51), with what it turns off really off, on the boards its tests run on.
for board in native_sim qemu_arm64 mps2_an385 qemu_riscv64; do
    echo "=== lint: the safety profile on ${board}"
    bazel build --config=lint --keep_going "--platforms=${PLATFORMS[$board]}" "--//build:board=//boards/${board}" \
        --//build:app_conf=//tests/safety:sync_conf //kernel:kernel //drivers/... || status=1
done
# The TrustZone-M Secure image, in its own configuration: the Non-secure board's, as its Secure side.
# Calls held by the scheduler lock rather than a mutex, which is the other half of hermes::tz.
echo "=== lint: the Secure image of qemu_cortex_m33_ns"
bazel build --config=lint --keep_going --platforms=//build/platforms:cortex_m33 \
    --//build:board=//boards/qemu_cortex_m33_ns --//build:app_conf=//boards/qemu_cortex_m33_ns/secure:secure_conf \
    //boards/qemu_cortex_m33_ns/secure:secure_bin //arch/arm32/tz || status=1
bazel build --config=lint --keep_going --platforms=//build/platforms:cortex_m33 \
    --//build:board=//boards/qemu_cortex_m33_ns --//build:kconfig_extra=ARM_NONSECURE_PREEMPTIBLE_SECURE_CALLS=n \
    //kernel:kernel || status=1
# The samples, each as some of its images build it: see ci/sample_lint_targets.py.
while read -r board conf overlay targets; do
    echo "=== lint: samples on ${board} with ${conf} ${overlay}"
    if [[ -z "${PLATFORMS[$board]:-}" ]]; then
        echo "no platform for ${board} above" >&2
        status=1
        continue
    fi
    flags=("--platforms=${PLATFORMS[$board]}" "--//build:board=//boards/${board}")
    [[ "${conf}" != - ]] && flags+=("--//build:app_conf=${conf}")
    [[ "${overlay}" != - ]] && flags+=("--//build:app_overlay=${overlay}")
    # shellcheck disable=SC2086 # The targets are a list.
    bazel build --config=lint --keep_going "${flags[@]}" ${targets} || status=1
done < <(python3 ci/sample_lint_targets.py)
exit "${status}"
