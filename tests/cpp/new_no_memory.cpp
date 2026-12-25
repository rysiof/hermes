// A plain new that can't be had. There's no std::bad_alloc to throw, and the compiler takes what a plain
// new returns for an object, so a null would be used as one. The image ends instead, saying how much was
// asked for; std::nothrow is for whoever wants the null, and tests/cpp:cxx has that.
#include <cstddef>
#include <cstdio>
#include <hermes/test.h>
#include <new>

// Where the compiler can't see how much is asked for, or that nothing reads what comes back.
static volatile std::size_t far_too_much = static_cast<std::size_t>(-1) / 4;
static char *volatile kept;

static void breaks_the_rule() {
    kept = new char[far_too_much];
    kept[0] = 1;
    std::printf("still here, with %p\n", static_cast<void *>(kept));
}

static const struct hermes_test_case cases[] = {HERMES_CASE(breaks_the_rule)};

int main() { return hermes_test_run("cpp_new_no_memory", cases, HERMES_CASES(cases)); }
