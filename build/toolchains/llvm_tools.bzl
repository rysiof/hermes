"""The compiler's own `llc` and `llvm-ar`, which its download has but its rules don't name."""

def _impl(rctx):
    # bin/rustc is <tools>/bin/rustc, and these only have the name of a target's triple to tell them apart.
    tools = rctx.path(rctx.attr.rustc).dirname.dirname
    bin = tools.get_child("lib").get_child("rustlib").get_child("x86_64-unknown-linux-gnu").get_child("bin")
    # Linked, not copied: each finds LLVM's library relative to where it really is.
    rctx.symlink(bin.get_child("llc"), "llc")
    rctx.symlink(bin.get_child("llvm-ar"), "llvm-ar")
    rctx.file("BUILD.bazel", 'exports_files(["llc", "llvm-ar"])\n')

hermes_llvm_tools = repository_rule(
    implementation = _impl,
    attrs = {"rustc": attr.label(mandatory = True)},
)
