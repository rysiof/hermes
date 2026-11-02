"""`core`, `alloc` and `compiler_builtins` from source, for Rust targets that come without it. See §7.26 of the design.

A stable compiler has every backend these targets need, but `rustup` has no `core` for them. This
compiles the one in `rust-src`, of the compiler's own version, the way the Rust project's own build
does: with `RUSTC_BOOTSTRAP=1`, for these compilations and nothing else. What comes out is an ordinary
sysroot, which everything else then uses from the stable compiler.
"""

def _no_board_transition_impl(_settings, _attr):
    # There's nothing of a board's or an image's in this, and a build for each would take a while.
    return {
        "//build:board": "//boards/native_sim",
        "//build:app_conf": "//build:empty",
        "//build:app_overlay": "//build:empty",
        "//build:kconfig_extra": "",
    }

_no_board_transition = transition(
    implementation = _no_board_transition_impl,
    inputs = [],
    outputs = ["//build:board", "//build:app_conf", "//build:app_overlay", "//build:kconfig_extra"],
)

_COMMON_FLAGS = [
    "--edition=2024",
    "--crate-type=rlib",
    "--cap-lints=allow",
    "--sysroot=/nonexistent",
    "-Copt-level=3",
    "-Cpanic=abort",
    "-Cembed-bitcode=no",
    "-Cdebuginfo=0",
    "-Cextra-filename=-hermes",
    "-Zforce-unstable-if-unmarked",
]

def _rustc_core_impl(ctx):
    core = ctx.actions.declare_file("{}/libcore-hermes.rlib".format(ctx.label.name))
    builtins = ctx.actions.declare_file("{}/libcompiler_builtins-hermes.rlib".format(ctx.label.name))
    alloc = ctx.actions.declare_file("{}/liballoc-hermes.rlib".format(ctx.label.name))
    rustc = ctx.executable.rustc
    tools = depset(transitive = [ctx.attr.rustc_lib[DefaultInfo].files, ctx.attr.rustc[DefaultInfo].files])
    target = ["--target=" + ctx.attr.target] + ctx.attr.flags
    env = {"RUSTC_BOOTSTRAP": "1"}

    args = ctx.actions.args()
    args.add_all(_COMMON_FLAGS + target + ["--crate-name=core", "--out-dir", core.dirname])
    args.add(ctx.file.core_root)
    ctx.actions.run(
        executable = rustc,
        arguments = [args],
        inputs = depset(ctx.files.srcs),
        tools = tools,
        outputs = [core],
        env = env,
        mnemonic = "RustcCore",
        progress_message = "Compiling core for " + ctx.attr.target,
    )

    args = ctx.actions.args()
    args.add_all(_COMMON_FLAGS + target + ["--crate-name=compiler_builtins", "--out-dir", builtins.dirname])
    # The build script's job, for a target with no libc: memcpy and the rest come from here.
    args.add_all([
        "--cfg=feature=\"compiler-builtins\"",
        "--cfg=feature=\"mem\"",
        "--cfg=feature=\"unmangled-names\"",
        "--cfg=feature=\"core\"",
        # One object file to a function, as what a linker takes from an archive is by object.
        "-Ccodegen-units=10000",
        "-Coverflow-checks=no",
        "-Cdebug-assertions=no",
        "--extern",
        "core=" + core.path,
    ])
    args.add(ctx.file.builtins_root)
    ctx.actions.run(
        executable = rustc,
        arguments = [args],
        inputs = depset(ctx.files.srcs + [core]),
        tools = tools,
        outputs = [builtins],
        env = env,
        mnemonic = "RustcCompilerBuiltins",
        progress_message = "Compiling compiler_builtins for " + ctx.attr.target,
    )

    args = ctx.actions.args()
    args.add_all(_COMMON_FLAGS + target + [
        "--crate-name=alloc",
        "--out-dir",
        alloc.dirname,
        "--extern",
        "core=" + core.path,
        "--extern",
        "compiler_builtins=" + builtins.path,
    ])
    args.add(ctx.file.alloc_root)
    ctx.actions.run(
        executable = rustc,
        arguments = [args],
        inputs = depset(ctx.files.srcs + [core, builtins]),
        tools = tools,
        outputs = [alloc],
        env = env,
        mnemonic = "RustcAlloc",
        progress_message = "Compiling alloc for " + ctx.attr.target,
    )
    return [DefaultInfo(files = depset([core, builtins, alloc]))]

rustc_core = rule(
    implementation = _rustc_core_impl,
    cfg = _no_board_transition,
    attrs = {
        "target": attr.string(mandatory = True),
        "flags": attr.string_list(doc = "Whatever else the target's other crates are compiled with."),
        "srcs": attr.label(default = "@rust_src//:srcs"),
        "core_root": attr.label(allow_single_file = True, default = "@rust_src//:core/src/lib.rs"),
        "builtins_root": attr.label(allow_single_file = True, default = "@rust_src//:compiler-builtins/compiler-builtins/src/lib.rs"),
        "alloc_root": attr.label(allow_single_file = True, default = "@rust_src//:alloc/src/lib.rs"),
        "rustc": attr.label(executable = True, cfg = "exec", allow_files = True, mandatory = True),
        "rustc_lib": attr.label(cfg = "exec", mandatory = True),
        "_allowlist_function_transition": attr.label(default = "@bazel_tools//tools/allowlists/function_transition_allowlist"),
    },
)
