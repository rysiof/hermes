"""User-facing rules: hermes_image and hermes_test."""

load("@bazel_skylib//rules:common_settings.bzl", "BuildSettingInfo")
load("@bazel_skylib//rules:write_file.bzl", "write_file")
load("@rules_rust//rust:defs.bzl", "rust_binary")
load(":module.bzl", "MODULE_RUSTC_FLAGS")
load(":registry.bzl", "ALL_BOARDS", "ALL_QEMU_BOARDS", "BOARDS")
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

def _image_file(ctx):
    return ctx.attr.binary[0][DefaultInfo].files_to_run.executable

def _emulator_command(ctx, board, image):
    """The command line that runs `image` on `board`, with the console on stdout."""
    if "qemu" not in board:
        return '"{}"'.format(image.short_path)
    return '"{}/{}" -nographic -monitor none -serial stdio -no-reboot {} -kernel "{}"'.format(
        ctx.attr._qemu_dir[BuildSettingInfo].value,
        board["qemu"],
        " ".join(board["qemu_args"]),
        image.short_path,
    )

def _hermes_image_impl(ctx):
    src = _image_file(ctx)
    out = ctx.actions.declare_file(ctx.label.name + ".elf")
    ctx.actions.symlink(output = out, target_file = src)
    script = ctx.actions.declare_file(ctx.label.name + ".sh")
    ctx.actions.write(
        output = script,
        is_executable = True,
        content = "#!/bin/bash\nexec {} \"$@\"\n".format(_emulator_command(ctx, BOARDS[ctx.attr.board], out)),
    )
    return [DefaultInfo(files = depset([out]), executable = script, runfiles = ctx.runfiles(files = [out]))]

_hermes_image = rule(
    implementation = _hermes_image_impl,
    executable = True,
    attrs = {
        "_qemu_dir": attr.label(default = "//build:qemu_dir"),
        "board": attr.string(mandatory = True, values = sorted(BOARDS.keys())),
        "binary": attr.label(mandatory = True, cfg = _board_transition),
        "conf": attr.string(),
        "overlay": attr.string(),
    },
)

def _hermes_qemu_test_impl(ctx):
    image = _image_file(ctx)
    board = BOARDS[ctx.attr.board]
    runner = ctx.attr._runner[DefaultInfo]
    script = ctx.actions.declare_file(ctx.label.name + ".sh")
    qemu_args = " ".join(["--qemu-arg=" + a for a in board.get("qemu_args", [])])
    ctx.actions.write(
        output = script,
        is_executable = True,
        content = """#!/bin/bash
exec "{runner}" {emulator} --exit-kind {exit} --image "{image}" \\
    --timeout {timeout} {qemu_args} {extra} "$@"
""".format(
            runner = runner.files_to_run.executable.short_path,
            emulator = '--qemu "{}/{}"'.format(ctx.attr._qemu_dir[BuildSettingInfo].value, board["qemu"]) if "qemu" in board else "",
            exit = board["exit"],
            image = image.short_path,
            timeout = ctx.attr.timeout_secs,
            qemu_args = qemu_args,
            extra = " ".join([
                '--{}="{}"'.format(flag, value)
                for flag, value in (
                    ("expect-problem", ctx.attr.expect_problem),
                    ("expect-output", ctx.attr.expect_output),
                    ("sim-seeds", str(ctx.attr.sim_seeds) if ctx.attr.sim_seeds else ""),
                )
                if value
            ]),
        ),
    )
    runfiles = ctx.runfiles(files = [image]).merge(runner.default_runfiles)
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
        "sim_seeds": attr.int(),
        "_runner": attr.label(
            default = "//tools/qemu_runner",
            cfg = "target",
            executable = True,
        ),
        "_qemu_dir": attr.label(default = "//build:qemu_dir"),
    },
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

def _binary(name, srcs, deps, modules = []):
    env, data = _embedded_modules(name, modules)
    hermes_rust_binary(
        name = name,
        srcs = srcs,
        crate_root = srcs[0],
        linker_script = _LINKER_SCRIPT,
        rustc_flags = _RUSTC_FLAGS,
        rustc_env = env,
        compile_data = data,
        tags = ["manual"],
        deps = ["//arch", "//arch/api", "//kernel", "//kernel/abi", "//kernel/kcore", "//kernel/user"] + deps,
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

def hermes_module(name, srcs, deps = [], visibility = None):
    """A program the kernel can load from memory: an app, service or driver, depending on which
    macro of `hermes_user` it uses. Goes in an image's `modules`, or anywhere else."""
    rust_binary(
        name = name,
        srcs = srcs,
        crate_root = srcs[0],
        edition = "2024",
        rustc_flags = MODULE_RUSTC_FLAGS,
        tags = ["manual"],
        visibility = visibility,
        deps = ["//arch/api", "//kernel/abi", "//kernel/user"] + deps,
    )

def hermes_image(name, srcs, boards = ALL_BOARDS, deps = [], conf = None, overlay = None, modules = []):
    """An application image, built once per board as `<name>_<board>`. `modules` are embedded
    in it, and by default started during boot."""
    _binary(name + "_bin", srcs, deps, modules)
    labels = _config_inputs(name, conf, overlay)
    for board in boards:
        _hermes_image(
            name = "{}_{}".format(name, board),
            board = board,
            binary = ":{}_bin".format(name),
            conf = labels["conf"],
            overlay = labels["overlay"],
        )
    native.filegroup(
        name = name,
        srcs = [":{}_{}".format(name, b) for b in boards],
    )

def hermes_test(name, srcs, boards = ALL_QEMU_BOARDS, deps = [], conf = None, overlay = None, timeout_secs = 30, size = "small", tags = [], expect_problem = "", expect_output = "", sim_seeds = 50, modules = []):
    """A test image run once per board, as `<name>_<board>`.

    On the simulator it also reruns under `sim_seeds` seeds, which vary when interrupts
    arrive. `expect_problem` and `expect_output` are for testing the harness itself: the
    run passes only if the image fails in the way described.
    """
    _binary(name + "_bin", srcs, deps, modules)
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
            sim_seeds = sim_seeds if "qemu" not in BOARDS[board] else 0,
            size = size,
            tags = tags + ["qemu"],
        )
        tests.append(":" + test_name)
    native.test_suite(name = name, tests = tests)
