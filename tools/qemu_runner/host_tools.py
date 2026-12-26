"""What a test needs of the host that Bazel doesn't bring: a program, or Linux's own kernel. Without it a run is passed
over, and says `SKIP: <what's missing>`, with exit status 0, as what's missing isn't what it tests.

That's no pass, and Bazel can't say so, as it has only the one. So a run that's to show something refuses it:
`bazel test --test_env=HERMES_NO_SKIP=1`, as `ci/test.sh` does, has it fail instead. README.md lists what's needed.
"""

import os
import shutil


def refused():
    """Whether passing a test over is a failure in this run."""
    return os.environ.get("HERMES_NO_SKIP", "") not in ("", "0")


def without(what):
    """Says what the host is without, and returns the run's exit status."""
    if refused():
        print(f"FAIL: {what}, and HERMES_NO_SKIP says not to pass that over", flush=True)
        return 1
    print(f"SKIP: {what}", flush=True)
    return 0


def missing(programs):
    """The first of these programs that isn't on this host, if one isn't, in words."""
    return next((f"no program {name} on this host" for name in programs if shutil.which(name) is None), None)
