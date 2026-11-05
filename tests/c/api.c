/* hermes.h: the kernel's threads, mutexes, semaphores, condition variables, message queues, timers, time,
 * logging and devices, from C. The devices are the simulated GPIO port and I2C EEPROM of the overlay, on
 * every board, which api_main.rs drives from the far side. */
#include <errno.h>
#include <hermes.h>
#include <hermes/test.h>
#include <stdint.h>
#include <stdio.h>
#include <string.h>

/* api_main.rs's: moves a simulated input pin, as a wire would. */
int test_gpio_drive(unsigned pin, bool high);

static void store_42(void *arg) { *(int *)arg = 42; }

static void nap(void *arg) {
    hermes_sleep_ms(50);
    *(int *)arg = 1;
}

static void threads_join_with_timeouts(void) {
    int value = 0;
    hermes_thread_t thread;
    CHECK_EQ(hermes_thread_create(&thread, store_42, &value, 2048, 5), 0);
    CHECK_EQ(hermes_thread_join(thread, HERMES_FOREVER), 0);
    CHECK_EQ(value, 42);
    CHECK_EQ(hermes_thread_join(thread, HERMES_FOREVER), -ESRCH);
    value = 0;
    CHECK_EQ(hermes_thread_create(&thread, nap, &value, 2048, 20), 0);
    CHECK_EQ(hermes_thread_join(thread, 10), -EAGAIN);
    CHECK_EQ(value, 0);
    CHECK_EQ(hermes_thread_join(thread, HERMES_FOREVER), 0);
    CHECK_EQ(value, 1);
    CHECK_EQ(hermes_thread_join(hermes_thread_self(), HERMES_FOREVER), -EDEADLK);
    CHECK_EQ(hermes_thread_create(&thread, store_42, &value, 2048, CONFIG_NUM_PRIORITIES - 1), -EINVAL);
    CHECK_EQ(hermes_thread_create(&thread, store_42, &value, 16, 5), -EINVAL);
    CHECK_EQ(hermes_thread_create(&thread, NULL, &value, 2048, 5), -EINVAL);
    CHECK_EQ(hermes_thread_create(&thread, nap, &value, 2048, 20), 0);
    CHECK_EQ(hermes_thread_detach(thread), 0);
    CHECK_EQ(hermes_thread_join(thread, HERMES_FOREVER), -EINVAL);
    int mine = hermes_thread_priority_get(hermes_thread_self());
    CHECK_EQ(mine, CONFIG_MAIN_THREAD_PRIORITY);
    CHECK_EQ(hermes_thread_priority_set(hermes_thread_self(), mine + 1), 0);
    CHECK_EQ(hermes_thread_priority_get(hermes_thread_self()), mine + 1);
    CHECK_EQ(hermes_thread_priority_set(hermes_thread_self(), mine), 0);
    hermes_sleep_ms(60);
}

static hermes_mutex_t zeroed_mutex = HERMES_MUTEX_INIT;
struct attempt {
    hermes_mutex_t *mutex;
    hermes_timeout_t timeout;
    int result;
};

static void try_mutex(void *arg) {
    struct attempt *a = arg;
    a->result = hermes_mutex_lock(a->mutex, a->timeout);
    if (a->result == 0) {
        hermes_mutex_unlock(a->mutex);
    }
}

static void try_unlock(void *arg) {
    struct attempt *a = arg;
    a->result = hermes_mutex_unlock(a->mutex);
}

static int on_another_thread(void (*entry)(void *), hermes_mutex_t *mutex, hermes_timeout_t timeout) {
    struct attempt a = {mutex, timeout, 1};
    hermes_thread_t thread;
    CHECK_EQ(hermes_thread_create(&thread, entry, &a, 2048, 5), 0);
    CHECK_EQ(hermes_thread_join(thread, HERMES_FOREVER), 0);
    return a.result;
}

