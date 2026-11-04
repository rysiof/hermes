"""Images for the bootloader, and tests of updates: see DESIGN.md §7.38.

`hermes_signed_image` signs what `hermes_image` built for a board, as MCUboot's imgtool would, and
`hermes_boot_test` runs a scenario of boots, losses of power and SMP against a board's flash, with the
bootloader as what QEMU starts.
"""

load("@bazel_skylib//rules:common_settings.bzl", "BuildSettingInfo")
load(":registry.bzl", "BOARDS", "PFLASH_SIZE")

# The boards whose flash QEMU keeps in a file the runner can hand from one run to the next, and whose
# devicetrees have the slots: `virt`'s CFI flash, on 64-bit Arm and both RISC-Vs.
BOOT_BOARDS = ["qemu_arm64", "qemu_riscv32", "qemu_riscv64"]

def _signed_image_impl(ctx):
    out = ctx.actions.declare_file(ctx.label.name + ".bin")
    elf = ctx.attr.image[DefaultInfo].files.to_list()[0]
    args = ["sign", "--key", ctx.file.key.path, "--version", ctx.attr.version, "--header-size", str(ctx.attr.header_size)]
    if ctx.attr.security_counter >= 0:
        args += ["--security-counter", str(ctx.attr.security_counter)]
    if ctx.attr.pad:
        args += ["--pad", ctx.attr.pad]
        if ctx.attr.confirm:
            args.append("--confirm")
    ctx.actions.run(
        executable = ctx.executable._sign,
        arguments = args + [elf.path, out.path],
        inputs = [elf, ctx.file.key],
        outputs = [out],
        mnemonic = "SignImage",
        progress_message = "Signing %{label}",
    )
    return [DefaultInfo(files = depset([out]))]

hermes_signed_image = rule(
    implementation = _signed_image_impl,
    doc = """A board's image, signed for the bootloader in MCUboot's format, to be loaded into RAM where it's
    linked. `image` is a `hermes_image`'s per-board target. With `pad`, a whole slot of that many bytes, with
    the trailer asking for a test, or for good with `confirm`, as imgtool's --pad and --confirm.""",
    attrs = {
        "image": attr.label(mandatory = True),
        "version": attr.string(mandatory = True),
        "header_size": attr.int(default = 32),
        "security_counter": attr.int(default = -1),
        "pad": attr.string(),
        "confirm": attr.bool(),
        "key": attr.label(default = "//tools/image_sign:key", allow_single_file = True),
        "_sign": attr.label(default = "//tools/image_sign", executable = True, cfg = "exec"),
    },
)

def hermes_signed_images(name, image, versions, boards = BOOT_BOARDS, **kwargs):
    """`hermes_signed_image` for each board and each of `versions`, a dictionary of a name to a version, as
    `<name>_<that name>_<board>`, from `<image>_<board>`."""
    for board in boards:
        for suffix, version in versions.items():
            hermes_signed_image(
                name = "{}_{}_{}".format(name, suffix, board),
                image = "{}_{}".format(image, board),
                version = version,
                **kwargs
            )

# How QEMU is told to start a board at the bootloader. AArch64's `virt` starts at the ELF's entry. RISC-V's
# with -bios none starts at the bottom of RAM, which is the application's, so the loader device puts the
# program counter at the bootloader's entry at every reset instead, as a reset vector pointing at a
# bootloader in ROM would. The runner fills in {entry} from the bootloader's ELF file.
_START_AT_BOOTLOADER = {
    "qemu_arm64": [],
    "qemu_riscv32": ["-device", "loader,addr={entry},cpu-num=0"],
    "qemu_riscv64": ["-device", "loader,addr={entry},cpu-num=0"],
}

_PFLASH = ["-drive", "if=pflash,unit=1,format=raw,file={file}"]

def _board_only_transition_impl(_settings, attr):
    return {
        "//command_line_option:platforms": [BOARDS[attr.board]["platform"]],
        "//build:board": "//boards/" + attr.board,
        "//build:app_conf": "//build:empty",
        "//build:app_overlay": "//build:empty",
    }

_board_only_transition = transition(
    implementation = _board_only_transition_impl,
    inputs = [],
    outputs = [
        "//command_line_option:platforms",
        "//build:board",
        "//build:app_conf",
        "//build:app_overlay",
    ],
)

def _one_file(target):
    return target[DefaultInfo].files_to_run.executable or target[DefaultInfo].files.to_list()[0]

