"""Assembles the final linker script for the current board."""

load(":board.bzl", "BoardInfo")

def _impl(ctx):
    out = ctx.actions.declare_file(ctx.label.name + ".ld")
    inputs = [ctx.attr.board[BoardInfo].memory_ld, ctx.file.common]
    ctx.actions.run_shell(
        inputs = inputs,
        outputs = [out],
        command = 'cat "$@" > {}'.format(out.path),
        arguments = [f.path for f in inputs],
        mnemonic = "HermesLinkerScript",
    )
    return [DefaultInfo(files = depset([out]))]

hermes_linker_script = rule(
    implementation = _impl,
    attrs = {
        "board": attr.label(providers = [BoardInfo], mandatory = True),
        "common": attr.label(allow_single_file = True, mandatory = True),
    },
)
