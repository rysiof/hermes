// What happens at exit: the destructors of static objects run, in the reverse of the order their
// constructors finished in, with atexit's functions in among them by when they were registered, as the
// C++ standard has it, and where Zephyr's __cxa_atexit registers nothing and no destructor ever runs.
//
// The verdict can only be had once they've all run, so it's this image's last word, from the function
// that was registered first of all: it says the test's begun, and what became of it. If nothing ran
// at exit, nothing says so, and the runner has no end of test to find.
#include <cstdio>
#include <cstdlib>
#include <hermes/test.h>

static const int MOST = 80;
static int ended[MOST];
static int ended_count;

static void note(int who) {
    if (ended_count < MOST) {
        ended[ended_count++] = who;
    }
}

// More of these than the exit list's first block holds, so the list has to grow to keep them all. Each is
// a static of its own, registered on its own: an array's destructor is one registration for all of it.
static const int MANY = 40;

struct numbered {
    int number;
    numbered() : number(0) {}
    ~numbered() { note(number); }
};

static void verdict() {
    // In the reverse of this: the statics of this file as defined, forty functions' statics made in main one
    // after another and one more after them, and then what main registered with atexit, last of all.
    int wanted[MOST];
    int count = 0;
    wanted[count++] = 2000;
    wanted[count++] = 1000;
    wanted[count++] = 300;
    for (int i = MANY - 1; i >= 0; i--) {
        wanted[count++] = 100 + i;
    }
    wanted[count++] = 2;
    wanted[count++] = 1;
    bool right = ended_count == count;
    for (int i = 0; right && i < count; i++) {
        right = ended[i] == wanted[i];
    }
    if (!right) {
        std::printf("ended %d, of %d:", ended_count, count);
        for (int i = 0; i < ended_count; i++) {
            std::printf(" %d", ended[i]);
        }
        std::printf("\nHERMES-CASE name=destructors_run_in_reverse result=FAIL file=%s line=%d\n", __FILE__, __LINE__);
        std::fflush(NULL);
        std::_Exit(1);
    }
    std::printf("HERMES-CASE name=destructors_run_in_reverse result=PASS\n");
    std::printf("HERMES-TEST-END passed=1 failed=0 skipped=0\n");
}

// Before any constructor of a static object, by its priority, so registered first and run last.
__attribute__((constructor(101))) static void registers_the_verdict() { std::atexit(verdict); }

struct first {
    ~first() { note(1); }
};
struct second {
    ~second() { note(2); }
};

static first the_first;
static second the_second;

// A function for each number, each with a static of its own, made in order by the one after it.
template <int N> static numbered &one() {
    static numbered object;
    object.number = 100 + N;
    return object;
}

template <int N> struct up_to {
    static void make() {
        up_to<N - 1>::make();
        one<N>();
    }
};

template <> struct up_to<-1> {
    static void make() {}
};

static void registered_by_main() { note(1000); }
static void registered_by_main_later() { note(2000); }

static numbered &made_in_main() {
    static numbered object;
    object.number = 300;
    return object;
}

int main() {
    std::printf("HERMES-TEST-BEGIN suite=cpp_exit cases=1\n");
    up_to<MANY - 1>::make();
    made_in_main();
    std::atexit(registered_by_main);
    std::atexit(registered_by_main_later);
    return 0;
}
