/* Hermes' own C API: the kernel's threads, synchronization, time, logging and devices, for C ported from
 * Zephyr's k_ and device APIs or written for Hermes. Errors are a negative errno, as Zephyr's are. See
 * docs/DESIGN.md §7.46.
 *
 * The ABI: every function is a plain C function, by these names, with no C++ or Rust in between, and
 * callbacks are plain C functions run on a Hermes thread (or, where it says so, in an interrupt handler).
 * Nothing unwinds: C here has no exceptions, and a Rust panic under a C call ends the image as any
 * panic does. Objects that say they're kept inside a C struct (mutexes, semaphores, condition variables)
 * have their kernel object in it, so they mustn't move or go away while a thread uses or waits on them,
 * and a zeroed one, as HERMES_MUTEX_INIT and the others make, is set up at its first use. */
#ifndef HERMES_H
#define HERMES_H

#include <hermes/_cdefs.h>
#include <stdarg.h>
#include <stdbool.h>
#include <stddef.h>
#include <stdint.h>
#include <sys/types.h>

__HERMES_BEGIN_DECLS

/* How long a call may wait, in milliseconds, or one of these. */
typedef int32_t hermes_timeout_t;
#define HERMES_NO_WAIT ((hermes_timeout_t)0)
#define HERMES_FOREVER ((hermes_timeout_t)-1)

/* Threads: the kernel's dynamic threads, with stacks from its heap. A priority is the kernel's, where
 * lower numbers run first, from 0 to CONFIG_NUM_PRIORITIES - 2. */
typedef pthread_t hermes_thread_t;
typedef void (*hermes_thread_entry_t)(void *arg);

int hermes_thread_create(hermes_thread_t *out, hermes_thread_entry_t entry, void *arg, size_t stack_size, int priority);
/* 0 once it's finished, -EAGAIN if it hasn't by the timeout, -EINVAL if it's detached or already joined,
 * -ESRCH if there's no such thread, -EDEADLK for the caller itself. */
int hermes_thread_join(hermes_thread_t thread, hermes_timeout_t timeout);
int hermes_thread_detach(hermes_thread_t thread);
hermes_thread_t hermes_thread_self(void);
/* Ends the calling thread, which hermes_thread_create made, as returning from its entry would. */
__HERMES_NORETURN void hermes_thread_exit(void);
/* Keeps other threads from preempting this one until the unlock, which they nest with. */
void hermes_sched_lock(void);
void hermes_sched_unlock(void);
int hermes_thread_priority_get(hermes_thread_t thread);
int hermes_thread_priority_set(hermes_thread_t thread, int priority);
void hermes_yield(void);
void hermes_sleep_ms(uint32_t ms);
void hermes_sleep_us(uint32_t us);

/* Time since boot, and the system timer's counter. */
int64_t hermes_uptime_ms(void);
uint64_t hermes_uptime_us(void);
uint64_t hermes_cycles(void);
uint64_t hermes_cycles_per_sec(void);
void hermes_busy_wait_us(uint32_t us);

/* A recursive mutex with priority inheritance: the kernel's. */
typedef struct {
    unsigned int __state;
    int __reserved;
    _Alignas(8) unsigned long long __k[__HERMES_KMUTEX_WORDS];
} hermes_mutex_t;
#define HERMES_MUTEX_INIT {0}
int hermes_mutex_init(hermes_mutex_t *mutex);
/* -EAGAIN by the timeout (-EBUSY with HERMES_NO_WAIT), and -EPERM unlocked by a thread that hasn't it. */
int hermes_mutex_lock(hermes_mutex_t *mutex, hermes_timeout_t timeout);
int hermes_mutex_unlock(hermes_mutex_t *mutex);

/* A counting semaphore, from 0 to `limit`. `give` is safe from an interrupt handler. */
typedef struct {
    unsigned int __state;
    unsigned int __reserved;
    _Alignas(8) unsigned long long __k[__HERMES_KSEM_WORDS];
} hermes_sem_t;
int hermes_sem_init(hermes_sem_t *sem, unsigned int initial, unsigned int limit);
int hermes_sem_take(hermes_sem_t *sem, hermes_timeout_t timeout);
void hermes_sem_give(hermes_sem_t *sem);
unsigned int hermes_sem_count(hermes_sem_t *sem);

typedef struct {
    unsigned int __state;
    int __reserved;
    _Alignas(8) unsigned long long __k[__HERMES_KCONDVAR_WORDS];
} hermes_condvar_t;
#define HERMES_CONDVAR_INIT {0}
int hermes_condvar_init(hermes_condvar_t *condvar);
/* Lets go of the mutex, which the caller holds once, and waits: -EAGAIN by the timeout, with the mutex
 * held again either way. */
int hermes_condvar_wait(hermes_condvar_t *condvar, hermes_mutex_t *mutex, hermes_timeout_t timeout);
int hermes_condvar_signal(hermes_condvar_t *condvar);
int hermes_condvar_broadcast(hermes_condvar_t *condvar);

/* A queue of messages of `msg_size` bytes, at most `max_msgs` of them, in order, on the heap. */
typedef struct hermes_msgq hermes_msgq_t;
int hermes_msgq_create(hermes_msgq_t **out, size_t msg_size, size_t max_msgs);
int hermes_msgq_destroy(hermes_msgq_t *queue);
/* -EAGAIN when it stays full (-ENOMSG when it stays empty) until the timeout. */
int hermes_msgq_put(hermes_msgq_t *queue, const void *message, hermes_timeout_t timeout);
int hermes_msgq_get(hermes_msgq_t *queue, void *message, hermes_timeout_t timeout);
size_t hermes_msgq_count(hermes_msgq_t *queue);

