// A function's static whose constructor comes back to the function that's constructing it. The standard
// leaves it undefined; libstdc++ throws, and with nothing to throw it'd deadlock or construct the object
// inside itself for ever. Here the guard says what happened and the image ends.
#include <cstdio>
#include <hermes/test.h>

struct snake {
    int length;
    snake();
};

static snake &the_snake() {
    static snake object;
    return object;
}

// Through a volatile pointer, so that the compiler can't see the circle and make something else of it.
static snake &(*volatile where)();

snake::snake() : length(where().length + 1) {}

static void breaks_the_rule() {
    where = the_snake;
    std::printf("still here, with a snake of %d\n", the_snake().length);
}

static const struct hermes_test_case cases[] = {HERMES_CASE(breaks_the_rule)};

int main() { return hermes_test_run("cpp_guard_recursion", cases, HERMES_CASES(cases)); }
