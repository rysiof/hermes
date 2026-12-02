"""hermes_air_test: several images on Renode at once, their radios on one wireless medium. See docs/DESIGN.md §7.49."""

load(":registry.bzl", "BOARDS")

def _image_of(target):
    return target[DefaultInfo].files.to_list()[0]

def _hermes_air_test_impl(ctx):
    board = BOARDS[ctx.attr.board]
    runner = ctx.attr._runner[DefaultInfo]
    transcripts = {name: f for f, name in [(t[DefaultInfo].files.to_list()[0], n) for t, n in ctx.attr.transcripts.items()]}
    flags = []
    images = []
    for target, name in ctx.attr.nodes.items():
        image = _image_of(target)
        images.append(image)
        flags.append('--node="{}={}"'.format(name, image.short_path))
        kind = ctx.attr.kinds.get(name, "test")
        if kind == "test":
            flags.append('--judge="{}=test"'.format(name))
        else:
            if name not in transcripts:
                fail("node {} is judged as a {}, which needs a transcript".format(name, kind))
            flags.append('--judge="{}={}:{}"'.format(name, kind, transcripts[name].short_path))
        flags += ['--node-command="{}={}"'.format(name, c) for c in ctx.attr.node_commands.get(name, [])]
    flags += ['--command="{}"'.format(c) for c in board.get("renode_commands", [])]
    if ctx.attr.air_check:
        flags.append("--air-check=" + ctx.attr.air_check)
    flags.append("--ccm-model=" + ctx.file._ccm_model.short_path)
    script = ctx.actions.declare_file(ctx.label.name + ".sh")
    ctx.actions.write(
        output = script,
        is_executable = True,
        content = """#!/bin/bash
exec "{runner}" --renode "{renode}" --platform "{platform}" --console "{console}" --timeout {timeout} {flags} "$@"
""".format(
            runner = runner.files_to_run.executable.short_path,
            renode = ctx.executable._renode.short_path,
            platform = ctx.file.renode_platform.short_path,
            console = board["renode_console"],
            timeout = ctx.attr.timeout_secs,
            flags = " ".join(flags),
        ),
    )
    runfiles = ctx.runfiles(files = images + transcripts.values() + [ctx.file.renode_platform, ctx.executable._renode, ctx.file._ccm_model])
    runfiles = runfiles.merge(runner.default_runfiles).merge(ctx.attr._renode[DefaultInfo].default_runfiles)
    return [DefaultInfo(executable = script, runfiles = runfiles)]

_hermes_air_test = rule(
    implementation = _hermes_air_test_impl,
    test = True,
    attrs = {
        "board": attr.string(mandatory = True),
        # Each node's image, which a hermes_image for the board builds or is some other ELF for it, by its name.
        "nodes": attr.label_keyed_string_dict(allow_files = True, mandatory = True),
        # How each is judged, by name: "test", "sample" or "stranger"; a node not here is a test.
        "kinds": attr.string_dict(),
        # The transcript of each sample and stranger, to its node's name.
        "transcripts": attr.label_keyed_string_dict(allow_files = True),
        # Monitor commands for one machine, after its image is loaded.
        "node_commands": attr.string_list_dict(),
        "timeout_secs": attr.int(default = 120),
        # Whether what went on air is checked against the Core Specification, and which channel selection algorithm
        # a connection has to have used: "any", "csa1" or "csa2".
        "air_check": attr.string(values = ["", "any", "csa1", "csa2"]),
        "renode_platform": attr.label(allow_single_file = True, mandatory = True),
        "_renode": attr.label(default = "@renode//:bin", allow_single_file = True, executable = True, cfg = "target"),
        # The nRF52840's CCM, which Renode hasn't got, for Zephyr's controller to encrypt with: §7.67.
        "_ccm_model": attr.label(default = "//tools/qemu_runner:renode/NRF52840_CCM.cs", allow_single_file = True),
        "_runner": attr.label(default = "//tools/qemu_runner:renode_air", executable = True, cfg = "target"),
    },
)

def ficr_address(low, high = 0):
    """Monitor commands that give a machine's FICR its own DEVICEADDR, so that each node has an address of its own:
    `low` is DEVICEADDR[0], `high` the 16 bits of DEVICEADDR[1]. A random static address's top bits are set over it."""
    return [
        'sysbus Tag <0x100000a4, 0x100000a7> \\"DEVICEADDR[0]\\" {}'.format(low),
        'sysbus Tag <0x100000a8, 0x100000ab> \\"DEVICEADDR[1]\\" {}'.format(high),
    ]

def hermes_air_test(name, board, nodes, kinds = {}, transcripts = {}, node_commands = {}, air_check = "any", timeout_secs = 120, size = "medium", tags = []):
    """A test of several machines on one of Renode's boards, with their radios on one BLE medium, `nodes` a
    dictionary of each image to the node's name. Each node's console is judged as `kinds` says, by name: as a
    test, by its test lines and how it ended; as a sample, by a transcript and how it ended; or as a stranger,
    an image that isn't Hermes', by a transcript alone. `transcripts` are the samples' and strangers', each to its
    node's name. The run passes only if every node does, and what went over the medium meets the Core Specification
    by tools/qemu_runner/ble_air_check.py, with a connection by `air_check`'s algorithm among it if that's "csa1" or
    "csa2". See tools/qemu_runner/renode_air.py."""
    _hermes_air_test(
        name = name,
        board = board,
        nodes = nodes,
        kinds = kinds,
        transcripts = transcripts,
        node_commands = node_commands,
        air_check = air_check,
        timeout_secs = timeout_secs,
        renode_platform = BOARDS[board]["renode_platform"],
        size = size,
        tags = tags + ["qemu", "renode", "air"],
    )
