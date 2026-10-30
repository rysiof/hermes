"""Action entry point: Kconfig tree + fragments -> .config, hermes_config.rs, cfg.args."""

import argparse
import os
import sys
import tempfile

import kconfiggen


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--root", required=True)
    parser.add_argument("--kconfig-dts", required=True)
    parser.add_argument("--fragment", action="append", default=[])
    parser.add_argument("--extra", default="")
    parser.add_argument("--dotconfig", required=True)
    parser.add_argument("--rust", required=True)
    parser.add_argument("--cfg-args", required=True)
    parser.add_argument("--linker", required=True)
    args = parser.parse_args()

    os.environ["HERMES_KCONFIG_DTS"] = args.kconfig_dts
    os.environ["srctree"] = "."
    with tempfile.TemporaryDirectory() as scratch:
        fragments = list(args.fragment)
        if args.extra:
            fragments.append(kconfiggen.extra_fragment(args.extra, os.path.join(scratch, "extra.conf")))
        try:
            kconf = kconfiggen.resolve(args.root, fragments)
        except kconfiggen.ConfigError as e:
            sys.exit(f"Kconfig error:\n{e}")

    for path, text in (
        (args.dotconfig, kconfiggen.render_dotconfig(kconf)),
        (args.rust, kconfiggen.render_rust(kconf)),
        (args.cfg_args, kconfiggen.render_cfg_args(kconf)),
        (args.linker, kconfiggen.render_linker(kconf)),
    ):
        with open(path, "w") as f:
            f.write(text)


if __name__ == "__main__":
    main()
