"""The safety tools on small made-up workspaces: each check has to catch what it's for and pass what's fine."""

import pathlib
import tempfile
import textwrap
import unittest

import coverage_gate
import manual_check
import starlark
import traceability
import unsafe_audit

REGISTRY = """
BOARDS = {"qemu_a": {}, "qemu_b": {}}
ALL_QEMU_BOARDS = sorted(BOARDS.keys())
ALL_BOARDS = ALL_QEMU_BOARDS + ["native_sim"]
EVERY_BOARD = sorted(BOARDS.keys() + ["native_sim"])
"""

TESTS_BUILD = """
load("//build:defs.bzl", "hermes_test")
load("//build:registry.bzl", "ALL_BOARDS")
load("@rules_rust//rust:defs.bzl", "rust_library", "rust_test")

hermes_test(name = "suite", srcs = ["main.rs"], boards = ALL_BOARDS)
hermes_test(name = "one", srcs = ["one.rs"])
rust_library(name = "core", srcs = glob(["src/**/*.rs"]))
rust_test(name = "core_test", crate = ":core")
rust_test(name = "core_some_test", crate = ":core", args = ["some"])
"""

MAIN_RS = """
hermes::ktest! {
    // verifies: HRM-A-001
    fn first() {}

    // verifies: HRM-A-002, HRM-A-001
    #[allow(dead_code)]
    fn second() {}
}
"""

CORE_RS = """
#[cfg(test)]
mod tests {
    // verifies: HRM-A-003
    #[test]
    fn host() {}
}
"""

REQUIREMENTS = """
area = "A"

[[requirement]]
id = "HRM-A-001"
title = "first"
statement = "s"
rationale = "r"
verification = ["test"]

[[requirement]]
id = "HRM-A-002"
title = "second"
statement = "s"
rationale = "r"
verification = ["test", "mutation"]

[[requirement]]
id = "HRM-A-003"
title = "third"
statement = "s"
rationale = "r"
verification = ["test"]
tests = ["//tests/x:one"]
"""

MUTATIONS = """
MUTATIONS = [
 ('a: breaks second', 'tests/x/main.rs', 'x', 'y', '//tests/x:suite_qemu_b'),
 ('a: breaks one', 'tests/x/one.rs', 'x', 'y', '//tests/x:one_qemu_a'),
]
"""

FMEA = """
[[failure_mode]]
id = "FM-A-01"
item = "a"
failure = "f"
effect = "e"
detection = "d"
requirements = ["HRM-A-002"]
mutations = ["a: breaks second"]
"""


class Workspace:
    """A temporary tree with the files given, by path."""

    def __init__(self, **overrides):
        self.dir = tempfile.TemporaryDirectory()
        self.root = pathlib.Path(self.dir.name)
        files = {
            "MODULE.bazel": "",
            "build/registry.bzl": REGISTRY,
            "build/BUILD.bazel": "",
            "tests/x/BUILD.bazel": TESTS_BUILD,
            "tests/x/main.rs": MAIN_RS,
            "tests/x/one.rs": "fn main() {}\n",
            "tests/x/src/lib.rs": CORE_RS,
            "tests/x/sub/BUILD.bazel": "",
            "tests/x/sub/hidden.rs": "// verifies: HRM-A-001\nfn hidden() {}\n",
            "docs/safety/requirements/a.toml": REQUIREMENTS,
            "docs/safety/fmea.toml": FMEA,
            "ci/mutation_test.py": MUTATIONS,
        }
        files.update(overrides)
        for path, text in files.items():
            if text is None:
                continue
            (self.root / path).parent.mkdir(parents=True, exist_ok=True)
            (self.root / path).write_text(textwrap.dedent(text))

    def __enter__(self):
        return self.root

    def __exit__(self, *_):
        self.dir.cleanup()


def problems(**overrides):
    with Workspace(**overrides) as root:
        return traceability.build(root)["problems"]


class Starlark(unittest.TestCase):
    def test_keys_are_lists_and_globs_stop_at_subpackages(self):
        with Workspace() as root:
            workspace = starlark.Workspace(root)
            self.assertEqual(workspace._load_bzl("//build:registry.bzl")["EVERY_BOARD"], ["native_sim", "qemu_a", "qemu_b"])
            rules = {r.name: r for r in workspace.rules("tests/x")}
            self.assertEqual(rules["core"].kwargs["srcs"], ["src/lib.rs"])
            self.assertEqual(rules["suite"].kwargs["boards"], ["qemu_a", "qemu_b", "native_sim"])


