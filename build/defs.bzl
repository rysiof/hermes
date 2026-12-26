"""User-facing rules: hermes_image and hermes_test."""

load("@bazel_skylib//rules:common_settings.bzl", "BuildSettingInfo")
load("@bazel_skylib//rules:write_file.bzl", "write_file")
load("@rules_rust//rust:defs.bzl", "rust_binary")
load(":boot.bzl", "hermes_boot_test_for", "hermes_signed_images")
load(":c.bzl", "check_c_boards", "hermes_c_library", "is_c")
load(":module.bzl", "MODULE_RUSTC_FLAGS")
load(":registry.bzl", "ALL_BOARDS", "ALL_QEMU_BOARDS", "BOARDS", "EVERY_BOARD", "CPU_RESETS_AT_START", "CPU_RESETS_PER_RESET", "DISK_ARGS", "NO_CONSOLE_IRQ_BOARDS", "PFLASH_SIZE", "SMALL_RAM_BOARDS")
load(":rust.bzl", "hermes_rust_binary")

def _board_transition_impl(_settings, attr):
    return {
        "//command_line_option:platforms": [BOARDS[attr.board]["platform"]],
        "//build:board": "//boards/" + attr.board,
        "//build:app_conf": attr.conf or "//build:empty",
        "//build:app_overlay": attr.overlay or "//build:empty",
    }

_board_transition = transition(
    implementation = _board_transition_impl,
    inputs = [],
    outputs = [
        "//command_line_option:platforms",
        "//build:board",
        "//build:app_conf",
        "//build:app_overlay",
    ],
)

def _image_of(target):
    """The one file a module's target makes, which is what goes on a disk."""
    return target[DefaultInfo].files_to_run.executable or target[DefaultInfo].files.to_list()[0]

def _image_file(ctx):
    return ctx.attr.binary[0][DefaultInfo].files_to_run.executable

def _renode_flags(ctx, board, runner):
    """What tells the runner, with `runner`, or else renode_run.py, to run a board on Renode."""
    prefix = "renode-" if runner else ""
    return " ".join([
        '--renode "{}"'.format(ctx.executable._renode.short_path),
        '--{}platform "{}"'.format(prefix, ctx.file.renode_platform.short_path),
        '--{}console "{}"'.format(prefix, board["renode_console"]),
    ] + ['--{}command="{}"'.format(prefix, c) for c in board.get("renode_commands", [])])

def _renode_runfiles(ctx):
    return ctx.runfiles(files = [ctx.file.renode_platform, ctx.executable._renode]).merge(ctx.attr._renode[DefaultInfo].default_runfiles)

def _emulator_command(ctx, board, image, secure = None):
    """The command line that runs `image` on `board`, with the console on stdout. With `secure`, the
    board's TrustZone-M Secure image, that's what QEMU starts, and `image` is only loaded beside it."""
    if board.get("emulator") == "renode":
        return '"{}" {} --image "{}" --exit-kind {}'.format(
            ctx.executable._renode_run.short_path,
            _renode_flags(ctx, board, False),
            image.short_path,
            board["exit"],
        )
    if "qemu" not in board:
        return '"{}"'.format(image.short_path)
    loading = '-kernel "{}"'.format(image.short_path)
    if secure:
        loading = '-kernel "{}" -device loader,file="{}"'.format(secure.short_path, image.short_path)
    return '"{}/{}" -nographic -monitor none {}-serial stdio -no-reboot {} {}'.format(
        ctx.attr._qemu_dir[BuildSettingInfo].value,
        board["qemu"],
        "-serial null " * board.get("console_serial", 0),
        " ".join(board["qemu_args"]),
        loading,
    )

def _hermes_image_impl(ctx):
    src = _image_file(ctx)
    out = ctx.actions.declare_file(ctx.label.name + ".elf")
    ctx.actions.symlink(output = out, target_file = src)
    script = ctx.actions.declare_file(ctx.label.name + ".sh")
    ctx.actions.write(
        output = script,
        is_executable = True,
        content = "#!/bin/bash\nexec {} \"$@\"\n".format(_emulator_command(ctx, BOARDS[ctx.attr.board], out, ctx.file.secure_image)),
    )
    runfiles = ctx.runfiles(files = [out] + ([ctx.file.secure_image] if ctx.file.secure_image else []))
    if BOARDS[ctx.attr.board].get("emulator") == "renode":
        runfiles = runfiles.merge(_renode_runfiles(ctx)).merge(ctx.attr._renode_run[DefaultInfo].default_runfiles)
    return [DefaultInfo(files = depset([out]), executable = script, runfiles = runfiles)]

# Renode itself, and its board's platform, for boards it runs: BOARDS' `renode_platform`. See docs/DESIGN.md §7.47.
_RENODE_ATTRS = {
    "renode_platform": attr.label(allow_single_file = True),
    "_renode": attr.label(default = "@renode//:bin", allow_single_file = True, executable = True, cfg = "target"),
}

_hermes_image = rule(
    implementation = _hermes_image_impl,
    executable = True,
    attrs = {
        "_qemu_dir": attr.label(default = "//build:qemu_dir"),
        "board": attr.string(mandatory = True, values = sorted(BOARDS.keys())),
        "binary": attr.label(mandatory = True, cfg = _board_transition),
        "conf": attr.string(),
        "overlay": attr.string(),
        # The board's TrustZone-M Secure image, which runs first: BOARDS' `secure_image`.
        "secure_image": attr.label(allow_single_file = True),
        "_renode_run": attr.label(default = "//tools/qemu_runner:renode_run", executable = True, cfg = "target"),
    } | _RENODE_ATTRS,
)

