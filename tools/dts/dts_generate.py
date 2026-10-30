"""Action entry point: edt.json -> hermes_dt.rs, Kconfig.dts, memory.ld."""

import argparse
import json

import dtgenerate as generate


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--edt", required=True)
    parser.add_argument("--rust", required=True)
    parser.add_argument("--kconfig", required=True)
    parser.add_argument("--memory-ld", required=True)
    args = parser.parse_args()
    with open(args.edt) as f:
        edt = json.load(f)
    for path, text in (
        (args.rust, generate.generate_rust(edt)),
        (args.kconfig, generate.generate_kconfig(edt)),
        (args.memory_ld, generate.generate_memory_ld(edt)),
    ):
        with open(path, "w") as f:
            f.write(text)


if __name__ == "__main__":
    main()
