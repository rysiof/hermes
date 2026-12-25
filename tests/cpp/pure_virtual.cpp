// A pure virtual function called, the one way there is: from a base class's constructor, through
// something that takes the object for what it will be. The slot leads to __cxa_pure_virtual, which
// says so and ends the image, where Zephyr's spins for ever.
#include <cstdio>
#include <hermes/test.h>

struct shape;
static int ask(const shape *s);

struct shape {
    int sides_at_birth;
    shape() : sides_at_birth(ask(this)) {}
    virtual ~shape() {}
    virtual int sides() const = 0;
};

struct square : shape {
    virtual int sides() const { return 4; }
};

// Out of line and through a volatile pointer, or the compiler sees what's coming and says so itself.
static int (*volatile asker)(const shape *);
static int really_ask(const shape *s) { return s->sides(); }
static int ask(const shape *s) { return asker(s); }

static void breaks_the_rule() {
    asker = really_ask;
    square object;
    std::printf("still here, with %d sides\n", object.sides_at_birth);
}

static const struct hermes_test_case cases[] = {HERMES_CASE(breaks_the_rule)};

int main() { return hermes_test_run("cpp_pure_virtual", cases, HERMES_CASES(cases)); }