def _hermes_qemu_test_impl(ctx):
    image = _image_file(ctx)
    board = BOARDS[ctx.attr.board]
    runner = ctx.attr._runner[DefaultInfo]
    script = ctx.actions.declare_file(ctx.label.name + ".sh")
    # Quoted, so that an argument with a space in it, as -append's are, stays one.
    qemu_args = " ".join(["'--qemu-arg=" + a.replace("'", "'\\''") + "'" for a in board.get("qemu_args", []) + ctx.attr.qemu_args])
    disk_flags = ""
    if ctx.attr.disk:
        disk_flags = " ".join(
            ["--disk-arg=" + a for a in DISK_ARGS[ctx.attr.disk][ctx.attr.board]] +
            ["--disk-size=" + (PFLASH_SIZE[ctx.attr.board] if ctx.attr.disk == "pflash" else ctx.attr.disk_size)] +
            (["--disk-semihost=disk.bin"] if ctx.attr.disk == "semihost" else []) +
            (["--disk-mkfs=" + ctx.attr.disk_mkfs] if ctx.attr.disk_mkfs else []) +
            ['--disk-put="{}"'.format(f) for f in ctx.attr.disk_put] +
            ['--disk-put-file="{}={}"'.format(name, _image_of(target).short_path) for target, name in ctx.attr.disk_put_files.items()] +
            ['--disk-expect="{}"'.format(f) for f in ctx.attr.disk_expect] +
            ['--disk-expect-listing="{}"'.format(f) for f in ctx.attr.disk_expect_listing] +
            (["--disk-fsck"] if ctx.attr.disk_fsck else []) +
            (['--disk-peer="{}"'.format(ctx.file.disk_peer.short_path)] if ctx.file.disk_peer else []) +
            ['--disk-peer-arg="{}"'.format(a) for a in ctx.attr.disk_peer_args],
        )
    ctx.actions.write(
        output = script,
        is_executable = True,
        content = """#!/bin/bash
exec "{runner}" {emulator} --exit-kind {exit} --image "{image}" {secure}--console-serial {console_serial} \\
    --timeout {timeout} {qemu_args} {disk_flags} {extra} "$@"
""".format(
            runner = runner.files_to_run.executable.short_path,
            emulator = '--qemu "{}/{}"'.format(ctx.attr._qemu_dir[BuildSettingInfo].value, board["qemu"]) if "qemu" in board else (
                _renode_flags(ctx, board, True) if board.get("emulator") == "renode" else ""
            ),
            exit = "power_off" if ctx.attr.power_off else board["exit"],
            console_serial = board.get("console_serial", 0),
            image = image.short_path,
            secure = '--secure-image "{}" '.format(ctx.file.secure_image.short_path) if ctx.file.secure_image else "",
            timeout = ctx.attr.timeout_secs,
            qemu_args = qemu_args,
            disk_flags = disk_flags,
            extra = " ".join([
                '--{}="{}"'.format(flag, value)
                for flag, value in (
                    ("expect-problem", ctx.attr.expect_problem),
                    ("expect-output", ctx.attr.expect_output),
                    ("expect-backtrace", ",".join(ctx.attr.expect_backtrace)),
                    ("sim-seeds", str(ctx.attr.sim_seeds) if ctx.attr.sim_seeds else ""),
                    ("log-expect", ctx.file.log_expect.short_path if ctx.file.log_expect else ""),
                    ("telemetry-expect", ctx.file.telemetry_expect.short_path if ctx.file.telemetry_expect else ""),
                    ("session", ctx.file.session.short_path if ctx.file.session else ""),
                    ("transcript", ctx.file.transcript.short_path if ctx.file.transcript else ""),
                    ("audio-expect", ctx.file.audio_expect.short_path if ctx.file.audio_expect else ""),
                    ("can-peer", ctx.file.can_peer.short_path if ctx.file.can_peer else ""),
                    ("frame-peer", ctx.file.frame_peer.short_path if ctx.file.frame_peer else ""),
                    ("expect-cpu-resets", str(board.get("cpus", 1) * (CPU_RESETS_AT_START + ctx.attr.expect_resets * board.get("cpu_resets_per_reset", CPU_RESETS_PER_RESET)) + (ctx.attr.expect_resets + 1) * board.get("cpu_resets_per_boot", 0)) if ctx.attr.expect_resets else ""),
                )
                if value
            ] + ['--feed="{}"'.format(f.short_path) for f in ctx.files.feed] + ['--golden="{}"'.format(f.short_path) for f in ctx.files.golden] + (
                ['--tap-peer="{}"'.format(ctx.executable.tap_peer.short_path)] if ctx.attr.tap_peer else []
            ) + ['--tap-peer-arg="{}"'.format(ctx.expand_location(a, ctx.attr.tap_peer_data)) for a in ctx.attr.tap_peer_args] + [
                '--host-program="{}"'.format(name)
                for name in ctx.attr.host_programs
            ] + (
                ['--serial-peer="{}"'.format(ctx.file.serial_peer.short_path)] if ctx.file.serial_peer else []
            ) + ['--serial-peer-arg="{}"'.format(a) for a in ctx.attr.serial_peer_args] + [
                '--serial-peer-data="{}"'.format(f.short_path)
                for f in ctx.files.serial_peer_data
            ] + (["--power-cuts={}".format(ctx.attr.power_cuts)] if ctx.attr.power_cuts else []) + (["--coredump"] if ctx.attr.coredump else []) + (["--echo-peer"] if ctx.attr.echo_peer else []) + ['--echo-peer-expect="{}"'.format(e) for e in ctx.attr.echo_peer_expect] + (["--bench"] if ctx.attr.bench else []) + (["--net-peer"] if ctx.attr.net_peer else []) + (["--net-raw-peer"] if ctx.attr.net_raw_peer else []) + [
                '--renode-peer-image="{}"'.format(f.short_path)
                for f in ctx.files.renode_peers
            ] + (['--air-check="{}"'.format(ctx.executable.air_check.short_path)] if ctx.attr.air_check else []) + ['--air-check-arg="{}"'.format(a) for a in ctx.attr.air_check_args] + ['--renode-inject="{}"'.format(a) for a in ctx.attr.renode_inject] + [
                '--semihost-put="{}"'.format(f)
                for f in ctx.attr.semihost_put
            ] + ['--semihost-expect="{}"'.format(f) for f in ctx.attr.semihost_expect] + (
                ['--usbredir-device="{}"'.format(ctx.executable.usbredir_device.short_path)] if ctx.attr.usbredir_device else []
            ) + ['--usbredir-expect="{}"'.format(e) for e in ctx.attr.usbredir_expect] + (
                ['--ivshmem="{}"'.format(ctx.attr.ivshmem)] if ctx.attr.ivshmem else []
            ) + (
                ['--peer-machine="{}"'.format(ctx.executable.peer_machine.short_path)] if ctx.attr.peer_machine else []
            ) + ['--peer-machine-arg="{}"'.format(a) for a in ctx.attr.peer_machine_args] + [
                '--peer-machine-expect="{}"'.format(e)
                for e in ctx.attr.peer_machine_expect
            ] + (
                ['--host-peer="{}"'.format(ctx.executable.host_peer.short_path)] if ctx.attr.host_peer else []
            ) + ['--host-peer-arg="{}"'.format(a) for a in ctx.attr.host_peer_args]),
        ),
    )
    expected = [f for f in (ctx.file.log_expect, ctx.file.telemetry_expect, ctx.file.session, ctx.file.transcript, ctx.file.audio_expect, ctx.file.can_peer, ctx.file.disk_peer, ctx.file.frame_peer, ctx.file.serial_peer) if f] + ctx.files.peer_data
    disk_files = [_image_of(target) for target in ctx.attr.disk_put_files]
    secure = [ctx.file.secure_image] if ctx.file.secure_image else []
    runfiles = ctx.runfiles(files = [image] + expected + disk_files + ctx.files.feed + ctx.files.golden + secure + ctx.files.tap_peer_data + ctx.files.serial_peer_data).merge(runner.default_runfiles)
    if ctx.attr.tap_peer:
        runfiles = runfiles.merge(ctx.attr.tap_peer[DefaultInfo].default_runfiles)
    if ctx.attr.air_check:
        runfiles = runfiles.merge(ctx.attr.air_check[DefaultInfo].default_runfiles)
    if ctx.attr.usbredir_device:
        runfiles = runfiles.merge(ctx.attr.usbredir_device[DefaultInfo].default_runfiles)
    if ctx.attr.peer_machine:
        runfiles = runfiles.merge(ctx.attr.peer_machine[DefaultInfo].default_runfiles)
    if ctx.attr.host_peer:
        runfiles = runfiles.merge(ctx.attr.host_peer[DefaultInfo].default_runfiles)
    runfiles = runfiles.merge(ctx.runfiles(files = ctx.files.renode_peers))
    if board.get("emulator") == "renode":
        runfiles = runfiles.merge(_renode_runfiles(ctx))
    return [DefaultInfo(executable = script, runfiles = runfiles)]