/* A timer whose expiry runs on the C library's timer thread, after `delay_ms` and then every `period_ms`
 * if that isn't 0. CONFIG_POSIX_TIMER_MAX of these and POSIX's timers at once. */
typedef int hermes_timer_t;
typedef void (*hermes_timer_expiry_t)(void *arg);
int hermes_timer_create(hermes_timer_t *out, hermes_timer_expiry_t expiry, void *arg);
int hermes_timer_start(hermes_timer_t timer, uint32_t delay_ms, uint32_t period_ms);
int hermes_timer_stop(hermes_timer_t timer);
int hermes_timer_delete(hermes_timer_t timer);

/* Straight to the console, a whole call at a time. */
int hermes_printk(const char *format, ...) __HERMES_PRINTF(1, 2);
int hermes_vprintk(const char *format, va_list args);

/* Into the kernel's log, with CONFIG_LOG, as module "c"; to the console with its level otherwise. */
#define HERMES_LOG_LEVEL_ERR 1
#define HERMES_LOG_LEVEL_WRN 2
#define HERMES_LOG_LEVEL_INF 3
#define HERMES_LOG_LEVEL_DBG 4
void hermes_log(int level, const char *format, ...) __HERMES_PRINTF(2, 3);
#define HERMES_LOG_ERR(...) hermes_log(HERMES_LOG_LEVEL_ERR, __VA_ARGS__)
#define HERMES_LOG_WRN(...) hermes_log(HERMES_LOG_LEVEL_WRN, __VA_ARGS__)
#define HERMES_LOG_INF(...) hermes_log(HERMES_LOG_LEVEL_INF, __VA_ARGS__)
#define HERMES_LOG_DBG(...) hermes_log(HERMES_LOG_LEVEL_DBG, __VA_ARGS__)

/* Devices, by their devicetree label or path, as Zephyr's device_get_binding. "console" is the chosen
 * console's UART, the one UART the API reaches. */
typedef struct hermes_device hermes_device_t;
const hermes_device_t *hermes_device_get(const char *name);
bool hermes_device_is_ready(const hermes_device_t *device);

/* The console UART, polled. poll_in is -1 with nothing there. */
int hermes_uart_poll_out(const hermes_device_t *device, unsigned char c);
int hermes_uart_poll_in(const hermes_device_t *device, unsigned char *c);

/* GPIO, with CONFIG_GPIO: Zephyr's flags, where they mean the same. */
#define HERMES_GPIO_INPUT (1u << 16)
#define HERMES_GPIO_OUTPUT (1u << 17)
#define HERMES_GPIO_OUTPUT_LOW (HERMES_GPIO_OUTPUT | (1u << 18))
#define HERMES_GPIO_OUTPUT_HIGH (HERMES_GPIO_OUTPUT | (1u << 19))
#define HERMES_GPIO_PULL_UP (1u << 4)
#define HERMES_GPIO_PULL_DOWN (1u << 5)
#define HERMES_GPIO_ACTIVE_LOW (1u << 0)
#define HERMES_GPIO_INT_DISABLE 0
#define HERMES_GPIO_INT_EDGE_RISING 1
#define HERMES_GPIO_INT_EDGE_FALLING 2
#define HERMES_GPIO_INT_EDGE_BOTH 3
#define HERMES_GPIO_INT_LEVEL_HIGH 4
#define HERMES_GPIO_INT_LEVEL_LOW 5
/* Run in the port's interrupt handler, with the pins that changed. */
typedef void (*hermes_gpio_callback_t)(const hermes_device_t *port, uint32_t pins, void *arg);
int hermes_gpio_configure(const hermes_device_t *port, unsigned int pin, uint32_t flags);
int hermes_gpio_set(const hermes_device_t *port, unsigned int pin, int value);
int hermes_gpio_get(const hermes_device_t *port, unsigned int pin);
int hermes_gpio_toggle(const hermes_device_t *port, unsigned int pin);
int hermes_gpio_interrupt_configure(const hermes_device_t *port, unsigned int pin, int mode);
int hermes_gpio_add_callback(const hermes_device_t *port, uint32_t pins, hermes_gpio_callback_t callback, void *arg);

/* I2C, with CONFIG_I2C. -ENXIO when nothing answers at the address, -EIO for other failures. */
int hermes_i2c_write(const hermes_device_t *bus, uint16_t address, const uint8_t *data, size_t length);
int hermes_i2c_read(const hermes_device_t *bus, uint16_t address, uint8_t *buffer, size_t length);
int hermes_i2c_write_read(const hermes_device_t *bus, uint16_t address, const uint8_t *out, size_t out_length, uint8_t *in, size_t in_length);
int hermes_i2c_reg_read_byte(const hermes_device_t *bus, uint16_t address, uint8_t reg, uint8_t *value);
int hermes_i2c_reg_write_byte(const hermes_device_t *bus, uint16_t address, uint8_t reg, uint8_t value);

/* With CONFIG_POSIX_FILE_SYSTEM: a FAT RAM disk of `bytes`, formatted and mounted at `/name`, for files to be
 * opened in by their paths, such as "/ram/LOG.TXT". FAT's names are 8.3. */
int hermes_fs_mount_ram(const char *name, size_t bytes);

/* Ends the image now, with what happened: 0 is success. */
__HERMES_NORETURN void hermes_exit(int status);

__HERMES_END_DECLS

#endif
