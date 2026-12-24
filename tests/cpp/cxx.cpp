// C++ on Hermes: Zephyr's tests/lib/cpp/cxx, which is first of all that the headers parse as C++, and
// then that static objects are constructed before main, with the heap there, and that new and delete
// work; and what its tests/lib/cpp/libcxx and atomics_c have that needs no C++ standard library:
// aligned new, and the atomics a compiler calls out for. Then what Zephyr has no test of: the order
// constructors run in, a function's static made once however many threads arrive, and delete giving
// back what new took. Written to compile as C++98 as well: see the variants in BUILD.bazel.
//
// Every header of the C library, and hermes.h.
#include <arpa/inet.h>
#include <assert.h>
#include <ctype.h>
#include <dirent.h>
#include <errno.h>
#include <fcntl.h>
#include <hermes.h>
#include <hermes/test.h>
#include <inttypes.h>
#include <limits.h>
#include <malloc.h>
#include <mqueue.h>
#include <netdb.h>
#include <netinet/in.h>
#include <netinet/tcp.h>
#include <poll.h>
#include <pthread.h>
#include <sched.h>
#include <semaphore.h>
#include <signal.h>
#include <stdarg.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <strings.h>
#include <sys/eventfd.h>
#include <sys/select.h>
#include <sys/socket.h>
#include <sys/stat.h>
#include <sys/time.h>
#include <sys/types.h>
#include <sys/utsname.h>
#include <threads.h>
#include <time.h>
#include <unistd.h>
// And the minimal C++ library's.
#include <cassert>
#include <cctype>
#include <cerrno>
#include <cinttypes>
#include <climits>
#include <cstdarg>
#include <cstddef>
#include <cstdint>
#include <cstdio>
#include <cstdlib>
#include <cstring>
#include <ctime>
#include <new>

#if !defined(CONFIG_CPP) || !defined(CONFIG_MINIMAL_LIBCPP) || !defined(CONFIG_STATIC_INIT_GNU)
#error "CONFIG_CPP brings the minimal library and static constructors"
#endif

// What order things were constructed in: each takes the next number. Volatile, or the compiler runs the
// constructors that only count by itself, as it compiles, and leaves nothing for the linker to put in order.
static volatile int sequence;

static int next_in_sequence() {
    int next = sequence + 1;
    sequence = next;
    return next;
}

class foo_class {
  public:
    foo_class(int foo) : foo(foo), made(next_in_sequence()) {}
    int get_foo() const { return foo; }
    int when() const { return made; }

  private:
    int foo;
    int made;
};

// A constructor of C's kind, with a priority, which puts it before every one without.
static int early_ran_at;
__attribute__((constructor(101))) static void early() { early_ran_at = next_in_sequence(); }
// By number, not by name: 1000 is after 101, though ".1000" sorts before ".101".
static int later_ran_at;
__attribute__((constructor(1000))) static void later() { later_ran_at = next_in_sequence(); }

// Zephyr's two: a static object, and one whose initializer allocates.
foo_class static_foo(12345678);
foo_class *static_init_dynamic_foo = new foo_class(87654321);
// One more after them, which the standard has constructed after them, being defined after.
foo_class static_last(3);

// The kernel is up by the time constructors run: one may take a mutex, sleep and read the clock.
struct uses_the_kernel {
    int64_t before, after;
    int locked;
    uses_the_kernel() {
        static hermes_mutex_t mutex = HERMES_MUTEX_INIT;
        before = hermes_uptime_ms();
        locked = hermes_mutex_lock(&mutex, HERMES_FOREVER);
        hermes_sleep_ms(2);
        hermes_mutex_unlock(&mutex);
        after = hermes_uptime_ms();
    }
};
static uses_the_kernel kernel_user;