_hermes_qemu_test = rule(
    implementation = _hermes_qemu_test_impl,
    test = True,
    attrs = {
        "board": attr.string(mandatory = True, values = sorted(BOARDS.keys())),
        "binary": attr.label(mandatory = True, cfg = _board_transition),
        "conf": attr.string(),
        "overlay": attr.string(),
        "timeout_secs": attr.int(default = 30),
        "expect_problem": attr.string(),
        "expect_output": attr.string(),
        "expect_backtrace": attr.string_list(),
        "log_expect": attr.label(allow_single_file = True),
        "telemetry_expect": attr.label(allow_single_file = True),
        "session": attr.label(allow_single_file = True),
        "transcript": attr.label(allow_single_file = True),
        "audio_expect": attr.label(allow_single_file = True),
        "disk_put_files": attr.label_keyed_string_dict(allow_files = True, cfg = _board_transition),
        "sim_seeds": attr.int(),
        "expect_resets": attr.int(),
        "power_off": attr.bool(),
        "disk": attr.string(),
        "disk_size": attr.string(),
        "disk_mkfs": attr.string(),
        "disk_put": attr.string_list(),
        "disk_expect": attr.string_list(),
        "disk_expect_listing": attr.string_list(),
        "qemu_args": attr.string_list(),
        "disk_fsck": attr.bool(),
        "disk_peer": attr.label(allow_single_file = True),
        "disk_peer_args": attr.string_list(),
        "power_cuts": attr.int(),
        "coredump": attr.bool(),
        "bench": attr.bool(),
        "echo_peer": attr.bool(),
        "echo_peer_expect": attr.string_list(),
        "net_peer": attr.bool(),
        "net_raw_peer": attr.bool(),
        "can_peer": attr.label(allow_single_file = True),
        "frame_peer": attr.label(allow_single_file = True),
        "peer_data": attr.label_list(allow_files = True),
        "tap_peer": attr.label(executable = True, cfg = "target"),
        "tap_peer_args": attr.string_list(),
        "host_programs": attr.string_list(),
        "tap_peer_data": attr.label_list(allow_files = True),
        "serial_peer": attr.label(allow_single_file = True),
        "serial_peer_args": attr.string_list(),
        "serial_peer_data": attr.label_list(allow_files = True),
        "feed": attr.label_list(allow_files = True),
        "golden": attr.label_list(allow_files = True),
        "secure_image": attr.label(allow_single_file = True),
        # Other nodes, each a hermes_image of the same board, in machines of their own on one 802.15.4
        # medium on Renode, and what checks what went over it: see docs/DESIGN.md §7.50.
        "renode_peers": attr.label_list(allow_files = True),
        "air_check": attr.label(executable = True, cfg = "target"),
        "air_check_args": attr.string_list(),
        "renode_inject": attr.string_list(),
        "semihost_put": attr.string_list(),
        "semihost_expect": attr.string_list(),
        # A USB device in a QEMU of its own, a hermes_image of a board with a second UART, on usbredir's socket:
        # see docs/DESIGN.md §7.64.
        "usbredir_device": attr.label(executable = True, cfg = "target"),
        "usbredir_expect": attr.string_list(),
        # Two machines sharing memory, and doorbells between them, through ivshmem: "SIZE:VECTORS" served
        # by tools/ivshmem, another hermes_image in a QEMU of its own, and perhaps a program on the host
        # as a third peer. See docs/DESIGN.md §7.65.
        "ivshmem": attr.string(),
        "peer_machine": attr.label(executable = True, cfg = "target"),
        "peer_machine_args": attr.string_list(),
        "peer_machine_expect": attr.string_list(),
        "host_peer": attr.label(executable = True, cfg = "exec"),
        "host_peer_args": attr.string_list(),
        "_runner": attr.label(
            default = "//tools/qemu_runner",
            cfg = "target",
            executable = True,
        ),
        "_qemu_dir": attr.label(default = "//build:qemu_dir"),
    } | _RENODE_ATTRS,
)

