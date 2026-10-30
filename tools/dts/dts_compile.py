"""Action entry point: board.dts + overlays -> edt.json."""

import argparse
import json

import dtcompile as dts


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--dts", required=True)
    parser.add_argument("--overlay", action="append", default=[])
    parser.add_argument("--include", action="append", default=[])
    parser.add_argument("--bindings", action="append", default=[])
    parser.add_argument("--out", required=True)
    args = parser.parse_args()
    tree = dts.compile_tree(args.dts, args.overlay, args.include, args.bindings)
    with open(args.out, "w") as f:
        json.dump(tree, f, indent=1, sort_keys=True)


if __name__ == "__main__":
    main()