class Trace(unittest.TestCase):
    def test_a_good_tree_passes(self):
        with Workspace(**{"tests/x/sub/hidden.rs": None}) as root:
            result = traceability.build(root)
            self.assertEqual(list(result["problems"]), [])
            self.assertEqual(result["targets_of"]["HRM-A-001"], {"//tests/x:suite"})
            self.assertEqual(result["targets_of"]["HRM-A-003"], {"//tests/x:core_test", "//tests/x:one"})
            self.assertEqual(result["mutations_of"]["HRM-A-002"], ["a: breaks second"])
            matrix = traceability.render(result)
            self.assertIn("| HRM-A-001 | first |", matrix)
            self.assertIn("3: native_sim, qemu_a, qemu_b", matrix)

    def test_a_requirement_without_a_test(self):
        found = problems(**{"tests/x/sub/hidden.rs": None, "tests/x/main.rs": MAIN_RS.replace("HRM-A-002, ", "")})
        self.assertTrue(any("HRM-A-002: no test verifies it" in p for p in found), found)

    def test_an_unknown_id(self):
        found = problems(**{"tests/x/sub/hidden.rs": None, "tests/x/main.rs": MAIN_RS + "// verifies: HRM-A-099\nfn x() {}\n"})
        self.assertTrue(any("cites HRM-A-099" in p for p in found), found)

    def test_a_tagged_file_no_target_builds(self):
        # hidden.rs is in a subpackage, which the parent's glob doesn't reach, and no target lists it.
        found = problems()
        self.assertTrue(any("hidden.rs is tagged but no test target builds it" in p for p in found), found)

    def test_a_named_target_that_doesnt_exist(self):
        found = problems(**{"tests/x/sub/hidden.rs": None, "docs/safety/requirements/a.toml": REQUIREMENTS.replace('"//tests/x:one"', '"//tests/x:gone"')})
        self.assertTrue(any("names //tests/x:gone, which no BUILD file makes" in p for p in found), found)

    def test_a_tag_not_on_a_function(self):
        found = problems(**{"tests/x/sub/hidden.rs": None, "tests/x/one.rs": "// verifies: HRM-A-003\nstatic X: u8 = 0;\n"})
        self.assertTrue(any("has to come just before a test's `fn`" in p for p in found), found)

    def test_a_failure_mode_with_a_mutation_that_isnt_there(self):
        found = problems(**{"tests/x/sub/hidden.rs": None, "docs/safety/fmea.toml": FMEA.replace("a: breaks second", "a: gone")})
        self.assertTrue(any("no mutation called 'a: gone'" in p for p in found), found)

    def test_a_mutation_caught_by_a_test_of_something_else(self):
        found = problems(**{"tests/x/sub/hidden.rs": None, "docs/safety/fmea.toml": FMEA.replace("a: breaks second", "a: breaks one")})
        self.assertTrue(any("verifies none of ['HRM-A-002']" in p for p in found), found)
        self.assertTrue(any("HRM-A-002: says it's verified by mutation" in p for p in found), found)

    def test_a_stale_matrix(self):
        with Workspace(**{"tests/x/sub/hidden.rs": None}) as root:
            (root / traceability.MATRIX_FILE).write_text("old\n")
            self.assertEqual(traceability.main(["--root", str(root), "--check-matrix", str(root / traceability.MATRIX_FILE)]), 1)
            self.assertEqual(traceability.main(["--root", str(root), "--write"]), 0)
            self.assertEqual(traceability.main(["--root", str(root), "--check-matrix", str(root / traceability.MATRIX_FILE)]), 0)


class Unsafe(unittest.TestCase):
    def test_comments_strings_and_chars_dont_count(self):
        text = textwrap.dedent(
            """
            // unsafe { in a comment }
            /* unsafe { /* nested */ unsafe { } */
            let s = "unsafe { in a string }";
            let r = r#"unsafe { "raw" }"#;
            let c = '{'; let l: &'static str = "";
            unsafe { real() }
            unsafe fn f() {}
            unsafe extern "C" fn g() {}
            unsafe impl Send for X {}
            unsafe extern "C" { fn h(); }
            #[unsafe(no_mangle)]
            core::arch::asm!("nop");
            """
        )
        counts, forbid = unsafe_audit.count(text)
        self.assertEqual((counts["block"], counts["fn"], counts["impl"], counts["extern"], counts["attr"], counts["asm"]), (1, 2, 1, 1, 1, 1))
        self.assertFalse(forbid)
        self.assertEqual(unsafe_audit.strip("a /* x\ny */ b \"p\nq\" c").count("\n"), 2)

    def test_the_budget_is_exact(self):
        report = {"//k:k": {"sites": 3, "forbid": False}}
        self.assertEqual(unsafe_audit.check(report, {"//k:k": 3}), [])
        self.assertIn("over its budget", unsafe_audit.check(report, {"//k:k": 2})[0])
        self.assertIn("under its budget", unsafe_audit.check(report, {"//k:k": 4})[0])
        self.assertIn("no budget", unsafe_audit.check(report, {})[0])
        self.assertIn("no crate in scope", unsafe_audit.check({}, {"//k:k": 1})[0])

    def test_crates_come_from_build_files(self):
        with Workspace(
            **{
                "kernel/BUILD.bazel": 'rust_library(name = "kernel", crate_name = "hermes", srcs = glob(["src/**/*.rs"]))\n',
                "kernel/src/lib.rs": "#![forbid(unsafe_code)]\nmod a;\n",
                "kernel/src/a.rs": "fn f() { unsafe { g() } }\n",
            }
        ) as root:
            report = unsafe_audit.audit(root)
            self.assertEqual(report["//kernel:kernel"]["sites"], 1)
            self.assertEqual(report["//kernel:kernel"]["files_with_unsafe"], 1)
            self.assertTrue(report["//kernel:kernel"]["forbid"])