// The standard Kconfig chose is the one this was compiled as. C++26 isn't finished, and a compiler says
// something short of what it will be.
static void the_standard_is_the_one_kconfig_chose() {
    long compiled_as = __cplusplus;
    if (CONFIG_STD_CPP_VERSION >= 202603L) {
        CHECK(compiled_as > 202302L);
    } else {
        CHECK_EQ(compiled_as, CONFIG_STD_CPP_VERSION);
    }
}

static void global_static_ctor() {
    CHECK_EQ(static_foo.get_foo(), 12345678);
    CHECK_EQ(static_last.get_foo(), 3);
}

static void global_static_ctor_dynmem() {
    CHECK(static_init_dynamic_foo != NULL);
    CHECK_EQ(static_init_dynamic_foo->get_foo(), 87654321);
}

static void constructors_run_by_priority_and_then_in_the_order_defined() {
    CHECK_EQ(early_ran_at, 1);
    CHECK_EQ(later_ran_at, 2);
    CHECK_EQ(static_foo.when(), 3);
    CHECK_EQ(static_init_dynamic_foo->when(), 4);
    CHECK_EQ(static_last.when(), 5);
}

static void a_constructor_has_the_kernel_under_it() {
    CHECK_EQ(kernel_user.locked, 0);
    CHECK(kernel_user.after - kernel_user.before >= 2);
}

static void new_delete() {
    foo_class *test_foo = new foo_class(10);
    CHECK_EQ(test_foo->get_foo(), 10);
    delete test_foo;
}

// How many are alive, and the most that were.
struct counted {
    static int alive;
    static int made;
    int value;
    counted() : value(++made) { ++alive; }
    virtual ~counted() { --alive; }
    virtual int kind() const { return 1; }
};
int counted::alive;
int counted::made;

struct counted_more : counted {
    static int ended;
    char more[24];
    counted_more() { memset(more, 0x5a, sizeof(more)); }
    ~counted_more() { ++ended; }
    virtual int kind() const { return 2; }
};
int counted_more::ended;

static void arrays_construct_and_destroy_each_element() {
    counted::alive = 0;
    counted::made = 0;
    counted *several = new counted[7];
    CHECK_EQ(counted::alive, 7);
    for (int i = 0; i < 7; i++) {
        CHECK_EQ(several[i].value, i + 1);
    }
    delete[] several;
    CHECK_EQ(counted::alive, 0);
}

static void a_virtual_destructor_ends_the_whole_object_through_its_base() {
    counted::alive = 0;
    counted_more::ended = 0;
    counted *object = new counted_more;
    CHECK_EQ(object->kind(), 2);
    CHECK_EQ(counted::alive, 1);
    delete object;
    CHECK_EQ(counted_more::ended, 1);
    CHECK_EQ(counted::alive, 0);
}

static void placement_new_allocates_nothing() {
    union {
        char room[sizeof(foo_class)];
        long long aligned;
    } storage;
    foo_class *object = new (storage.room) foo_class(77);
    CHECK(static_cast<void *>(object) == static_cast<void *>(storage.room));
    CHECK_EQ(object->get_foo(), 77);
}

// Kept where the compiler can't see that nothing reads them, or it takes the allocation away.
static void *volatile kept;

static void new_of_nothing_is_still_an_object_of_its_own() {
    char *a = new char[0];
    char *b = new char[0];
    CHECK(a != NULL && b != NULL && a != b);
    delete[] a;
    delete[] b;
}

static void nothrow_new_says_when_there_is_no_memory() {
    size_t huge = static_cast<size_t>(-1) / 2;
    kept = new (std::nothrow) char[huge];
    CHECK(kept == NULL);
    kept = ::operator new(huge, std::nothrow);
    CHECK(kept == NULL);
}

// The most new will give in one piece, as a power of two, up to 16 MiB.
static size_t biggest_block() {
    size_t size = 1024;
    for (;;) {
        kept = new (std::nothrow) char[size * 2];
        if (kept == NULL) {
            return size;
        }
        delete[] static_cast<char *>(kept);
        if (size * 2 >= (16u << 20)) {
            return size * 2;
        }
        size *= 2;
    }
}