_LINKER_SCRIPT = select({
    "//build/platforms:is_sim": None,
    "//conditions:default": "//build:linker_script",
})

_RUSTC_FLAGS = select({
    # The target defaults to static-pie, but the boot trampoline uses absolute addresses.
    "//build/platforms:is_x86_64": ["-Crelocation-model=static"],
    "//conditions:default": [],
})

def _embedded_modules(name, modules):
    """The code that puts `modules` in an image, and what compiling it needs."""
    if not modules:
        table = "//build:no_modules.rs"
    else:
        table = name + "_modules_rs"
        write_file(
            name = table,
            out = name + "_modules.rs",
            content = [
                """const _: () = {{
    #[used]
    #[unsafe(link_section = "hermes_modules")]
    static MODULE: $crate_loader::Embedded = $crate_loader::Embedded {{
        image: include_bytes!(env!("HERMES_MODULE_{}")),
    }};
}};""".format(i).replace("$crate_loader", "hermes::loader")
                for i in range(len(modules))
            ],
        )
    env = {"HERMES_EMBEDDED_MODULES": "$(execpath {})".format(table)}
    for i, module in enumerate(modules):
        env["HERMES_MODULE_{}".format(i)] = "$(execpath {})".format(module)
    return env, [table] + modules

def _c_main(name, args):
    """A Rust crate root for an image that's all C: it runs C's `main` on the main thread, with `args` as
    its `argv` after the program's name, and ends the image with what that returns."""
    argv = ", ".join(['c"{}"'.format(a.replace("\\", "\\\\").replace('"', '\\"')) for a in [name.removesuffix("_bin")] + args])
    write_file(
        name = name + "_main_rs",
        out = name + "_main.rs",
        content = [
            "//! Generated by build/defs.bzl for an image whose sources are all C.",
            "#![no_std]",
            "#![no_main]",
            "extern crate hermes_c;",
            "fn entry() {",
            "    hermes_c::run_main(&[{}]);".format(argv),
            "}",
            "hermes::main!(entry);",
        ],
    )
    return ":" + name + "_main_rs"

def _binary(name, srcs, deps, modules = [], compile_data = [], c = None):
    """`c` is what an image with C in its `srcs` says of it: `copts`, `includes`, `deps` of other C libraries,
    and the `args` C's `main` is given, when there's no Rust to call it."""
    c_srcs = [s for s in srcs if is_c(s)]
    srcs = [s for s in srcs if not is_c(s)]
    link_deps = []
    if c_srcs or (c and c.get("deps")):
        c = c or {}
        hermes_c_library(
            name = name + "_c",
            srcs = c_srcs,
            copts = c.get("copts", []),
            includes = c.get("includes", []),
            deps = c.get("deps", []),
        )
        deps = deps + ["//lib/c:hermes_c"]
        link_deps = [":" + name + "_c"]
        if not srcs:
            srcs = [_c_main(name, c.get("args", []))]
    env, data = _embedded_modules(name, modules)
    hermes_rust_binary(
        name = name,
        srcs = srcs,
        crate_root = srcs[0],
        linker_script = _LINKER_SCRIPT,
        rustc_flags = _RUSTC_FLAGS,
        rustc_env = env,
        compile_data = data + compile_data,
        tags = ["manual"],
        deps = ["//arch", "//arch/api", "//kernel", "//kernel/abi", "//kernel/kcore", "//kernel/user"] + deps,
        link_deps = link_deps,
    )

def _config_inputs(name, conf, overlay):
    """Wraps per-image config files so a label_flag can point at them."""
    labels = {}
    for kind, src in (("conf", conf), ("overlay", overlay)):
        if src:
            native.filegroup(
                name = "{}_{}".format(name, kind),
                srcs = [src],
                visibility = ["//visibility:public"],
            )
            labels[kind] = str(native.package_relative_label(":{}_{}".format(name, kind)))
        else:
            labels[kind] = ""
    return labels