static void mutexes_are_recursive_and_owned(void) {
    hermes_mutex_t *mutex = &zeroed_mutex;
    CHECK_EQ(hermes_mutex_lock(mutex, HERMES_FOREVER), 0);
    CHECK_EQ(hermes_mutex_lock(mutex, HERMES_NO_WAIT), 0);
    CHECK_EQ(on_another_thread(try_mutex, mutex, HERMES_NO_WAIT), -EBUSY);
    int64_t before = hermes_uptime_ms();
    CHECK_EQ(on_another_thread(try_mutex, mutex, 20), -EAGAIN);
    CHECK(hermes_uptime_ms() - before >= 20);
    CHECK_EQ(on_another_thread(try_unlock, mutex, 0), -EPERM);
    CHECK_EQ(hermes_mutex_unlock(mutex), 0);
    CHECK_EQ(on_another_thread(try_mutex, mutex, HERMES_NO_WAIT), -EBUSY);
    CHECK_EQ(hermes_mutex_unlock(mutex), 0);
    CHECK_EQ(on_another_thread(try_mutex, mutex, HERMES_NO_WAIT), 0);
    CHECK_EQ(hermes_mutex_unlock(mutex), -EPERM);
    hermes_mutex_t bad;
    memset(&bad, 0x5a, sizeof(bad));
    CHECK_EQ(hermes_mutex_lock(&bad, HERMES_NO_WAIT), -EINVAL);
}

static hermes_sem_t sem;
static void give_sem(void *arg) {
    (void)arg;
    hermes_sleep_ms(10);
    hermes_sem_give(&sem);
}

static void semaphores_count_to_their_limit(void) {
    CHECK_EQ(hermes_sem_init(&sem, 3, 2), -EINVAL);
    CHECK_EQ(hermes_sem_init(&sem, 1, 2), 0);
    hermes_sem_give(&sem);
    hermes_sem_give(&sem);
    CHECK_EQ(hermes_sem_count(&sem), 2);
    CHECK_EQ(hermes_sem_take(&sem, HERMES_NO_WAIT), 0);
    CHECK_EQ(hermes_sem_take(&sem, HERMES_NO_WAIT), 0);
    CHECK_EQ(hermes_sem_take(&sem, HERMES_NO_WAIT), -EBUSY);
    CHECK_EQ(hermes_sem_take(&sem, 15), -EAGAIN);
    hermes_thread_t thread;
    CHECK_EQ(hermes_thread_create(&thread, give_sem, NULL, 2048, 5), 0);
    CHECK_EQ(hermes_sem_take(&sem, HERMES_FOREVER), 0);
    CHECK_EQ(hermes_thread_join(thread, HERMES_FOREVER), 0);
}

static hermes_mutex_t cv_mutex;
static hermes_condvar_t condvar = HERMES_CONDVAR_INIT;
static int flag;

static void set_flag(void *arg) {
    (void)arg;
    hermes_sleep_ms(10);
    hermes_mutex_lock(&cv_mutex, HERMES_FOREVER);
    flag = 1;
    hermes_condvar_broadcast(&condvar);
    hermes_mutex_unlock(&cv_mutex);
}

static void condition_variables_wait_with_the_mutex(void) {
    CHECK_EQ(hermes_mutex_init(&cv_mutex), 0);
    CHECK_EQ(hermes_mutex_lock(&cv_mutex, HERMES_FOREVER), 0);
    CHECK_EQ(hermes_condvar_wait(&condvar, &cv_mutex, 10), -EAGAIN);
    hermes_thread_t thread;
    flag = 0;
    CHECK_EQ(hermes_thread_create(&thread, set_flag, NULL, 2048, 5), 0);
    while (!flag) {
        CHECK_EQ(hermes_condvar_wait(&condvar, &cv_mutex, HERMES_FOREVER), 0);
    }
    CHECK_EQ(hermes_mutex_unlock(&cv_mutex), 0);
    CHECK_EQ(hermes_thread_join(thread, HERMES_FOREVER), 0);
}

struct sample {
    uint32_t id;
    uint16_t value;
};

static void queues_keep_order(void) {
    hermes_msgq_t *queue;
    CHECK_EQ(hermes_msgq_create(&queue, sizeof(struct sample), 3), 0);
    for (uint32_t i = 0; i < 3; i++) {
        struct sample s = {i, (uint16_t)(i * 10)};
        CHECK_EQ(hermes_msgq_put(queue, &s, HERMES_NO_WAIT), 0);
    }
    struct sample s = {99, 0};
    CHECK_EQ(hermes_msgq_put(queue, &s, HERMES_NO_WAIT), -EAGAIN);
    CHECK_EQ(hermes_msgq_put(queue, &s, 10), -EAGAIN);
    CHECK_EQ(hermes_msgq_count(queue), 3);
    for (uint32_t i = 0; i < 3; i++) {
        CHECK_EQ(hermes_msgq_get(queue, &s, HERMES_NO_WAIT), 0);
        CHECK(s.id == i && s.value == i * 10);
    }
    CHECK_EQ(hermes_msgq_get(queue, &s, HERMES_NO_WAIT), -ENOMSG);
    CHECK_EQ(hermes_msgq_get(queue, &s, 10), -ENOMSG);
    CHECK_EQ(hermes_msgq_destroy(queue), 0);
}

