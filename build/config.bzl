"""Runs the devicetree and Kconfig generators inside the current configuration."""

load("@bazel_skylib//rules:common_settings.bzl", "BuildSettingInfo")
load(":board.bzl", "BoardInfo")

def _files(target):
    return target[DefaultInfo].files.to_list()

def _hermes_dts_impl(ctx):
    board = ctx.attr.board[BoardInfo]
    overlays = _files(ctx.attr.overlay)
    edt = ctx.actions.declare_file(ctx.label.name + "/edt.json")
    rust = ctx.actions.declare_file(ctx.label.name + "/hermes_dt.rs")
    kconfig = ctx.actions.declare_file(ctx.label.name + "/Kconfig.dts")
    memory_ld = ctx.actions.declare_file(ctx.label.name + "/memory.ld")

    args = ctx.actions.args()
    args.add("--dts", board.dts)
    args.add_all(overlays, before_each = "--overlay")
    args.add_all(["dts/include", "dts/common"], before_each = "--include")
    args.add("--bindings", "dts/bindings")
    args.add("--out", edt)
    ctx.actions.run(
        executable = ctx.executable._compile,
        arguments = [args],
        inputs = depset(
            [board.dts] + overlays + _files(ctx.attr._bindings) + _files(ctx.attr._includes),
        ),
        outputs = [edt],
        mnemonic = "HermesDtsCompile",
        progress_message = "Compiling devicetree for %{label}",
    )

    args = ctx.actions.args()
    args.add("--edt", edt)
    args.add("--rust", rust)
    args.add("--kconfig", kconfig)
    args.add("--memory-ld", memory_ld)
    ctx.actions.run(
        executable = ctx.executable._generate,
        arguments = [args],
        inputs = [edt],
        outputs = [rust, kconfig, memory_ld],
        mnemonic = "HermesDtsGenerate",
    )
    return [
        DefaultInfo(files = depset([edt, rust, kconfig, memory_ld])),
        OutputGroupInfo(rust = depset([rust]), kconfig = depset([kconfig]), memory_ld = depset([memory_ld]), edt = depset([edt])),
    ]

hermes_dts = rule(
    implementation = _hermes_dts_impl,
    attrs = {
        "board": attr.label(providers = [BoardInfo], mandatory = True),
        "overlay": attr.label(mandatory = True),
        "_bindings": attr.label(default = "//dts:bindings"),
        "_includes": attr.label(default = "//dts:includes"),
        "_compile": attr.label(default = "//tools/dts:dts_compile", executable = True, cfg = "exec"),
        "_generate": attr.label(default = "//tools/dts:dts_generate", executable = True, cfg = "exec"),
    },
)

def _hermes_kconfig_impl(ctx):
    board = ctx.attr.board[BoardInfo]
    fragments = [board.defconfig] + _files(ctx.attr.app_conf)
    dts_kconfig = ctx.attr.dts[OutputGroupInfo].kconfig.to_list()[0]
    dotconfig = ctx.actions.declare_file(ctx.label.name + "/.config")
    rust = ctx.actions.declare_file(ctx.label.name + "/hermes_config.rs")
    cfg_args = ctx.actions.declare_file(ctx.label.name + "/cfg.args")
    linker = ctx.actions.declare_file(ctx.label.name + "/config.ld")

    args = ctx.actions.args()
    args.add("--root", ctx.file.root)
    args.add("--kconfig-dts", dts_kconfig)
    args.add_all(fragments, before_each = "--fragment")
    args.add("--extra", ctx.attr.extra[BuildSettingInfo].value)
    args.add("--dotconfig", dotconfig)
    args.add("--rust", rust)
    args.add("--cfg-args", cfg_args)
    args.add("--linker", linker)
    ctx.actions.run(
        executable = ctx.executable._gen,
        arguments = [args],
        inputs = depset(fragments + [dts_kconfig] + _files(ctx.attr.srcs) + [ctx.file.root]),
        outputs = [dotconfig, rust, cfg_args, linker],
        mnemonic = "HermesKconfig",
        progress_message = "Resolving Kconfig for %{label}",
    )
    return [
        DefaultInfo(files = depset([dotconfig, rust, cfg_args, linker])),
        OutputGroupInfo(rust = depset([rust]), cfg_args = depset([cfg_args]), dotconfig = depset([dotconfig]), linker = depset([linker])),
    ]

hermes_kconfig = rule(
    implementation = _hermes_kconfig_impl,
    attrs = {
        "board": attr.label(providers = [BoardInfo], mandatory = True),
        "app_conf": attr.label(mandatory = True),
        "dts": attr.label(mandatory = True),
        "root": attr.label(allow_single_file = True, mandatory = True),
        "srcs": attr.label(mandatory = True),
        "extra": attr.label(mandatory = True),
        "_gen": attr.label(default = "//tools/kconfig:kconfig_gen", executable = True, cfg = "exec"),
    },
)
