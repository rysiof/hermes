"""Board facts as seen by the build graph."""

BoardInfo = provider(
    doc = "Files describing one board.",
    fields = {
        "dts": "File: the board's devicetree source.",
        "defconfig": "File: the board's Kconfig defaults.",
    },
)

def _hermes_board_impl(ctx):
    return [BoardInfo(dts = ctx.file.dts, defconfig = ctx.file.defconfig)]

hermes_board = rule(
    implementation = _hermes_board_impl,
    attrs = {
        "dts": attr.label(allow_single_file = True, mandatory = True),
        "defconfig": attr.label(allow_single_file = True, mandatory = True),
    },
)