static volatile int ticks;
static volatile hermes_thread_t ticked_on;
static void tick(void *arg) {
    ticks += *(int *)arg;
    ticked_on = hermes_thread_self();
    hermes_sem_give(&sem);
}

static void timers_call_back_on_a_thread(void) {
    hermes_sem_init(&sem, 0, 100);
    int step = 1;
    hermes_timer_t timer;
    CHECK_EQ(hermes_timer_create(&timer, tick, &step), 0);
    ticks = 0;
    CHECK_EQ(hermes_timer_start(timer, 5, 10), 0);
    for (int i = 0; i < 5; i++) {
        CHECK_EQ(hermes_sem_take(&sem, 1000), 0);
    }
    CHECK_EQ(hermes_timer_stop(timer), 0);
    int seen = ticks;
    CHECK(seen >= 5);
    CHECK(ticked_on != hermes_thread_self());
    hermes_sleep_ms(30);
    CHECK_EQ(ticks, seen);
    CHECK_EQ(hermes_timer_delete(timer), 0);
    CHECK_EQ(hermes_timer_start(timer, 5, 0), -EINVAL);
}

static void time_passes(void) {
    uint64_t start_us = hermes_uptime_us();
    int64_t start_ms = hermes_uptime_ms();
    hermes_sleep_ms(20);
    CHECK(hermes_uptime_ms() - start_ms >= 20);
    hermes_sleep_us(5000);
    CHECK(hermes_uptime_us() - start_us >= 25000);
    CHECK(hermes_cycles_per_sec() > 0);
    uint64_t cycles = hermes_cycles();
    hermes_busy_wait_us(1000);
    CHECK(hermes_cycles() > cycles);
    hermes_yield();
}

static void printing_and_logging(void) {
    CHECK_EQ(hermes_printk("printk from C: %d %s\n", 7, "ok"), 20);
    hermes_log(HERMES_LOG_LEVEL_INF, "logged from C: %d", 8);
    HERMES_LOG_WRN("a warning from C");
}

static volatile int edges;
static volatile uint32_t edge_pins;
static void on_edge(const hermes_device_t *port, uint32_t pins, void *arg) {
    (void)port;
    edges += *(int *)arg;
    edge_pins = pins;
}

static void gpio_by_its_label(void) {
    const hermes_device_t *port = hermes_device_get("sim_gpio0");
    CHECK(port != NULL);
    CHECK(hermes_device_is_ready(port));
    CHECK(hermes_device_get("no_such_device") == NULL);
    CHECK_EQ(hermes_gpio_configure(port, 0, HERMES_GPIO_OUTPUT_HIGH), 0);
    CHECK_EQ(hermes_gpio_get(port, 0), 1);
    CHECK_EQ(hermes_gpio_set(port, 0, 0), 0);
    CHECK_EQ(hermes_gpio_get(port, 0), 0);
    CHECK_EQ(hermes_gpio_toggle(port, 0), 0);
    CHECK_EQ(hermes_gpio_get(port, 0), 1);
    CHECK_EQ(hermes_gpio_configure(port, 1, HERMES_GPIO_OUTPUT_LOW | HERMES_GPIO_ACTIVE_LOW), 0);
    CHECK_EQ(hermes_gpio_get(port, 1), 0);
    CHECK_EQ(hermes_gpio_configure(port, 99, HERMES_GPIO_INPUT), -EINVAL);
    CHECK_EQ(hermes_gpio_configure(port, 2, HERMES_GPIO_INPUT | HERMES_GPIO_PULL_UP | HERMES_GPIO_PULL_DOWN), -EINVAL);

    /* Active low is logical: a high wire on such an input reads as 0. */
    CHECK_EQ(hermes_gpio_configure(port, 5, HERMES_GPIO_INPUT | HERMES_GPIO_ACTIVE_LOW), 0);
    CHECK_EQ(test_gpio_drive(5, true), 0);
    CHECK_EQ(hermes_gpio_get(port, 5), 0);
    CHECK_EQ(test_gpio_drive(5, false), 0);
    CHECK_EQ(hermes_gpio_get(port, 5), 1);

    CHECK_EQ(hermes_gpio_configure(port, 4, HERMES_GPIO_INPUT), 0);
    CHECK_EQ(test_gpio_drive(4, true), 0);
    CHECK_EQ(hermes_gpio_get(port, 4), 1);
    CHECK_EQ(test_gpio_drive(4, false), 0);
    CHECK_EQ(hermes_gpio_get(port, 4), 0);
    int step = 1;
    CHECK_EQ(hermes_gpio_add_callback(port, 1u << 4, on_edge, &step), 0);
    CHECK_EQ(hermes_gpio_interrupt_configure(port, 4, HERMES_GPIO_INT_EDGE_RISING), 0);
    edges = 0;
    test_gpio_drive(4, true);
    test_gpio_drive(4, false);
    test_gpio_drive(4, true);
    CHECK_EQ(edges, 2);
    CHECK_EQ(edge_pins, 1u << 4);
    CHECK_EQ(hermes_gpio_interrupt_configure(port, 4, HERMES_GPIO_INT_DISABLE), 0);
    test_gpio_drive(4, false);
    test_gpio_drive(4, true);
    CHECK_EQ(edges, 2);
}