def _boot_test_impl(ctx):
    board = BOARDS[ctx.attr.board]
    runner = ctx.attr._runner[DefaultInfo]
    bootloader = ctx.attr.bootloader[DefaultInfo].files.to_list()[0]
    edt = ctx.attr._dts[0][OutputGroupInfo].edt.to_list()[0]
    files = {name: _one_file(target) for target, name in ctx.attr.files.items()}
    qemu_args = board["qemu_args"] + _START_AT_BOOTLOADER[ctx.attr.board] + ctx.attr.qemu_args
    script = ctx.actions.declare_file(ctx.label.name + ".sh")
    ctx.actions.write(
        output = script,
        is_executable = True,
        content = """#!/bin/bash
exec "{runner}" --qemu "{qemu}" --exit-kind {exit} --image "{image}" --console-serial {console_serial} \\
    --timeout {timeout} {qemu_args} {flash_args} --flash-size {flash_size} --layout "{layout}" \\
    --scenario "{scenario}" {files} {transcript} "$@"
""".format(
            runner = runner.files_to_run.executable.short_path,
            qemu = "{}/{}".format(ctx.attr._qemu_dir[BuildSettingInfo].value, board["qemu"]),
            exit = board["exit"],
            image = bootloader.short_path,
            console_serial = board.get("console_serial", 0),
            timeout = ctx.attr.timeout_secs,
            qemu_args = " ".join(['--qemu-arg="{}"'.format(a) for a in qemu_args]),
            flash_args = " ".join(['--flash-arg="{}"'.format(a) for a in _PFLASH]),
            flash_size = PFLASH_SIZE[ctx.attr.board],
            layout = edt.short_path,
            scenario = ctx.file.scenario.short_path,
            files = " ".join(['--scenario-file="{}={}"'.format(name, f.short_path) for name, f in files.items()]),
            transcript = '--transcript="{}"'.format(ctx.file.transcript.short_path) if ctx.file.transcript else "",
        ),
    )
    inputs = [bootloader, edt, ctx.file.scenario] + files.values() + ([ctx.file.transcript] if ctx.file.transcript else [])
    runfiles = ctx.runfiles(files = inputs).merge(runner.default_runfiles)
    for target in ctx.attr.files:
        runfiles = runfiles.merge(target[DefaultInfo].default_runfiles)
    return [DefaultInfo(executable = script, runfiles = runfiles)]

_boot_test = rule(
    implementation = _boot_test_impl,
    test = True,
    attrs = {
        "board": attr.string(mandatory = True, values = BOOT_BOARDS),
        "bootloader": attr.label(mandatory = True),
        "files": attr.label_keyed_string_dict(allow_files = True),
        "scenario": attr.label(mandatory = True, allow_single_file = [".py"]),
        "transcript": attr.label(allow_single_file = True),
        "timeout_secs": attr.int(default = 120),
        "qemu_args": attr.string_list(),
        "_dts": attr.label(default = "//build:dts", cfg = _board_only_transition),
        "_runner": attr.label(default = "//tools/qemu_runner", cfg = "target", executable = True),
        "_qemu_dir": attr.label(default = "//build:qemu_dir"),
    },
)

def hermes_boot_test_for(name, board, scenario, files = {}, bootloader = "//boot/mcuboot:mcuboot", transcript = None, timeout_secs = 120, size = "medium", tags = [], qemu_args = []):
    """One board's run of a scenario: see `hermes_boot_test`."""
    _boot_test(
        name = name,
        board = board,
        bootloader = "{}_{}".format(bootloader, board),
        scenario = scenario,
        files = {label.format(board = board): file_name for label, file_name in files.items()},
        transcript = transcript,
        timeout_secs = timeout_secs,
        qemu_args = qemu_args,
        size = size,
        tags = tags + ["qemu", "boot"],
    )

def hermes_boot_test(name, scenario, boards = BOOT_BOARDS, files = {}, bootloader = "//boot/mcuboot:mcuboot", transcript = None, timeout_secs = 120, size = "medium", tags = [], qemu_args = []):
    """A scenario of boots, losses of power and SMP, as `<name>_<board>` for each board: QEMU starts the
    bootloader, `<bootloader>_<board>`, with the board's flash in a file the runner keeps from one run to the
    next. `files` are what the scenario reads, as a dictionary of label to its name there, `{board}` in a label
    being the board's name. See tools/qemu_runner/boot_bench.py for what a scenario can do."""
    tests = []
    for board in boards:
        hermes_boot_test_for(
            name = "{}_{}".format(name, board),
            board = board,
            scenario = scenario,
            files = files,
            bootloader = bootloader,
            transcript = transcript,
            timeout_secs = timeout_secs,
            size = size,
            tags = tags,
            qemu_args = qemu_args,
        )
        tests.append(":{}_{}".format(name, board))
    native.test_suite(name = name, tests = tests)