LCOV = """SF:k/src/lib.rs
FN:1,_Rf
FN:9,_Rtest
FNDA:4,_Rf
FNDA:1,_Rtest
DA:1,4
DA:2,4
DA:3,0
DA:9,1
DA:10,1
end_of_record
SF:k/src/conformance.rs
DA:1,0
end_of_record
"""

A_RS = """fn f() {
    one();
    two();
}

#[cfg(test)]
mod tests {
    #[test]
    fn t() {
        let brace = '}';
    }
}

#[cfg(test)]
mod conformance;
"""


class Coverage(unittest.TestCase):
    def setUp(self):
        self.workspace = Workspace(**{"k/src/lib.rs": A_RS, "k/src/conformance.rs": "fn c() {}\n"})
        self.root = self.workspace.root

    def tearDown(self):
        self.workspace.__exit__()

    def test_test_code_is_left_out(self):
        excluded, mods = coverage_gate.test_lines(A_RS)
        self.assertEqual(sorted(excluded), list(range(6, 13)))
        self.assertEqual(mods, {"conformance"})
        results = coverage_gate.measure(self.root, coverage_gate.parse_lcov(LCOV), [{"path": "k/src/"}])
        self.assertEqual(results[0]["files"], ["k/src/lib.rs"])
        self.assertEqual(results[0]["lines"], (2, 3))
        self.assertEqual(results[0]["functions"], (1, 1))
        self.assertEqual(results[0]["uncovered"], ["lib.rs:3"])

    def test_the_threshold_holds(self):
        results = coverage_gate.measure(self.root, coverage_gate.parse_lcov(LCOV), [{"path": "k/src/", "min_line": 60}])
        self.assertEqual(coverage_gate.check(results, {})[0], [])
        results[0]["min_line"] = 70
        self.assertIn("under its threshold of 70%", coverage_gate.check(results, {})[0][0])
        results[0]["min_line"] = 60
        self.assertIn("under 90%", coverage_gate.check(results, {"min_total_line": 90})[0][0])

    def test_a_module_missing_from_the_report_fails(self):
        results = coverage_gate.measure(self.root, coverage_gate.parse_lcov(LCOV), [{"path": "k/src/gone.rs"}])
        self.assertIn("not in the coverage report", coverage_gate.check(results, {})[0][0])


MANUAL = """
See HRM-A-001.
<!-- profile-table: checked -->
| Symbol | In the profile | Why |
|---|---|---|
| `ASSERT` | on | x |
| `HEAP` | off | y |
<!-- end profile-table -->
"""


class Manual(unittest.TestCase):
    def check(self, manual=MANUAL, conf="CONFIG_ASSERT=y\n# CONFIG_HEAP is not set\n"):
        with Workspace(**{
            "Kconfig": "config ASSERT\n\tbool\n",
            "kernel/Kconfig": "menuconfig HEAP\n\tbool\n",
            "docs/safety/SAFETY_MANUAL.md": manual,
            "tests/safety/safety.conf": conf,
        }) as root:
            return manual_check.check(root)

    def test_agreeing_passes(self):
        self.assertEqual(self.check(), [])

    def test_disagreements_are_found(self):
        self.assertIn("says HEAP is on", self.check(manual=MANUAL.replace("`HEAP` | off", "`HEAP` | on"))[0])
        self.assertIn("doesn't list", self.check(conf="CONFIG_ASSERT=y\n# CONFIG_HEAP is not set\n# CONFIG_PM is not set\n")[0])
        self.assertIn("is no Kconfig symbol", self.check(manual=MANUAL.replace("| `HEAP` | off | y |", "| `HEAP` | off | y |\n| `NOPE` | on | z |"), conf="CONFIG_ASSERT=y\n# CONFIG_HEAP is not set\nCONFIG_NOPE=y\n")[0])
        self.assertIn("names HRM-A-009", self.check(manual=MANUAL.replace("HRM-A-001", "HRM-A-009"))[0])


if __name__ == "__main__":
    unittest.main()