static void i2c_by_its_label(void) {
    const hermes_device_t *bus = hermes_device_get("sim_i2c0");
    CHECK(bus != NULL && hermes_device_is_ready(bus));
    uint8_t byte = 0;
    CHECK_EQ(hermes_i2c_reg_read_byte(bus, 0x51, 0, &byte), -ENXIO);
    CHECK_EQ(hermes_i2c_write(bus, 0x80, &byte, 1), -EINVAL);
    const uint8_t write[] = {0x20, 'C', 'a', 'p', 'i'};
    /* The EEPROM doesn't answer while it's writing, so each write waits for it to. */
    int result;
    while ((result = hermes_i2c_write(bus, 0x50, write, sizeof(write))) == -ENXIO) {
    }
    CHECK_EQ(result, 0);
    uint8_t back[4] = {0};
    const uint8_t at = 0x20;
    while ((result = hermes_i2c_write_read(bus, 0x50, &at, 1, back, sizeof(back))) == -ENXIO) {
    }
    CHECK_EQ(result, 0);
    CHECK(memcmp(back, "Capi", 4) == 0);
    while ((result = hermes_i2c_reg_write_byte(bus, 0x50, 0x30, 0x5a)) == -ENXIO) {
    }
    CHECK_EQ(result, 0);
    while ((result = hermes_i2c_reg_read_byte(bus, 0x50, 0x30, &byte)) == -ENXIO) {
    }
    CHECK_EQ(result, 0);
    CHECK_EQ(byte, 0x5a);
}

static void the_console_is_a_uart(void) {
    const hermes_device_t *console = hermes_device_get("console");
    CHECK(console != NULL && hermes_device_is_ready(console));
    const char *line = "polled out, a byte at a time\n";
    for (const char *p = line; *p != '\0'; p++) {
        CHECK_EQ(hermes_uart_poll_out(console, (unsigned char)*p), 0);
    }
    unsigned char c;
    CHECK_EQ(hermes_uart_poll_in(hermes_device_get("sim_gpio0"), &c), -ENOTSUP);
}

static const struct hermes_test_case cases[] = {
    HERMES_CASE(threads_join_with_timeouts),
    HERMES_CASE(mutexes_are_recursive_and_owned),
    HERMES_CASE(semaphores_count_to_their_limit),
    HERMES_CASE(condition_variables_wait_with_the_mutex),
    HERMES_CASE(queues_keep_order),
    HERMES_CASE(timers_call_back_on_a_thread),
    HERMES_CASE(time_passes),
    HERMES_CASE(printing_and_logging),
    HERMES_CASE(gpio_by_its_label),
    HERMES_CASE(i2c_by_its_label),
    HERMES_CASE(the_console_is_a_uart),
};

int main(void) { return hermes_test_run("c_api", cases, HERMES_CASES(cases)); }
