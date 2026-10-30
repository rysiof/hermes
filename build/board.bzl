"""Board facts as seen by the build graph."""

BoardInfo = provider(
    doc = "Files describing one board.",
    fields = {"memory_ld": "File: MEMORY and region aliases for the linker."},
)

def _hermes_board_impl(ctx):
    return [BoardInfo(memory_ld = ctx.file.memory_ld)]

hermes_board = rule(
    implementation = _hermes_board_impl,
    attrs = {"memory_ld": attr.label(allow_single_file = True, mandatory = True)},
)