// A fair piece of the smallest board's heap.
struct page {
    char bytes[512];
};

// Each of these would use the heap up many times over, if a delete didn't give back what its new took.
static void delete_gives_back_what_new_took() {
    size_t biggest = biggest_block();
    CHECK(biggest >= 2 * sizeof(page));
    // Arrays, of most of what there is at a time.
    size_t most = biggest / 4 * 3;
    for (int round = 0; round < 16; round++) {
        char *block = new (std::nothrow) char[most];
        CHECK(block != NULL);
        block[0] = static_cast<char>(round);
        block[most - 1] = static_cast<char>(round);
        kept = block;
        delete[] block;
    }
    // Single objects, four times as many as could be had at once.
    size_t rounds = biggest / sizeof(page) * 4 + 16;
    for (size_t round = 0; round < rounds; round++) {
        page *one = new (std::nothrow) page;
        CHECK(one != NULL);
        one->bytes[0] = 1;
        kept = one;
        delete one;
    }
    // The functions themselves, and the nothrow forms of delete.
    for (size_t round = 0; round < rounds; round++) {
        void *raw = ::operator new(sizeof(page), std::nothrow);
        CHECK(raw != NULL);
        kept = raw;
        if (round % 2 == 0) {
            ::operator delete(raw);
        } else {
            ::operator delete(raw, std::nothrow);
        }
        raw = ::operator new[](sizeof(page), std::nothrow);
        CHECK(raw != NULL);
        kept = raw;
        ::operator delete[](raw);
    }
    // With a destructor, where an array's new keeps a count in front of what it hands out.
    for (size_t round = 0; round < rounds; round++) {
        counted_more *several = new (std::nothrow) counted_more[8];
        CHECK(several != NULL);
        kept = several;
        delete[] several;
    }
}

#if __cplusplus >= 201703L
struct alignas(64) over_aligned_foo {
    int v;
    char rest[444];
};

// Zephyr's test_new_delete_aligned and its libcxx test_new_aligned.
static void new_delete_aligned() {
    over_aligned_foo *held[4];
    for (int i = 0; i < 4; i++) {
        held[i] = new over_aligned_foo;
        CHECK_EQ(reinterpret_cast<uintptr_t>(held[i]) % alignof(over_aligned_foo), 0);
        held[i]->v = i;
    }
    for (int i = 0; i < 4; i++) {
        CHECK_EQ(held[i]->v, i);
        delete held[i];
    }
    over_aligned_foo *several = new over_aligned_foo[3];
    CHECK_EQ(reinterpret_cast<uintptr_t>(several) % alignof(over_aligned_foo), 0);
    delete[] several;
    // By the functions themselves, at alignments malloc's own blocks only have by luck, with something
    // of another size allocated before each so that the luck doesn't hold.
    static const size_t alignments[] = {32, 64, 256, 1024};
    for (size_t round = 0; round < 12; round++) {
        size_t alignment = alignments[round % 4];
        char *filler = new (std::nothrow) char[1 + 24 * round];
        CHECK(filler != NULL);
        void *raw = ::operator new(100, std::align_val_t(alignment), std::nothrow);
        CHECK(raw != NULL);
        CHECK_EQ(reinterpret_cast<uintptr_t>(raw) % alignment, 0);
        ::operator delete(raw, std::align_val_t(alignment));
        delete[] filler;
    }
    // And it comes back, as the rest does.
    size_t rounds = biggest_block() / sizeof(over_aligned_foo) * 4 + 16;
    for (size_t round = 0; round < rounds; round++) {
        over_aligned_foo *one = new (std::nothrow) over_aligned_foo;
        CHECK(one != NULL);
        kept = one;
        delete one;
    }
}
#endif

