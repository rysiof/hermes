"""Assembly for targets on which stable Rust has no `asm!`, by the assembler in LLVM's own `llc`.

`asm!` and `global_asm!` are only stable for some architectures, and this keeps the rest of a port on
the stable compiler. The result goes into the port's own crate with `#[link(kind = "static")]`, so
whatever links that crate gets it, as with anything else in an rlib.
"""

def _impl(ctx):
    out = ctx.actions.declare_directory(ctx.label.name)
    srcs = ctx.files.srcs
    llc = ctx.executable._llc
    command = """set -eu
out="$1"; llc="$2"; ar="$3"; shift 3
{{
  echo 'target triple = "{triple}"'
  for f in "$@"; do
    sed -e 's/\\\\/\\\\5C/g' -e 's/"/\\\\22/g' -e 's/^/module asm "/' -e 's/$/"/' "$f"
  done
}} > "$out/asm.ll"
"$llc" {cpu} -filetype=obj -o "$out/asm.o" "$out/asm.ll"
"$ar" rcs "$out/lib{name}.a" "$out/asm.o"
rm "$out/asm.ll" "$out/asm.o"
""".format(
        triple = ctx.attr.triple,
        cpu = " ".join(["-mcpu=" + ctx.attr.cpu] if ctx.attr.cpu else []) + (" -mattr=" + ctx.attr.mattr if ctx.attr.mattr else ""),
        name = ctx.attr.library,
    )
    ctx.actions.run_shell(
        command = command,
        arguments = [out.path, llc.path, ctx.executable._ar.path] + [f.path for f in srcs],
        inputs = srcs,
        tools = [llc, ctx.executable._ar],
        outputs = [out],
        mnemonic = "HermesAsm",
        progress_message = "Assembling %{label}",
    )
    return [DefaultInfo(files = depset([out]))]

hermes_asm = rule(
    implementation = _impl,
    attrs = {
        "srcs": attr.label_list(allow_files = True, mandatory = True),
        "library": attr.string(mandatory = True, doc = "`NAME` in the `libNAME.a` this makes."),
        "triple": attr.string(mandatory = True, doc = "LLVM's triple, which isn't always Rust's."),
        "cpu": attr.string(),
        "mattr": attr.string(),
        "_llc": attr.label(default = "@hermes_llvm_tools//:llc", allow_single_file = True, executable = True, cfg = "exec"),
        "_ar": attr.label(default = "@hermes_llvm_tools//:llvm-ar", allow_single_file = True, executable = True, cfg = "exec"),
    },
)