def _signed_module_impl(ctx):
    out = ctx.actions.declare_file(ctx.label.name)
    module = ctx.attr.module[DefaultInfo].files_to_run.executable
    ctx.actions.run(
        executable = ctx.executable._sign,
        arguments = ["sign", ctx.file.key.path, module.path, out.path],
        inputs = [module, ctx.file.key],
        outputs = [out],
        mnemonic = "SignModule",
        progress_message = "Signing %{label}",
    )
    return [DefaultInfo(files = depset([out]), executable = out)]

_signed_module = rule(
    implementation = _signed_module_impl,
    executable = True,
    attrs = {
        "module": attr.label(mandatory = True),
        "key": attr.label(default = "//tools/module_sign:key", allow_single_file = True),
        "_sign": attr.label(default = "//tools/module_sign", executable = True, cfg = "exec"),
    },
)

def hermes_module(name, srcs, deps = [], visibility = None):
    """A program the kernel can load from memory: an app, service or driver, depending on which
    macro of `hermes_user` it uses. Goes in an image's `modules`, or anywhere else.

    `name` is signed with the key `--//tools/module_sign:key` says, for CONFIG_MODULE_SIG, and
    `<name>_unsigned` is the same without, which a kernel without CONFIG_MODULE_SIG_FORCE takes too."""
    rust_binary(
        name = name + "_unsigned",
        srcs = srcs,
        crate_root = srcs[0],
        edition = "2024",
        rustc_flags = MODULE_RUSTC_FLAGS,
        tags = ["manual"],
        visibility = visibility,
        deps = ["//arch/api", "//kernel/abi", "//kernel/user"] + deps,
    )
    _signed_module(
        name = name,
        module = ":" + name + "_unsigned",
        tags = ["manual"],
        visibility = visibility,
    )

def hermes_image(name, srcs, boards = ALL_BOARDS, deps = [], conf = None, overlay = None, modules = [], compile_data = [], c = None):
    """An application image, built once per board as `<name>_<board>`. `modules` are embedded
    in it, and by default started during boot. `compile_data` is what `include!` needs alongside `srcs`.
    `srcs` can be C, or have C in them, as `_binary` says, on the boards build/c.bzl's C_BOARDS lists."""
    if [s for s in srcs if is_c(s)] or c:
        check_c_boards(name, boards)
    _binary(name + "_bin", srcs, deps, modules, compile_data, c)
    labels = _config_inputs(name, conf, overlay)
    for board in boards:
        _hermes_image(
            name = "{}_{}".format(name, board),
            board = board,
            binary = ":{}_bin".format(name),
            conf = labels["conf"],
            overlay = labels["overlay"],
            secure_image = BOARDS[board].get("secure_image"),
            renode_platform = BOARDS[board].get("renode_platform"),
        )
    native.filegroup(
        name = name,
        srcs = [":{}_{}".format(name, b) for b in boards],
    )

def _cpu_tags(board, tags):
    """A board's CPUs each run on a host thread of their own, so a run of it books as many of Bazel's: a
    host running more emulated CPUs than it has makes their clocks jump, and tests of time then fail."""
    cpus = BOARDS[board].get("cpus", 1)
    if cpus <= 1 or [t for t in tags if t.startswith("cpu:")]:
        return []
    return ["cpu:{}".format(cpus)]

def _bazel_timeout(size, timeout_secs):
    """How long Bazel gives a test that gives itself `timeout_secs`: always longer, and at least what its size
    gets. The runner has to be the one that gives up, as only it says how far the image got."""
    of_size = {"small": 60, "medium": 300, "large": 900, "enormous": 3600}[size]
    for seconds, timeout in [(60, "short"), (300, "moderate"), (900, "long"), (3600, "eternal")]:
        if seconds >= of_size and seconds > timeout_secs:
            return timeout
    fail("no test can take {} s".format(timeout_secs))