// A function's static, whose constructor takes a while: every thread that arrives meanwhile has to
// wait, and find the one object.
struct slow {
    static int constructed;
    int value;
    slow() {
        ++constructed;
        hermes_sleep_ms(30);
        value = 4242;
    }
};
int slow::constructed;

// Another, that the first's user reaches from inside a constructor: guards nest.
struct inner {
    int value;
    inner() : value(7) {}
};

static inner &the_inner() {
    static inner object;
    return object;
}

struct outer {
    int value;
    outer() : value(the_inner().value * 6) {}
};

static slow &the_slow() {
    static slow object;
    return object;
}

static const int ARRIVALS = 3;
// What samples/c_hello's thread has, which is room to wait in the kernel on any CPU here.
static const size_t ARRIVAL_STACK = 2048;
static slow *volatile found[ARRIVALS];
static volatile int found_value[ARRIVALS];

static void arrives(void *arg) {
    int index = static_cast<int>(reinterpret_cast<intptr_t>(arg));
    slow &object = the_slow();
    found_value[index] = object.value;
    found[index] = &object;
}

static void a_functions_static_is_made_once_however_many_threads_arrive() {
    hermes_thread_t threads[ARRIVALS];
    // Three, or as many as a board with 16 KiB of RAM has room for the stacks of, which is one.
    int arrivals = 0;
    while (arrivals < ARRIVALS) {
        void *index = reinterpret_cast<void *>(static_cast<intptr_t>(arrivals));
        if (hermes_thread_create(&threads[arrivals], arrives, index, ARRIVAL_STACK, 5) != 0) {
            break;
        }
        arrivals++;
    }
    CHECK(arrivals >= 1);
    // And this thread, once the first of them is in the middle of the constructor.
    hermes_sleep_ms(5);
    CHECK_EQ(the_slow().value, 4242);
    for (int i = 0; i < arrivals; i++) {
        CHECK_EQ(hermes_thread_join(threads[i], 20000), 0);
    }
    CHECK_EQ(slow::constructed, 1);
    for (int i = 0; i < arrivals; i++) {
        CHECK(found[i] == &the_slow());
        // Constructed in full by the time anyone but its maker saw it.
        CHECK_EQ(found_value[i], 4242);
    }
    static outer nested;
    CHECK_EQ(nested.value, 42);
}

// GCC's and clang's atomic builtins, which are instructions where the CPU has them and calls of
// __atomic_* where it hasn't, as on an Armv6-M, an RV32E, or a 32-bit CPU for 64 bits: Zephyr's
// tests/lib/cpp/atomics_c, without <atomic> to go through, and with the 64-bit ones.
//
// The compiler warns that an atomic bigger than the CPU can do is slow, which is what's being tested.
#pragma clang diagnostic push
#pragma clang diagnostic ignored "-Watomic-alignment"
template <class T> static void atomics_of(T big) {
    static volatile T object;
    T *where = const_cast<T *>(&object);
    __atomic_store_n(where, static_cast<T>(0), __ATOMIC_SEQ_CST);
    // A successful exchange, in a loop as a weak one may fail for no reason.
    T expected = 0;
    while (!__atomic_compare_exchange_n(where, &expected, static_cast<T>(42), true, __ATOMIC_SEQ_CST, __ATOMIC_SEQ_CST)) {
    }
    CHECK(__atomic_load_n(where, __ATOMIC_SEQ_CST) == 42);
    // One that fails says what was there.
    expected = 0;
    CHECK(!__atomic_compare_exchange_n(where, &expected, static_cast<T>(99), false, __ATOMIC_SEQ_CST, __ATOMIC_SEQ_CST));
    CHECK(expected == 42);
    CHECK(__atomic_load_n(where, __ATOMIC_SEQ_CST) == 42);
    CHECK(__atomic_exchange_n(where, big, __ATOMIC_SEQ_CST) == 42);
    CHECK(__atomic_fetch_add(where, static_cast<T>(1), __ATOMIC_SEQ_CST) == big);
    CHECK(__atomic_fetch_sub(where, static_cast<T>(3), __ATOMIC_SEQ_CST) == static_cast<T>(big + 1));
    CHECK(__atomic_fetch_or(where, static_cast<T>(0x0f), __ATOMIC_SEQ_CST) == static_cast<T>(big - 2));
    T now = static_cast<T>((big - 2) | 0x0f);
    CHECK(__atomic_fetch_and(where, static_cast<T>(0x3c), __ATOMIC_SEQ_CST) == now);
    now = static_cast<T>(now & 0x3c);
    CHECK(__atomic_fetch_xor(where, static_cast<T>(0xff), __ATOMIC_SEQ_CST) == now);
    now = static_cast<T>(now ^ 0xff);
    CHECK(__atomic_fetch_nand(where, static_cast<T>(0xf0), __ATOMIC_SEQ_CST) == now);
    now = static_cast<T>(~(now & 0xf0));
    CHECK(__atomic_load_n(where, __ATOMIC_SEQ_CST) == now);
}

