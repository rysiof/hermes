"""Developer commands that don't fit `bazel build`. Holds no build logic of its own.

    bazel run //tools/hermes_cli -- boards
    bazel run //tools/hermes_cli -- config --board qemu_arm64 [--app samples/sensor]
    bazel run //tools/hermes_cli -- menuconfig --board qemu_arm64 --app samples/sensor
"""

import argparse
import os
import pathlib
import sys
import tempfile

import dtcompile
import dtgenerate
import kconfiggen


def source_root():
    """The source tree under `bazel run`, or the runfiles tree holding a copy of it."""
    return pathlib.Path(os.environ.get("BUILD_WORKSPACE_DIRECTORY") or os.getcwd())


def list_boards(root):
    return sorted(p.parent.name for p in (root / "boards").glob("*/board.dts"))


def load_config(root, board, app, scratch):
    """Resolves a board's Kconfig just as the build does."""
    board_dir = root / "boards" / board
    if not (board_dir / "board.dts").exists():
        raise SystemExit(f"unknown board {board!r}; try: {', '.join(list_boards(root))}")
    overlays = []
    fragments = [str(board_dir / "defconfig")]
    if app:
        if (root / app / "app.overlay").exists():
            overlays.append(root / app / "app.overlay")
        if (root / app / "prj.conf").exists():
            fragments.append(str(root / app / "prj.conf"))
    tree = dtcompile.compile_tree(
        board_dir / "board.dts",
        overlays,
        [root / "dts/include", root / "dts/common"],
        [root / "dts/bindings"],
    )
    kconfig_dts = pathlib.Path(scratch) / "Kconfig.dts"
    kconfig_dts.write_text(dtgenerate.generate_kconfig(tree))
    os.environ["HERMES_KCONFIG_DTS"] = str(kconfig_dts)
    os.environ["srctree"] = str(root)
    os.chdir(root)
    return kconfiggen.resolve("Kconfig", fragments)


def show_config(kconf):
    """Prints what's set, in the form a prj.conf takes."""
    for sym in kconfiggen.symbols(kconf):
        if sym.name.startswith("DT_HAS_") or not sym.str_value or sym.str_value == "n":
            continue
        print(f"CONFIG_{sym.name}={sym.str_value}")


def run_menuconfig(kconf, app, root):
    """Opens the editor. Saving writes the minimal differences back to the app's prj.conf."""
    import menuconfig

    if not app:
        raise SystemExit("menuconfig needs --app, to know whose prj.conf to write")
    scratch = root / app / ".config"
    os.environ["KCONFIG_CONFIG"] = str(scratch)
    kconf.write_config(str(scratch), save_old=False)
    menuconfig.menuconfig(kconf)
    kconf.load_config(str(scratch))
    kconf.write_min_config(str(root / app / "prj.conf"), header="")
    scratch.unlink(missing_ok=True)
    print(f"wrote {app}/prj.conf")


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    sub = parser.add_subparsers(dest="command", required=True)
    sub.add_parser("boards", help="list supported boards")
    for name, text in (("config", "print the resolved configuration"), ("menuconfig", "edit an app's prj.conf")):
        command = sub.add_parser(name, help=text)
        command.add_argument("--board", required=True)
        command.add_argument("--app", help="directory of the application, relative to the workspace")
    args = parser.parse_args(argv)

    root = source_root()
    if args.command == "boards":
        print("\n".join(list_boards(root)))
        return 0
    with tempfile.TemporaryDirectory() as scratch:
        try:
            kconf = load_config(root, args.board, args.app, scratch)
        except kconfiggen.ConfigError as error:
            print(f"Kconfig error:\n{error}", file=sys.stderr)
            return 1
        if args.command == "config":
            show_config(kconf)
        else:
            run_menuconfig(kconf, args.app, root)
    return 0


if __name__ == "__main__":
    sys.exit(main())
