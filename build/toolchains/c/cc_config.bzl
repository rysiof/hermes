"""A C toolchain for one board's CPU: the host's clang with `--target=` and the flags that make its objects
agree with the Rust target's ABI, Hermes' own headers, and no host libc. See docs/DESIGN.md §7.46."""

load("@hermes_host_clang//:defs.bzl", "CLANG", "CLANG_VERSION", "LLVM_AR", "LLVM_OBJCOPY", "RESOURCE_INCLUDE")
load("@rules_cc//cc:action_names.bzl", "ACTION_NAMES")
load("@rules_cc//cc:cc_toolchain_config_lib.bzl", "feature", "flag_group", "flag_set", "tool_path")
load("@rules_cc//cc/common:cc_common.bzl", "cc_common")
load("@rules_cc//cc/toolchains:cc_toolchain.bzl", "cc_toolchain")
load("@rules_cc//cc/toolchains:cc_toolchain_config_info.bzl", "CcToolchainConfigInfo")

_COMPILE_ACTIONS = [
    ACTION_NAMES.c_compile,
    ACTION_NAMES.cpp_compile,
    ACTION_NAMES.assemble,
    ACTION_NAMES.preprocess_assemble,
]

# What every board's C is compiled with. No libc's headers but Hermes' own, which a cc_library adds with
# -isystem, and clang's freestanding ones. No unwinding tables: C here never unwinds, and Rust's panics
# abort. Sections per function and object, so that rust-lld's --gc-sections leaves what nothing calls.
_COMMON = [
    "-nostdinc",
    "-isystem",
    RESOURCE_INCLUDE,
    "-O2",
    "-ffunction-sections",
    "-fdata-sections",
    "-fno-common",
    "-fno-exceptions",
    "-fno-unwind-tables",
    "-fno-asynchronous-unwind-tables",
    "-fno-stack-protector",
    "-fno-pic",
    "-fno-ident",
    "-D__HERMES__=1",
    "-Wall",
]

# What C++ is compiled with besides: no run-time type information, as there are no exceptions (above), which
# is Zephyr's default too; no C++ library's headers but the minimal one's of lib/cpp, which a cc_library adds
# with -isystem; and Itanium's __cxa_atexit for static objects' destructors, on every target, where some
# would otherwise use atexit, or leave them out. The standard is the image's Kconfig's: see lib/cpp.
_CPP = [
    "-nostdinc++",
    "-fno-rtti",
    "-fuse-cxa-atexit",
]

def _impl(ctx):
    features = [
        feature(
            name = "hermes_compile_flags",
            enabled = True,
            flag_sets = [
                flag_set(
                    actions = _COMPILE_ACTIONS,
                    flag_groups = [flag_group(flags = _COMMON + ctx.attr.target_flags)],
                ),
                flag_set(
                    actions = [ACTION_NAMES.cpp_compile],
                    flag_groups = [flag_group(flags = _CPP)],
                ),
            ],
        ),
    ]
    tools = [
        tool_path(name = "gcc", path = CLANG),
        tool_path(name = "cpp", path = CLANG),
        tool_path(name = "ld", path = CLANG),
        tool_path(name = "ar", path = LLVM_AR),
        tool_path(name = "objcopy", path = LLVM_OBJCOPY),
        tool_path(name = "nm", path = "/bin/false"),
        tool_path(name = "objdump", path = "/bin/false"),
        tool_path(name = "strip", path = "/bin/false"),
    ]
    return cc_common.create_cc_toolchain_config_info(
        ctx = ctx,
        features = features,
        cxx_builtin_include_directories = [RESOURCE_INCLUDE],
        toolchain_identifier = "hermes_" + ctx.attr.cpu,
        host_system_name = "x86_64-unknown-linux-gnu",
        target_system_name = ctx.attr.cpu + "-hermes",
        target_cpu = ctx.attr.cpu,
        target_libc = "hermes",
        compiler = "clang-" + CLANG_VERSION,
        abi_version = "hermes",
        abi_libc_version = "hermes",
        tool_paths = tools,
    )

_hermes_cc_toolchain_config = rule(
    implementation = _impl,
    attrs = {
        "cpu": attr.string(mandatory = True),
        "target_flags": attr.string_list(),
    },
    provides = [CcToolchainConfigInfo],
)

def hermes_cc_toolchain(name, constraints, flags):
    """A C toolchain for the CPU `constraints` say, with `flags` for `--target=` and its ABI. It's only
    chosen where `//build/toolchains/c:enabled` is set, which `hermes_c` in build/c.bzl does for what it
    compiles, so a Rust image, which asks for a C toolchain to link with if there's one, still links with
    rust-lld alone."""
    _hermes_cc_toolchain_config(
        name = name + "_config",
        cpu = name,
        target_flags = flags,
    )
    cc_toolchain(
        name = name + "_cc",
        all_files = ":empty",
        ar_files = ":empty",
        as_files = ":empty",
        compiler_files = ":empty",
        dwp_files = ":empty",
        linker_files = ":empty",
        objcopy_files = ":empty",
        strip_files = ":empty",
        supports_param_files = 1,
        toolchain_config = ":" + name + "_config",
    )
    native.toolchain(
        name = name,
        exec_compatible_with = [
            "@platforms//cpu:x86_64",
            "@platforms//os:linux",
        ],
        target_compatible_with = constraints + ["@platforms//os:none"],
        target_settings = [":is_enabled"],
        toolchain = ":" + name + "_cc",
        toolchain_type = "@bazel_tools//tools/cpp:toolchain_type",
    )