def hermes_test(name, srcs, boards = ALL_QEMU_BOARDS, deps = [], conf = None, overlay = None, timeout_secs = 30, size = "small", tags = [], expect_problem = "", expect_output = "", expect_backtrace = [], sim_seeds = 50, modules = [], disk = "", disk_size = "", disk_mkfs = "", disk_put = [], disk_expect = [], disk_fsck = False, log_expect = None, telemetry_expect = None, expect_resets = 0, power_off = False, qemu_args = [], bench = False, compile_data = [], disk_expect_listing = [], session = None, net_peer = False, net_raw_peer = False, audio_expect = None, can_peer = None, feed = [], disk_peer = None, disk_peer_args = [], power_cuts = 0, coredump = False, frame_peer = None, peer_data = [], tap_peer = None, tap_peer_args = [], tap_peer_data = [], host_programs = [], serial_peer = None, serial_peer_args = [], serial_peer_data = [], golden = [], echo_peer = False, echo_peer_expect = [], c = None, renode_peers = [], air_check = None, air_check_args = [], renode_inject = [], semihost_put = [], semihost_expect = [], usbredir_device = None, usbredir_expect = [], ivshmem = "", peer_machine = None, peer_machine_args = [], peer_machine_expect = [], host_peer = None, host_peer_args = []):
    """A test image run once per board, as `<name>_<board>`.

    On the simulator it also reruns under `sim_seeds` seeds, which vary when interrupts
    arrive. `expect_problem` and `expect_output` are for testing the harness itself: the
    run passes only if the image fails in the way described.


    `disk` attaches a disk image of `disk_size` as a kind in `DISK_ARGS`. Tools from the
    host prepare and check it, so that other systems' view of it gets tested as well: `disk_mkfs`
    formats it first as "12", "16" or "32", `disk_put` copies `NAME=text` files onto it, and
    afterwards `disk_fsck` runs fsck.fat, `disk_expect` checks for `NAME=text` files, and
    `disk_expect_listing` for `NAME=text` where mtools' listing of a file has to include the text.

    `log_expect` is a file holding exactly what the image logs, with no times or threads, once
    `tools/log_decode` has decoded its console. `telemetry_expect` holds lines that the telemetry
    the image prints has to include, for the same tool to decode.

    `expect_resets` lets the machine reset rather than ending the run, which QEMU's `-no-reboot`
    otherwise does, and checks by QEMU's own log that the machine really reset that many times. On
    the simulator a reset is the process replacing itself, which nothing outside can see. A test
    using this reports its cases by hand, across boots, with `hermes::test::{begin, case, finish}`.

    `power_off` expects the run to end by the machine turning itself off, rather than by the board's
    usual way of ending a test.

    `compile_data` is what `include!` needs alongside `srcs`.

    `qemu_args` adds to QEMU's command line, for what a test needs on the machine with it.

    `echo_peer` gives QEMU a serial line, at `{echo_peer_fd}` in `qemu_args`, with
    `tools/qemu_runner/echo_peer.py` on the other end, which has to have been sent each of `echo_peer_expect`.

    `bench` lets the image ask for what it can't do by itself, such as moving a line outside the
    machine, with `hermes::test::bench`. See `Bench` in `tools/qemu_runner`. `golden` is reference PPMs, for the
    bench's `golden` to hold QEMU's screen to, by `screendump`.

    `net_peer` runs `tools/net_peer` alongside, for an image on QEMU's `-netdev user` to reach, with its port in
    `{peer_mac}` in `qemu_args`. `net_raw_peer` runs its frame-level half, for `-netdev socket,connect=` at
    `{raw_port}`.

    `can_peer` is a Python script run on Linux's own CAN stack, on a vcan interface in a namespace of the
    run's own, which `qemu_args` join with `can-host-socketcan,if=vcan0`: see `tools/qemu_runner/can_peer.py`.
    `frame_peer` is a Python script on the far end of QEMU's `-netdev socket,connect=127.0.0.1:{frame_port}`,
    given Ethernet frames: see `tools/qemu_runner/frame_peer.py`. Both have the runner's imports, python-canopen
    among them, and `peer_data` is files either reads, by their paths from the workspace's root.

    `tap_peer` is a program run on Linux's own network stack, at the far end of a tap device in a namespace of
    the run's own, which `qemu_args` take with `-netdev tap,id=n0,ifname=tap0,script=no,downscript=no`. It's
    given `tap_peer_args`, in which `$(rootpath ...)` of `tap_peer_data` is where those are: see
    `tools/qemu_runner/tap_peer.py`.

    `host_programs` are programs of the host's that a peer runs. Without one of them the test is passed over, or
    fails if the run refuses that: see `tools/qemu_runner/host_tools.py`.

    `session` is a file of lines to feed the image's input, by its real serial port, and the replies
    to check as they'd appear on a terminal: see `parse_session` in `tools/qemu_runner`. Without
    it, the image's input is empty. The run still has to end by itself, with the usual lines.

    `audio_expect` is a file of the tones the image has to play, for QEMU to record to `{audio_wav}` in
    `qemu_args` with `-audiodev wav`, and `tools/qemu_runner/audio_check.py` to check afterwards.
    `feed` is files of bytes for the image's input instead, each sent whole when the image prints a line
    `HERMES-FEED`, in order: for what isn't text, such as a receiver's frames. See `Feeder` in
    `tools/qemu_runner`.

    `semihost_put` is `NAME=text` files that QEMU's directory has before the run, a directory of the test's
    own in `TEST_TMPDIR` where the paths an image opens by semihosting are, and `semihost_expect` is
    `NAME=text` files it must have after. See `prepare_semihost` in `tools/qemu_runner`.

    `disk_peer` is a Python script with `prepare(path, args)` and `check(path, args)`, run on the disk before
    and after, for filesystems the host's FAT tools don't know; `disk_peer_args` are its `args`.

    `power_cuts` kills QEMU that many times while the image writes to its disk, which outlives each, and then
    judges one last boot on that disk: see `tools/qemu_runner/power_cut.py`. QEMU boards only.

    `serial_peer` is a Python script run alongside on the host, for what's on the far end of a serial line or a
    network: it's told `--socket PATH`, a Unix socket it listens on for QEMU's `-serial unix:{serial_peer}` in
    `qemu_args`, then `serial_peer_args`, and `--data PATH` for each of `serial_peer_data`. Its line `READY k=v ...`
    puts each `{peer:k}` in `qemu_args`; its lines `PROBLEM ...`, said as it ends, fail the run. See
    `tools/qemu_runner/serial_peer.py`.

    `coredump` expects the image to end in a fatal error, with a core dump on its console that decodes, by
    Zephyr's parser and by GDB, to what the image said: see `tools/qemu_runner/coredump_check.py`.

    `srcs` can be C, which `c` says more about, as for `hermes_image`. A test in C reports its cases as
    `hermes/test.h` has it.

    `usbredir_device` is a USB device for the test's host controller: a `hermes_image`'s `<name>_<board>`, of a
    board with a second UART for its device controller's usbredir, run in a QEMU of its own on the socket that
    `{usbredir}` in `qemu_args` is, for the test's `-chardev socket,...,path={usbredir},server=on,wait=off` and
    `-device usb-redir`. Its console has to include each of `usbredir_expect`. See
    `tools/qemu_runner/usbredir_peer.py`.

    `ivshmem`, as "SIZE:VECTORS", has the runner serve that much shared memory, with that many doorbells to each
    peer, from `tools/ivshmem`: `{ivshmem_shm}` and `{ivshmem_socket}` in `qemu_args` and `peer_machine_args`
    are its file and socket. `peer_machine` is another `hermes_image`'s `<name>_<board>`, run in a QEMU of its
    own with `peer_machine_args` added, whose console has to include each of `peer_machine_expect`; `host_peer`
    is a program on the host, given `host_peer_args`, that has to end by itself with 0. See
    `tools/qemu_runner/peer_machine.py` and docs/DESIGN.md §7.65.

    `renode_peers` are other nodes on Renode, each the name of a `hermes_image` whose `<name>_<board>` is run
    in a machine of its own beside the test's, their radios on one IEEE 802.15.4 medium, their consoles' lines
    in the output as `nodeN: ...`, and what's on the air captured: see `tools/qemu_runner/renode_radio.py`.
    `air_check` is a program given that capture, `--pcap PATH`, and `air_check_args`, which fails the run by
    its exit status: see `tools/lowpan_peer/air_check.py`. `renode_inject` are frames made elsewhere, as
    `TEXT=PSDU,...` in hex, put on the air when the test's node prints a line with TEXT in it.
    """
    if [s for s in srcs if is_c(s)] or c:
        check_c_boards(name, boards)
    _binary(name + "_bin", srcs, deps, modules, compile_data, c)
    labels = _config_inputs(name, conf, overlay)
    tests = []
    for board in boards:
        test_name = "{}_{}".format(name, board)
        _hermes_qemu_test(
            name = test_name,
            board = board,
            binary = ":{}_bin".format(name),
            conf = labels["conf"],
            overlay = labels["overlay"],
            timeout_secs = timeout_secs,
            expect_problem = expect_problem,
            expect_output = expect_output,
            expect_backtrace = expect_backtrace,
            log_expect = log_expect,
            telemetry_expect = telemetry_expect,
            session = session,
            audio_expect = audio_expect if "qemu" in BOARDS[board] else None,
            sim_seeds = sim_seeds if BOARDS[board]["exit"] == "process" else 0,
            expect_resets = expect_resets if "qemu" in BOARDS[board] else 0,
            power_off = power_off,
            disk = disk,
            disk_size = disk_size,
            disk_mkfs = disk_mkfs,
            disk_put = disk_put,
            disk_expect = disk_expect,
            disk_expect_listing = disk_expect_listing,
            qemu_args = qemu_args if "qemu" in BOARDS[board] else [],
            disk_fsck = disk_fsck,
            bench = bench,
            echo_peer = echo_peer,
            echo_peer_expect = echo_peer_expect,
            net_peer = net_peer and "qemu" in BOARDS[board],
            net_raw_peer = net_raw_peer and "qemu" in BOARDS[board],
            can_peer = can_peer if "qemu" in BOARDS[board] else None,
            frame_peer = frame_peer if "qemu" in BOARDS[board] else None,
            peer_data = peer_data if "qemu" in BOARDS[board] else [],
            tap_peer = tap_peer if "qemu" in BOARDS[board] else None,
            tap_peer_args = tap_peer_args if "qemu" in BOARDS[board] else [],
            tap_peer_data = tap_peer_data if "qemu" in BOARDS[board] else [],
            host_programs = host_programs,
            feed = feed,
            golden = golden if "qemu" in BOARDS[board] else [],
            disk_peer = disk_peer,
            disk_peer_args = disk_peer_args,
            power_cuts = power_cuts if "qemu" in BOARDS[board] else 0,
            coredump = coredump,
            serial_peer = serial_peer if "qemu" in BOARDS[board] else None,
            serial_peer_args = serial_peer_args,
            serial_peer_data = serial_peer_data if "qemu" in BOARDS[board] else [],
            renode_peers = ["{}_{}".format(p, board) for p in renode_peers],
            air_check = air_check,
            air_check_args = air_check_args,
            renode_inject = renode_inject,
            semihost_put = semihost_put,
            semihost_expect = semihost_expect,
            usbredir_device = usbredir_device if "qemu" in BOARDS[board] else None,
            usbredir_expect = usbredir_expect,
            ivshmem = ivshmem,
            peer_machine = peer_machine if "qemu" in BOARDS[board] else None,
            peer_machine_args = peer_machine_args,
            peer_machine_expect = peer_machine_expect,
            host_peer = host_peer,
            host_peer_args = host_peer_args,
            secure_image = BOARDS[board].get("secure_image"),
            renode_platform = BOARDS[board].get("renode_platform"),
            size = size,
            timeout = _bazel_timeout(size, timeout_secs),
            tags = tags + _cpu_tags(board, tags) + ["qemu"] + (["renode"] if BOARDS[board].get("emulator") == "renode" else []) + (["small_ram"] if board in SMALL_RAM_BOARDS else []) + (["no_console_irq"] if board in NO_CONSOLE_IRQ_BOARDS else []),
        )
        tests.append(":" + test_name)
    native.test_suite(name = name, tests = tests)

