"""Reads BUILD files well enough to know which test targets exist, what they build and on which boards.

Starlark is close enough to Python to run as Python, once `dict.keys()` and friends return lists as
they do in Starlark. Rules and macros are replaced by recorders, so nothing of Bazel is needed:
`build/registry.bzl`, which only computes board lists, is run for real, and every other `load` gives
recorders. A BUILD file this can't run is an error, not a silently missing package.
"""

import ast
import builtins
import fnmatch
import pathlib

# Loaded for real, as they hold data rather than rules.
DATA_BZL = ("//build:registry.bzl",)

# Macros and rules whose `srcs` are test code, and how each names what it makes.
TEST_KINDS = ("hermes_test", "hermes_sample", "rust_test", "py_test", "sh_test", "hermes_boot_test")


class _ListViews(ast.NodeTransformer):
    """`d.keys()` is a list in Starlark and a view in Python: `a.keys() + b.keys()` needs lists."""

    def visit_Call(self, node):
        self.generic_visit(node)
        if isinstance(node.func, ast.Attribute) and node.func.attr in ("keys", "values", "items") and not node.args:
            return ast.Call(func=ast.Name(id="list", ctx=ast.Load()), args=[node], keywords=[])
        return node


class Rule:
    def __init__(self, kind, package, kwargs):
        self.kind = kind
        self.package = package
        self.kwargs = kwargs
        self.name = kwargs.get("name", "")

    def __repr__(self):
        return f"{self.kind}(//{self.package}:{self.name})"


class _Recorder:
    """Stands for any rule, macro, provider or helper: calls record a rule when given a name."""

    def __init__(self, kind, workspace):
        self.kind = kind
        self.workspace = workspace

    def __call__(self, *args, **kwargs):
        if "name" in kwargs and isinstance(kwargs["name"], str) and self.workspace.current is not None:
            self.workspace.current.append(Rule(self.kind, self.workspace.package, kwargs))
        return _Recorder(self.kind, self.workspace)

    def __getattr__(self, attr):
        if attr.startswith("__"):
            raise AttributeError(attr)
        return _Recorder(attr, self.workspace)

    # Values from recorders end up in lists and strings now and then.
    def __add__(self, other):
        return other

    __radd__ = __add__

    def __iter__(self):
        return iter(())


def _select(choices, **_):
    """The default branch, or else the first: enough to know what a target is made of."""
    if "//conditions:default" in choices:
        return choices["//conditions:default"]
    return next(iter(choices.values()))


class Workspace:
    def __init__(self, root):
        self.root = pathlib.Path(root)
        self._bzl = {}
        self.current = None
        self.package = ""

    def is_package(self, directory):
        return (directory / "BUILD.bazel").exists() or (directory / "BUILD").exists()

    def build_file(self, package):
        for name in ("BUILD.bazel", "BUILD"):
            path = self.root / package / name
            if path.exists():
                return path
        return None

    def _run(self, path, namespace):
        tree = ast.fix_missing_locations(_ListViews().visit(ast.parse(path.read_text(), str(path))))
        # Names a file uses and never defines are rules and helpers: give them recorders.
        defined = set(namespace) | {n.id for n in ast.walk(tree) if isinstance(n, ast.Name) and isinstance(n.ctx, ast.Store)}
        defined |= {n.name for n in ast.walk(tree) if isinstance(n, ast.FunctionDef)}
        for node in ast.walk(tree):
            if isinstance(node, ast.Name) and node.id not in defined and not hasattr(builtins, node.id):
                namespace.setdefault(node.id, _Recorder(node.id, self))
        exec(compile(tree, str(path), "exec"), namespace)

    def _base_namespace(self):
        return {
            "load": self._load,
            "select": _select,
            "glob": self._glob,
            "native": _Recorder("native", self),
            "Label": lambda label: label,
            "struct": lambda **kw: kw,
            "fail": _fail,
            "True": True,
            "False": False,
            "None": None,
        }

    def _load_bzl(self, label):
        if label not in self._bzl:
            package, _, name = label.lstrip("/").partition(":")
            namespace = self._base_namespace()
            outer, self._target = getattr(self, "_target", None), namespace
            try:
                self._run(self.root / package / name, namespace)
            finally:
                self._target = outer
            self._bzl[label] = namespace
        return self._bzl[label]

    def _load(self, label, *names, **aliases):
        # `_load` runs inside exec, so it binds into the caller's namespace by returning nothing and
        # writing through `self._target`.
        namespace = self._target
        if label in DATA_BZL:
            module = self._load_bzl(label)
            for name in names:
                namespace[name] = module[name]
            for alias, name in aliases.items():
                namespace[alias] = module[name]
        else:
            for name in list(names) + list(aliases):
                namespace[name] = _Recorder(name if name in names else aliases[name], self)

    def _glob(self, include, exclude=(), **_):
        base = self.root / self.package
        found = set()
        for pattern in include:
            for path in base.glob(pattern):
                if not path.is_file():
                    continue
                relative = path.relative_to(base)
                # A glob stops at a subpackage.
                if any(self.is_package(base / parent) for parent in list(relative.parents)[:-1]):
                    continue
                if not any(fnmatch.fnmatch(str(relative), ex) for ex in exclude):
                    found.add(str(relative))
        return sorted(found)

    def rules(self, package):
        """The rules of one package, as recorded by running its BUILD file."""
        path = self.build_file(package)
        if path is None:
            return []
        self.current, self.package = [], package
        namespace = self._base_namespace()
        self._target = namespace
        try:
            self._run(path, namespace)
            return self.current
        finally:
            self.current = None

    def packages(self, under=("arch", "boot", "drivers", "kernel", "samples", "tests", "tools", "docs", "boards", "build")):
        for top in under:
            for build in sorted((self.root / top).rglob("BUILD.bazel")):
                if any(part.startswith("bazel-") or part.startswith(".") for part in build.relative_to(self.root).parts):
                    continue
                yield str(build.parent.relative_to(self.root))


def _fail(message, *_):
    raise RuntimeError(message)


def resolve(package, label):
    """A label as a workspace-relative path, for files; `None` for a target such as `:lib`."""
    if label.startswith("@"):
        return None
    if label.startswith("//"):
        other, _, name = label[2:].partition(":")
        return f"{other}/{name}" if name else None
    if label.startswith(":"):
        return None
    return f"{package}/{label}" if package else label
