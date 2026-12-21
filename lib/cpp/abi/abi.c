/* What the C++ ABI has a compiler's code call or refer to that isn't the kernel's business: where a pure
 * virtual function's slot leads, the handle destructors are registered with, and what a new that can't
 * be had does. The guards and the atomics are lib/c/src/cpp.rs, and __cxa_atexit is the C library's, with
 * atexit. See docs/DESIGN.md §7.80. */
#include <hermes/autoconf.h>

#ifndef CONFIG_CPP
#error "C++ in an image needs CONFIG_CPP=y: see lib/cpp/Kconfig"
#endif

#include <stddef.h>
#include <stdio.h>
#include <stdlib.h>

/* What says which shared object a destructor belongs to, for __cxa_atexit. There's one image, and nothing
 * looks at it, but every object file with a static object's destructor refers to it. */
void *__dso_handle = &__dso_handle;

/* A pure virtual function was called: through a base class's constructor or destructor, which is the only
 * way to get to one, before or after the object is the class that defines it. Zephyr's spins for ever;
 * this says what happened and ends the image, as a failure. */
__attribute__((__noreturn__)) void __cxa_pure_virtual(void) {
    fflush(NULL);
    fputs("C++: a pure virtual function was called\n", stderr);
    abort();
}

/* The same for one declared `= delete`. */
__attribute__((__noreturn__)) void __cxa_deleted_virtual(void) {
    fflush(NULL);
    fputs("C++: a deleted virtual function was called\n", stderr);
    abort();
}

/* A plain new found no memory, and with no exceptions it has no way to say so: see <new>. */
__attribute__((__noreturn__)) void __hermes_cpp_no_memory(size_t size) {
    fflush(NULL);
    fprintf(stderr, "C++: operator new: no memory for %lu bytes\n", (unsigned long)size);
    abort();
}