static void atomics_of_every_size() {
    atomics_of<uint8_t>(0xf0);
    atomics_of<uint16_t>(0xfff0);
    atomics_of<uint32_t>(0xfffffff0u);
    atomics_of<uint64_t>(0xfffffffffffffff0ull);
}
#pragma clang diagnostic pop

// A double through `...` into C++, which on x86_64 here needs <stdarg.h>'s help, as C's does.
static double sum_of(int count, ...) {
    va_list args;
    va_start(args, count);
    double total = 0;
    for (int i = 0; i < count; i++) {
        total += va_arg(args, double);
        total += va_arg(args, int);
    }
    va_end(args);
    return total;
}

// The same argument by any qualified name for its type, which C++ takes for types of their own.
static double sum_of_qualified(int count, ...) {
    va_list args;
    va_start(args, count);
    double total = va_arg(args, const double);
    total += va_arg(args, volatile double);
    total += va_arg(args, const volatile double);
    total += va_arg(args, const int);
    va_end(args);
    return total;
}

static void doubles_come_through_variable_arguments() {
    CHECK(sum_of(3, 1.5, 1, 2.25, 2, 100.125, 3) == 109.875);
    CHECK(sum_of_qualified(4, 1.5, 2.25, 100.125, 6) == 109.875);
    char text[32];
    std::snprintf(text, sizeof(text), "%.3f %d", 2.5, 7);
    CHECK_STR(text, "2.500 7");
}

static const struct hermes_test_case cases[] = {
    HERMES_CASE(the_standard_is_the_one_kconfig_chose),
    HERMES_CASE(global_static_ctor),
    HERMES_CASE(global_static_ctor_dynmem),
    HERMES_CASE(constructors_run_by_priority_and_then_in_the_order_defined),
    HERMES_CASE(a_constructor_has_the_kernel_under_it),
    HERMES_CASE(new_delete),
    HERMES_CASE(arrays_construct_and_destroy_each_element),
    HERMES_CASE(a_virtual_destructor_ends_the_whole_object_through_its_base),
    HERMES_CASE(placement_new_allocates_nothing),
    HERMES_CASE(new_of_nothing_is_still_an_object_of_its_own),
    HERMES_CASE(nothrow_new_says_when_there_is_no_memory),
    HERMES_CASE(delete_gives_back_what_new_took),
#if __cplusplus >= 201703L
    HERMES_CASE(new_delete_aligned),
#endif
    HERMES_CASE(a_functions_static_is_made_once_however_many_threads_arrive),
    HERMES_CASE(atomics_of_every_size),
    HERMES_CASE(doubles_come_through_variable_arguments),
};

int main() { return hermes_test_run("cxx", cases, HERMES_CASES(cases)); }