def hermes_sample(name, srcs, transcript, boards = EVERY_BOARD, deps = [], conf = None, overlay = None, modules = [], compile_data = [], timeout_secs = 60, size = "small", disk = "", disk_size = "", disk_mkfs = "", disk_put_files = {}, qemu_args = [], session = None, net_peer = False, audio_expect = None, feed = [], boot = None, expect_resets = 0, can_peer = None, frame_peer = None, peer_data = [], tap_peer = None, tap_peer_args = [], tap_peer_data = [], serial_peer = None, serial_peer_args = [], serial_peer_data = [], bench = False, golden = [], c = None, renode_peers = [], air_check = None, air_check_args = [], renode_inject = [], tags = [], ivshmem = "", peer_machine = None, peer_machine_args = [], peer_machine_expect = []):
    """A sample: an image per board to run, as `<name>_<board>`, just as `hermes_image` makes, and a
    test per board, as `<name>_test_<board>`, that runs it and holds what it prints to `transcript`.

    A transcript is one regular expression per line, each for a whole line the sample has to print,
    in order, with anything else allowed between. Lines starting with `#` are comments. A sample
    passes by ending as its board's tests do, having printed all of it, and without any test lines.

    `disk_put_files` puts what targets build, such as modules, on the disk before the run, as a
    dictionary of the target to the name it has there. The rest, `feed`, `expect_resets`, `tap_peer`, `bench` and
    `golden` among them, are as for `hermes_test`. A sample with a bench has to run as well without one, as `bazel run`
    has none.

    `renode_peers` are images, one per board, of other nodes beside the sample on Renode, each `<image>_<board>`
    of a `hermes_image`, and `air_check` what holds what went over their radios to the protocols: see
    `hermes_test`.

    `boot` runs the sample under the bootloader instead, as `hermes_boot_test` does: a dictionary with the
    `scenario` that drives it and `versions`, a name for each version of the sample to sign, as the scenario
    reads it, to that version. The transcript is then held to all the runs' text. See build/boot.bzl.

    `peer_machine` is a `hermes_image` of the same boards, run beside each board's test in a QEMU of its own, with
    `ivshmem`, `peer_machine_args` and `peer_machine_expect` as `hermes_test` has them.

    `tags` go on each board's test, beside its own: `cpu:N`, for one, reserves cores for a run that needs them.
    """
    hermes_image(name, srcs, boards = boards, deps = deps, conf = conf, overlay = overlay, modules = modules, compile_data = compile_data, c = c)
    if boot:
        hermes_signed_images(name = name + "_signed", image = ":" + name, versions = boot["versions"], boards = boards)
        for board in boards:
            hermes_boot_test_for(
                name = "{}_test_{}".format(name, board),
                board = board,
                scenario = boot["scenario"],
                files = {":{}_signed_{}_{}".format(name, version, board): version for version in boot["versions"]},
                transcript = transcript,
                timeout_secs = timeout_secs,
                size = size,
                tags = ["sample"],
            )
        native.test_suite(name = name + "_test", tests = [":{}_test_{}".format(name, board) for board in boards])
        return
    conf_label = str(native.package_relative_label(":{}_conf".format(name))) if conf else ""
    overlay_label = str(native.package_relative_label(":{}_overlay".format(name))) if overlay else ""
    tests = []
    for board in boards:
        test_name = "{}_test_{}".format(name, board)
        on_qemu = "qemu" in BOARDS[board]
        _hermes_qemu_test(
            name = test_name,
            board = board,
            binary = ":{}_bin".format(name),
            conf = conf_label,
            overlay = overlay_label,
            timeout_secs = timeout_secs,
            transcript = transcript,
            session = session,
            audio_expect = audio_expect if on_qemu else None,
            # Every sample also goes through the simulator's seeds, as tests do, but fewer of them.
            sim_seeds = 10 if BOARDS[board]["exit"] == "process" else 0,
            disk = disk,
            disk_size = disk_size,
            disk_mkfs = disk_mkfs,
            disk_put_files = disk_put_files,
            qemu_args = qemu_args if on_qemu else [],
            net_peer = net_peer and on_qemu,
            can_peer = can_peer if on_qemu else None,
            frame_peer = frame_peer if on_qemu else None,
            peer_data = peer_data if on_qemu else [],
            tap_peer = tap_peer if on_qemu else None,
            tap_peer_args = tap_peer_args if on_qemu else [],
            tap_peer_data = tap_peer_data if on_qemu else [],
            serial_peer = serial_peer if on_qemu else None,
            serial_peer_args = serial_peer_args,
            serial_peer_data = serial_peer_data if on_qemu else [],
            feed = feed,
            bench = bench and on_qemu,
            golden = golden if on_qemu else [],
            expect_resets = expect_resets if on_qemu else 0,
            renode_peers = ["{}_{}".format(p, board) for p in renode_peers],
            air_check = air_check,
            air_check_args = air_check_args,
            renode_inject = renode_inject,
            ivshmem = ivshmem if on_qemu else "",
            peer_machine = "{}_{}".format(peer_machine, board) if peer_machine and on_qemu else None,
            peer_machine_args = peer_machine_args,
            peer_machine_expect = peer_machine_expect,
            secure_image = BOARDS[board].get("secure_image"),
            renode_platform = BOARDS[board].get("renode_platform"),
            size = size,
            timeout = _bazel_timeout(size, timeout_secs),
            tags = tags + _cpu_tags(board, tags) + ["qemu", "sample"] + (["renode"] if BOARDS[board].get("emulator") == "renode" else []) + (["small_ram"] if board in SMALL_RAM_BOARDS else []) + (["no_console_irq"] if board in NO_CONSOLE_IRQ_BOARDS else []),
        )
        tests.append(":" + test_name)
    native.test_suite(name = name + "_test", tests = tests)

def hermes_secure_image(name, srcs, board, conf, linker_script, deps = []):
    """The TrustZone-M Secure image of `board`, which QEMU starts, and which starts the board's own
    image in Non-secure state: see `docs/DESIGN.md` §7.40. It's built against that board's devicetree
    and Kconfig, with `conf` on top to say it's the Secure side, but with none of the kernel: it's
    `srcs` and `hermes_tz` alone, laid out by `linker_script`. The board names it in BOARDS as its
    `secure_image`."""
    hermes_rust_binary(
        name = name + "_bin",
        srcs = srcs,
        crate_root = srcs[0],
        linker_script = linker_script,
        tags = ["manual"],
        deps = ["//arch/arm32/tz"] + deps,
    )
    labels = _config_inputs(name, conf, None)
    _hermes_image(
        name = name,
        board = board,
        binary = ":" + name + "_bin",
        conf = labels["conf"],
        visibility = ["//visibility:public"],
    )
