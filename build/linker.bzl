"""Assembles the final linker script for the current board."""

def _impl(ctx):
    out = ctx.actions.declare_file(ctx.label.name + ".ld")
    memory_ld = ctx.attr.dts[OutputGroupInfo].memory_ld.to_list()[0]
    config_ld = ctx.attr.kconfig[OutputGroupInfo].linker.to_list()[0]
    inputs = [memory_ld, config_ld, ctx.file.common]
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
        "dts": attr.label(mandatory = True),
        "kconfig": attr.label(mandatory = True),
        "common": attr.label(allow_single_file = True, mandatory = True),
    },
)
