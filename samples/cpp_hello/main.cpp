// The smallest C++ sample: a static object made before main and ended after it, classes with virtual
// functions, a lock held by an object for as long as the object lasts, and new and delete, on every board
// with a C toolchain. With Hermes' minimal C++ library there are no containers or streams: the C library's
// printf is what prints.
//
//     bazel run //samples/cpp_hello:cpp_hello_qemu_riscv64
#include <cstdio>
#include <hermes.h>
#include <new>

// Made before main, by the kernel's STATIC_INIT_GNU, and ended by exit, after main returns.
class Greeter {
  public:
    Greeter() : greetings_(0) { std::printf("Greeter: made before main\n"); }
    ~Greeter() { std::printf("Greeter: ended after main, having greeted %d time(s)\n", greetings_); }
    void greet(const char *who) {
        greetings_++;
        std::printf("Hello World! This is %s on Hermes.\n", who);
    }

  private:
    int greetings_;
};

static Greeter greeter;

// A hermes.h mutex, held from an object's construction to its end, however the scope is left.
class Lock {
  public:
    explicit Lock(hermes_mutex_t &mutex) : mutex_(mutex) { hermes_mutex_lock(&mutex_, HERMES_FOREVER); }
    ~Lock() { hermes_mutex_unlock(&mutex_); }

  private:
    hermes_mutex_t &mutex_;
    Lock(const Lock &);
    Lock &operator=(const Lock &);
};

class Shape {
  public:
    virtual ~Shape() {}
    virtual const char *name() const = 0;
    virtual int sides() const = 0;
};

class Triangle : public Shape {
  public:
    const char *name() const override { return "triangle"; }
    int sides() const override { return 3; }
};

class Square : public Shape {
  public:
    const char *name() const override { return "square"; }
    int sides() const override { return 4; }
};

static hermes_mutex_t total_lock = HERMES_MUTEX_INIT;
static int total;

// Made the first time anything asks, once, whichever thread that is.
static int &counter() {
    static int count = 100;
    return count;
}

static void adds_sides(void *arg) {
    const Shape *shape = static_cast<const Shape *>(arg);
    for (int i = 0; i < 1000; i++) {
        Lock lock(total_lock);
        total += shape->sides();
        counter()++;
    }
}

int main() {
    greeter.greet("C++");
    std::printf("compiled as C++%ld by clang %d.%d\n", (__cplusplus / 100) % 100, __clang_major__, __clang_minor__);

    // One more thread and this one, each adding a shape's sides a thousand times: two is what the smallest
    // boards here have room for the stacks of.
    Shape *shapes[2] = {new Triangle, new Square};
    for (int i = 0; i < 2; i++) {
        std::printf("a %s has %d sides\n", shapes[i]->name(), shapes[i]->sides());
    }
    hermes_thread_t thread;
    if (hermes_thread_create(&thread, adds_sides, shapes[0], 2048, 5) != 0) {
        std::printf("no thread\n");
        return 1;
    }
    adds_sides(shapes[1]);
    hermes_thread_join(thread, HERMES_FOREVER);
    for (int i = 0; i < 2; i++) {
        delete shapes[i];
    }
    std::printf("two threads counted %d sides, and to %d\n", total, counter());

    // More than there could be, by a number the compiler can't see, or it refuses to compile it, and kept
    // where it can't see that nothing uses it, or it takes the allocation to have worked and leaves it out.
    volatile std::size_t far_too_many = static_cast<std::size_t>(-1) / 8;
    static int *volatile none;
    none = new (std::nothrow) int[far_too_many];
    std::printf("new of far too much: %s\n", none == nullptr ? "null, as nothrow says" : "something");
    return 0;
}
