// The allocation functions: new and delete on the C library's malloc and free, which are the kernel's
// heap. See <new> for what a plain new does with no memory, where Zephyr's returns a null.
#include <hermes/autoconf.h>

#ifndef CONFIG_CPP
#error "C++ in an image needs CONFIG_CPP=y: see lib/cpp/Kconfig"
#endif

#include <cstdlib>
#include <new>

extern "C" void __hermes_cpp_no_memory(std::size_t size) __attribute__((__noreturn__));

namespace std {
const nothrow_t nothrow = nothrow_t();
}

// A new of nothing still has to be an object of its own, and malloc's of zero bytes is one.
static void *allocate(std::size_t size) { return std::malloc(size); }

static void *allocate_or_end(std::size_t size) {
    void *memory = allocate(size);
    if (memory == NULL) {
        __hermes_cpp_no_memory(size);
    }
    return memory;
}

void *operator new(std::size_t size) { return allocate_or_end(size); }
void *operator new[](std::size_t size) { return allocate_or_end(size); }
void *operator new(std::size_t size, const std::nothrow_t &) __HERMES_NOEXCEPT { return allocate(size); }
void *operator new[](std::size_t size, const std::nothrow_t &) __HERMES_NOEXCEPT { return allocate(size); }

void operator delete(void *ptr) __HERMES_NOEXCEPT { std::free(ptr); }
void operator delete[](void *ptr) __HERMES_NOEXCEPT { std::free(ptr); }
void operator delete(void *ptr, const std::nothrow_t &) __HERMES_NOEXCEPT { std::free(ptr); }
void operator delete[](void *ptr, const std::nothrow_t &) __HERMES_NOEXCEPT { std::free(ptr); }

#if __cplusplus >= 201402L
void operator delete(void *ptr, std::size_t) noexcept { std::free(ptr); }
void operator delete[](void *ptr, std::size_t) noexcept { std::free(ptr); }
#endif

#if __cplusplus >= 201703L
// malloc's own alignment, past which a block needs asking for by its alignment.
static const std::size_t ALIGNMENT = 16;

// The C library's aligned blocks are freed by free, like any other, so one delete does for all.
static void *allocate_aligned(std::size_t size, std::align_val_t alignment) {
    std::size_t align = static_cast<std::size_t>(alignment);
    if (align <= ALIGNMENT) {
        return allocate(size);
    }
    // aligned_alloc is given whole multiples of the alignment, as C asks.
    std::size_t rounded = (size + align - 1) & ~(align - 1);
    if (rounded < size) {
        return NULL;
    }
    return std::aligned_alloc(align, rounded == 0 ? align : rounded);
}

static void *allocate_aligned_or_end(std::size_t size, std::align_val_t alignment) {
    void *memory = allocate_aligned(size, alignment);
    if (memory == NULL) {
        __hermes_cpp_no_memory(size);
    }
    return memory;
}

void *operator new(std::size_t size, std::align_val_t alignment) { return allocate_aligned_or_end(size, alignment); }
void *operator new[](std::size_t size, std::align_val_t alignment) { return allocate_aligned_or_end(size, alignment); }
void *operator new(std::size_t size, std::align_val_t alignment, const std::nothrow_t &) noexcept {
    return allocate_aligned(size, alignment);
}
void *operator new[](std::size_t size, std::align_val_t alignment, const std::nothrow_t &) noexcept {
    return allocate_aligned(size, alignment);
}

void operator delete(void *ptr, std::align_val_t) noexcept { std::free(ptr); }
void operator delete[](void *ptr, std::align_val_t) noexcept { std::free(ptr); }
void operator delete(void *ptr, std::size_t, std::align_val_t) noexcept { std::free(ptr); }
void operator delete[](void *ptr, std::size_t, std::align_val_t) noexcept { std::free(ptr); }
void operator delete(void *ptr, std::align_val_t, const std::nothrow_t &) noexcept { std::free(ptr); }
void operator delete[](void *ptr, std::align_val_t, const std::nothrow_t &) noexcept { std::free(ptr); }
#endif
