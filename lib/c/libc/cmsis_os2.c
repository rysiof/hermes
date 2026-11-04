/* CMSIS-RTOS v2 over hermes.h, with CONFIG_CMSIS_RTOS_V2. Objects are on the heap; what isn't a kernel object
 * of its own (thread and event flags, a mutex's owner, the list of threads) is kept under one mutex, with one
 * condition variable that every change of flags is broadcast on. Not from interrupt handlers, but
 * osSemaphoreRelease, which is the kernel's give. No osThreadTerminate, osThreadSuspend or osThreadResume:
 * they're osError. A message's priority is taken and given back as 0: queues are in order. */
#include <hermes/autoconf.h>

#ifdef CONFIG_CMSIS_RTOS_V2
#include <cmsis_os2.h>
#include <errno.h>
#include <hermes.h>
#include <stdlib.h>
#include <string.h>

#define TICKS_PER_SEC CONFIG_SYS_CLOCK_TICKS_PER_SEC
#define KERNEL_LEVELS (CONFIG_NUM_PRIORITIES - 2)

struct os_thread {
    struct os_thread *next;
    hermes_thread_t handle;
    const char *name;
    osThreadFunc_t func;
    void *argument;
    uint32_t stack_size;
    osPriority_t priority;
    uint32_t flags;
    int joinable;
    int finished;
    int detached;
};

static hermes_mutex_t lock = HERMES_MUTEX_INIT;
static hermes_condvar_t changed = HERMES_CONDVAR_INIT;
static struct os_thread *threads;
static osKernelState_t state = osKernelInactive;
static hermes_sem_t started;
static int started_ready;

static void enter(void) { hermes_mutex_lock(&lock, HERMES_FOREVER); }
static void leave(void) { hermes_mutex_unlock(&lock); }

/* Ticks, the kernel's, as milliseconds for hermes.h, never fewer. */
static hermes_timeout_t ticks_to_ms(uint32_t ticks) {
    if (ticks == osWaitForever) {
        return HERMES_FOREVER;
    }
    uint64_t ms = ((uint64_t)ticks * 1000 + TICKS_PER_SEC - 1) / TICKS_PER_SEC;
    return ms > INT32_MAX ? HERMES_FOREVER : (hermes_timeout_t)ms;
}

static int kernel_priority(osPriority_t priority) {
    if (priority == osPriorityNone) {
        priority = osPriorityNormal;
    }
    int level = KERNEL_LEVELS - (int)(priority - 1) * KERNEL_LEVELS / (osPriorityISR - 1);
    return level < 0 ? 0 : level > KERNEL_LEVELS ? KERNEL_LEVELS : level;
}

static int valid_priority(osPriority_t priority) {
    return priority == osPriorityNone || (priority >= osPriorityIdle && priority < osPriorityISR);
}

osStatus_t osKernelInitialize(void) {
    if (state != osKernelInactive) {
        return osError;
    }
    hermes_sem_init(&started, 0, 1);
    started_ready = 1;
    state = osKernelReady;
    return osOK;
}

osStatus_t osKernelGetInfo(osVersion_t *version, char *id_buf, uint32_t id_size) {
    if (version != NULL) {
        version->api = 20010003;
        version->kernel = 1;
    }
    if (id_buf != NULL && id_size > 0) {
        strncpy(id_buf, "Hermes", id_size - 1);
        id_buf[id_size - 1] = '\0';
    }
    return osOK;
}

osKernelState_t osKernelGetState(void) { return state; }

/* Lets the threads made so far go, and never returns, as the API has it: main has no more to do. */
osStatus_t osKernelStart(void) {
    if (state != osKernelReady) {
        return osError;
    }
    state = osKernelRunning;
    hermes_sem_give(&started);
    for (;;) {
        hermes_sleep_ms(UINT32_MAX);
    }
}

static int locked;
int32_t osKernelLock(void) {
    int32_t was = locked;
    if (!locked) {
        hermes_sched_lock();
        locked = 1;
        state = osKernelLocked;
    }
    return was;
}

int32_t osKernelUnlock(void) {
    int32_t was = locked;
    if (locked) {
        locked = 0;
        state = osKernelRunning;
        hermes_sched_unlock();
    }
    return was;
}

int32_t osKernelRestoreLock(int32_t lock_state) { return lock_state ? (osKernelLock(), 1) : (osKernelUnlock(), 0); }
uint32_t osKernelGetTickCount(void) { return (uint32_t)(hermes_uptime_us() * TICKS_PER_SEC / 1000000); }
uint32_t osKernelGetTickFreq(void) { return TICKS_PER_SEC; }
uint32_t osKernelGetSysTimerCount(void) { return (uint32_t)hermes_cycles(); }
uint32_t osKernelGetSysTimerFreq(void) { return (uint32_t)hermes_cycles_per_sec(); }

/* The calling thread's record, made for a thread CMSIS didn't make, as main. Under `lock`. */
static struct os_thread *self(void) {
    hermes_thread_t me = hermes_thread_self();
    for (struct os_thread *t = threads; t != NULL; t = t->next) {
        if (t->handle == me && !t->finished) {
            return t;
        }
    }
    struct os_thread *t = calloc(1, sizeof(*t));
    if (t == NULL) {
        return NULL;
    }
    t->handle = me;
    t->name = "main";
    t->priority = osPriorityNormal;
    t->next = threads;
    threads = t;
    return t;
}

static void unlink_thread(struct os_thread *gone) {
    for (struct os_thread **at = &threads; *at != NULL; at = &(*at)->next) {
        if (*at == gone) {
            *at = gone->next;
            return;
        }
    }
}

/* A thread that's finished: freed now if nobody will join it. Under `lock`. */
static void finished(struct os_thread *t) {
    t->finished = 1;
    hermes_condvar_broadcast(&changed);
    if (t->detached) {
        unlink_thread(t);
        free(t);
    }
}

static void trampoline(void *arg) {
    struct os_thread *t = arg;
    /* Threads made before osKernelStart wait for it, as the API has them. */
    if (state == osKernelReady || state == osKernelInactive) {
        hermes_sem_take(&started, HERMES_FOREVER);
        hermes_sem_give(&started);
    }
    t->func(t->argument);
    enter();
    finished(t);
    leave();
}

osThreadId_t osThreadNew(osThreadFunc_t func, void *argument, const osThreadAttr_t *attr) {
    if (func == NULL || (attr != NULL && !valid_priority(attr->priority))) {
        return NULL;
    }
    if (!started_ready) {
        osKernelInitialize();
    }
    struct os_thread *t = calloc(1, sizeof(*t));
    if (t == NULL) {
        return NULL;
    }
    t->func = func;
    t->argument = argument;
    t->name = attr ? attr->name : NULL;
    t->stack_size = attr && attr->stack_size ? attr->stack_size : CONFIG_DYNAMIC_THREAD_STACK_SIZE;
    t->priority = attr && attr->priority != osPriorityNone ? attr->priority : osPriorityNormal;
    t->joinable = attr && (attr->attr_bits & osThreadJoinable);
    t->detached = !t->joinable;
    enter();
    if (hermes_thread_create(&t->handle, trampoline, t, t->stack_size, kernel_priority(t->priority)) != 0) {
        leave();
        free(t);
        return NULL;
    }
    t->next = threads;
    threads = t;
    /* What the kernel hasn't to keep for a join, it lets go of now, before the thread can finish and go. */
    if (!t->joinable) {
        hermes_thread_detach(t->handle);
    }
    leave();
    return t;
}

const char *osThreadGetName(osThreadId_t thread_id) { return thread_id ? ((struct os_thread *)thread_id)->name : NULL; }

osThreadId_t osThreadGetId(void) {
    enter();
    struct os_thread *t = self();
    leave();
    return t;
}

osThreadState_t osThreadGetState(osThreadId_t thread_id) {
    struct os_thread *t = thread_id;
    if (t == NULL) {
        return osThreadError;
    }
    if (t->finished) {
        return osThreadTerminated;
    }
    return t->handle == hermes_thread_self() ? osThreadRunning : osThreadReady;
}

uint32_t osThreadGetStackSize(osThreadId_t thread_id) { return thread_id ? ((struct os_thread *)thread_id)->stack_size : 0; }

osStatus_t osThreadSetPriority(osThreadId_t thread_id, osPriority_t priority) {
    struct os_thread *t = thread_id;
    if (t == NULL || priority == osPriorityNone || !valid_priority(priority)) {
        return osErrorParameter;
    }
    if (t->finished || hermes_thread_priority_set(t->handle, kernel_priority(priority)) != 0) {
        return osErrorResource;
    }
    t->priority = priority;
    return osOK;
}

osPriority_t osThreadGetPriority(osThreadId_t thread_id) {
    struct os_thread *t = thread_id;
    return t == NULL || t->finished ? osPriorityError : t->priority;
}

osStatus_t osThreadYield(void) {
    hermes_yield();
    return osOK;
}

osStatus_t osThreadDetach(osThreadId_t thread_id) {
    struct os_thread *t = thread_id;
    if (t == NULL) {
        return osErrorParameter;
    }
    enter();
    if (!t->joinable) {
        leave();
        return osErrorResource;
    }
    t->joinable = 0;
    t->detached = 1;
    hermes_thread_detach(t->handle);
    if (t->finished) {
        unlink_thread(t);
        free(t);
    }
    leave();
    return osOK;
}

osStatus_t osThreadJoin(osThreadId_t thread_id) {
    struct os_thread *t = thread_id;
    if (t == NULL) {
        return osErrorParameter;
    }
    if (!t->joinable || t->handle == hermes_thread_self()) {
        return osErrorResource;
    }
    if (hermes_thread_join(t->handle, HERMES_FOREVER) != 0) {
        return osErrorResource;
    }
    enter();
    unlink_thread(t);
    leave();
    free(t);
    return osOK;
}

void osThreadExit(void) {
    enter();
    struct os_thread *t = self();
    finished(t);
    leave();
    hermes_thread_exit();
}

osStatus_t osThreadTerminate(osThreadId_t thread_id) {
    (void)thread_id;
    return osError;
}

osStatus_t osThreadSuspend(osThreadId_t thread_id) {
    (void)thread_id;
    return osError;
}

osStatus_t osThreadResume(osThreadId_t thread_id) {
    (void)thread_id;
    return osError;
}

uint32_t osThreadGetCount(void) {
    uint32_t count = 0;
    enter();
    for (struct os_thread *t = threads; t != NULL; t = t->next) {
        count += !t->finished;
    }
    leave();
    return count;
}

/* Flags, a thread's or an event's: waits under `lock` for `flags` to be set, any or all, and takes them unless
 * told not to. */
static uint32_t wait_flags(uint32_t *word, uint32_t flags, uint32_t options, uint32_t timeout) {
    if (flags == 0 || (flags & osFlagsError)) {
        return osFlagsErrorParameter;
    }
    hermes_timeout_t ms = timeout == 0 ? HERMES_NO_WAIT : ticks_to_ms(timeout);
    int64_t deadline = hermes_uptime_ms() + ms;
    enter();
    for (;;) {
        uint32_t now = *word;
        int ready = (options & osFlagsWaitAll) ? (now & flags) == flags : (now & flags) != 0;
        if (ready) {
            if (!(options & osFlagsNoClear)) {
                *word &= ~flags;
            }
            leave();
            return now;
        }
        if (ms == HERMES_NO_WAIT) {
            leave();
            return osFlagsErrorResource;
        }
        hermes_timeout_t left = ms;
        if (ms != HERMES_FOREVER) {
            int64_t remaining = deadline - hermes_uptime_ms();
            if (remaining <= 0) {
                leave();
                return osFlagsErrorTimeout;
            }
            left = (hermes_timeout_t)remaining;
        }
        hermes_condvar_wait(&changed, &lock, left);
    }
}

static uint32_t set_flags(uint32_t *word, uint32_t flags) {
    if (flags & osFlagsError) {
        return osFlagsErrorParameter;
    }
    enter();
    *word |= flags;
    uint32_t now = *word;
    hermes_condvar_broadcast(&changed);
    leave();
    return now;
}

uint32_t osThreadFlagsSet(osThreadId_t thread_id, uint32_t flags) {
    struct os_thread *t = thread_id;
    return t == NULL ? osFlagsErrorParameter : set_flags(&t->flags, flags);
}

uint32_t osThreadFlagsClear(uint32_t flags) {
    enter();
    struct os_thread *t = self();
    uint32_t was = t->flags;
    t->flags &= ~flags;
    leave();
    return was;
}

uint32_t osThreadFlagsGet(void) {
    enter();
    uint32_t now = self()->flags;
    leave();
    return now;
}

uint32_t osThreadFlagsWait(uint32_t flags, uint32_t options, uint32_t timeout) {
    enter();
    struct os_thread *t = self();
    leave();
    return wait_flags(&t->flags, flags, options, timeout);
}

osStatus_t osDelay(uint32_t ticks) {
    if (ticks == 0) {
        return osErrorParameter;
    }
    hermes_sleep_us((uint32_t)((uint64_t)ticks * 1000000 / TICKS_PER_SEC));
    return osOK;
}

osStatus_t osDelayUntil(uint32_t ticks) {
    uint32_t now = osKernelGetTickCount();
    uint32_t left = ticks - now;
    if (left == 0 || left > 0x7fffffffU) {
        return osErrorParameter;
    }
    return osDelay(left);
}

struct os_timer {
    hermes_timer_t timer;
    osTimerFunc_t func;
    void *argument;
    osTimerType_t type;
    const char *name;
    volatile int running;
};

static void timer_expired(void *arg) {
    struct os_timer *t = arg;
    if (t->type == osTimerOnce) {
        t->running = 0;
    }
    t->func(t->argument);
}

osTimerId_t osTimerNew(osTimerFunc_t func, osTimerType_t type, void *argument, const osTimerAttr_t *attr) {
    if (func == NULL || (type != osTimerOnce && type != osTimerPeriodic)) {
        return NULL;
    }
    struct os_timer *t = calloc(1, sizeof(*t));
    if (t == NULL) {
        return NULL;
    }
    *t = (struct os_timer){.func = func, .argument = argument, .type = type, .name = attr ? attr->name : NULL};
    if (hermes_timer_create(&t->timer, timer_expired, t) != 0) {
        free(t);
        return NULL;
    }
    return t;
}

const char *osTimerGetName(osTimerId_t timer_id) { return timer_id ? ((struct os_timer *)timer_id)->name : NULL; }

osStatus_t osTimerStart(osTimerId_t timer_id, uint32_t ticks) {
    struct os_timer *t = timer_id;
    if (t == NULL || ticks == 0) {
        return osErrorParameter;
    }
    uint32_t ms = (uint32_t)ticks_to_ms(ticks);
    t->running = 1;
    if (hermes_timer_start(t->timer, ms, t->type == osTimerPeriodic ? ms : 0) != 0) {
        t->running = 0;
        return osErrorResource;
    }
    return osOK;
}

osStatus_t osTimerStop(osTimerId_t timer_id) {
    struct os_timer *t = timer_id;
    if (t == NULL) {
        return osErrorParameter;
    }
    if (!t->running) {
        return osErrorResource;
    }
    t->running = 0;
    hermes_timer_stop(t->timer);
    return osOK;
}

uint32_t osTimerIsRunning(osTimerId_t timer_id) { return timer_id ? (uint32_t)((struct os_timer *)timer_id)->running : 0; }

osStatus_t osTimerDelete(osTimerId_t timer_id) {
    struct os_timer *t = timer_id;
    if (t == NULL) {
        return osErrorParameter;
    }
    hermes_timer_delete(t->timer);
    free(t);
    return osOK;
}

struct os_event_flags {
    uint32_t flags;
    const char *name;
};

osEventFlagsId_t osEventFlagsNew(const osEventFlagsAttr_t *attr) {
    struct os_event_flags *e = calloc(1, sizeof(*e));
    if (e != NULL && attr != NULL) {
        e->name = attr->name;
    }
    return e;
}

const char *osEventFlagsGetName(osEventFlagsId_t ef_id) { return ef_id ? ((struct os_event_flags *)ef_id)->name : NULL; }

uint32_t osEventFlagsSet(osEventFlagsId_t ef_id, uint32_t flags) {
    return ef_id == NULL ? osFlagsErrorParameter : set_flags(&((struct os_event_flags *)ef_id)->flags, flags);
}

uint32_t osEventFlagsClear(osEventFlagsId_t ef_id, uint32_t flags) {
    struct os_event_flags *e = ef_id;
    if (e == NULL || (flags & osFlagsError)) {
        return osFlagsErrorParameter;
    }
    enter();
    uint32_t was = e->flags;
    e->flags &= ~flags;
    leave();
    return was;
}

uint32_t osEventFlagsGet(osEventFlagsId_t ef_id) { return ef_id ? ((struct os_event_flags *)ef_id)->flags : 0; }

uint32_t osEventFlagsWait(osEventFlagsId_t ef_id, uint32_t flags, uint32_t options, uint32_t timeout) {
    return ef_id == NULL ? osFlagsErrorParameter : wait_flags(&((struct os_event_flags *)ef_id)->flags, flags, options, timeout);
}

osStatus_t osEventFlagsDelete(osEventFlagsId_t ef_id) {
    if (ef_id == NULL) {
        return osErrorParameter;
    }
    free(ef_id);
    return osOK;
}

/* The kernel's mutex, which is recursive and inherits priority; one that isn't osMutexRecursive refuses its
 * owner a second time, with osErrorResource. */
struct os_mutex {
    hermes_mutex_t mutex;
    const char *name;
    int recursive;
    struct os_thread *owner;
    uint32_t depth;
};

static osStatus_t status_of(int error, hermes_timeout_t timeout) {
    switch (error) {
    case 0:
        return osOK;
    case -EBUSY:
    case -ENOMSG:
        return osErrorResource;
    case -EAGAIN:
        return timeout == HERMES_NO_WAIT ? osErrorResource : osErrorTimeout;
    default:
        return osError;
    }
}

osMutexId_t osMutexNew(const osMutexAttr_t *attr) {
    struct os_mutex *m = calloc(1, sizeof(*m));
    if (m == NULL) {
        return NULL;
    }
    hermes_mutex_init(&m->mutex);
    m->name = attr ? attr->name : NULL;
    m->recursive = attr && (attr->attr_bits & osMutexRecursive);
    return m;
}

const char *osMutexGetName(osMutexId_t mutex_id) { return mutex_id ? ((struct os_mutex *)mutex_id)->name : NULL; }

osStatus_t osMutexAcquire(osMutexId_t mutex_id, uint32_t timeout) {
    struct os_mutex *m = mutex_id;
    if (m == NULL) {
        return osErrorParameter;
    }
    struct os_thread *me = osThreadGetId();
    if (m->owner == me && !m->recursive) {
        return osErrorResource;
    }
    hermes_timeout_t ms = timeout == 0 ? HERMES_NO_WAIT : ticks_to_ms(timeout);
    osStatus_t status = status_of(hermes_mutex_lock(&m->mutex, ms), ms);
    if (status == osOK) {
        m->owner = me;
        m->depth++;
    }
    return status;
}

osStatus_t osMutexRelease(osMutexId_t mutex_id) {
    struct os_mutex *m = mutex_id;
    if (m == NULL) {
        return osErrorParameter;
    }
    if (m->owner != osThreadGetId()) {
        return osErrorResource;
    }
    if (--m->depth == 0) {
        m->owner = NULL;
    }
    return hermes_mutex_unlock(&m->mutex) == 0 ? osOK : osErrorResource;
}

osThreadId_t osMutexGetOwner(osMutexId_t mutex_id) { return mutex_id ? ((struct os_mutex *)mutex_id)->owner : NULL; }

osStatus_t osMutexDelete(osMutexId_t mutex_id) {
    if (mutex_id == NULL) {
        return osErrorParameter;
    }
    free(mutex_id);
    return osOK;
}

struct os_semaphore {
    hermes_sem_t sem;
    uint32_t max;
    const char *name;
};

osSemaphoreId_t osSemaphoreNew(uint32_t max_count, uint32_t initial_count, const osSemaphoreAttr_t *attr) {
    if (max_count == 0 || initial_count > max_count) {
        return NULL;
    }
    struct os_semaphore *s = calloc(1, sizeof(*s));
    if (s == NULL) {
        return NULL;
    }
    hermes_sem_init(&s->sem, initial_count, max_count);
    s->max = max_count;
    s->name = attr ? attr->name : NULL;
    return s;
}

const char *osSemaphoreGetName(osSemaphoreId_t semaphore_id) { return semaphore_id ? ((struct os_semaphore *)semaphore_id)->name : NULL; }

osStatus_t osSemaphoreAcquire(osSemaphoreId_t semaphore_id, uint32_t timeout) {
    struct os_semaphore *s = semaphore_id;
    if (s == NULL) {
        return osErrorParameter;
    }
    hermes_timeout_t ms = timeout == 0 ? HERMES_NO_WAIT : ticks_to_ms(timeout);
    return status_of(hermes_sem_take(&s->sem, ms), ms);
}

osStatus_t osSemaphoreRelease(osSemaphoreId_t semaphore_id) {
    struct os_semaphore *s = semaphore_id;
    if (s == NULL) {
        return osErrorParameter;
    }
    if (hermes_sem_count(&s->sem) >= s->max) {
        return osErrorResource;
    }
    hermes_sem_give(&s->sem);
    return osOK;
}

uint32_t osSemaphoreGetCount(osSemaphoreId_t semaphore_id) { return semaphore_id ? hermes_sem_count(&((struct os_semaphore *)semaphore_id)->sem) : 0; }

osStatus_t osSemaphoreDelete(osSemaphoreId_t semaphore_id) {
    if (semaphore_id == NULL) {
        return osErrorParameter;
    }
    free(semaphore_id);
    return osOK;
}

/* Fixed blocks, one allocation for them all, a free list, and a semaphore counting what's free. */
struct os_pool {
    hermes_sem_t free_blocks;
    void *memory;
    void *free_list;
    uint32_t count;
    uint32_t size;
    const char *name;
};

osMemoryPoolId_t osMemoryPoolNew(uint32_t block_count, uint32_t block_size, const osMemoryPoolAttr_t *attr) {
    if (block_count == 0 || block_size == 0) {
        return NULL;
    }
    struct os_pool *p = calloc(1, sizeof(*p));
    if (p == NULL) {
        return NULL;
    }
    uint32_t stride = (block_size + sizeof(void *) - 1) & ~(uint32_t)(sizeof(void *) - 1);
    p->memory = calloc(block_count, stride);
    if (p->memory == NULL) {
        free(p);
        return NULL;
    }
    for (uint32_t i = block_count; i-- > 0;) {
        void **block = (void **)((char *)p->memory + (size_t)i * stride);
        *block = p->free_list;
        p->free_list = block;
    }
    hermes_sem_init(&p->free_blocks, block_count, block_count);
    p->count = block_count;
    p->size = block_size;
    p->name = attr ? attr->name : NULL;
    return p;
}

const char *osMemoryPoolGetName(osMemoryPoolId_t mp_id) { return mp_id ? ((struct os_pool *)mp_id)->name : NULL; }

void *osMemoryPoolAlloc(osMemoryPoolId_t mp_id, uint32_t timeout) {
    struct os_pool *p = mp_id;
    if (p == NULL) {
        return NULL;
    }
    hermes_timeout_t ms = timeout == 0 ? HERMES_NO_WAIT : ticks_to_ms(timeout);
    if (hermes_sem_take(&p->free_blocks, ms) != 0) {
        return NULL;
    }
    enter();
    void **block = p->free_list;
    p->free_list = *block;
    leave();
    return block;
}

osStatus_t osMemoryPoolFree(osMemoryPoolId_t mp_id, void *block) {
    struct os_pool *p = mp_id;
    if (p == NULL || block == NULL) {
        return osErrorParameter;
    }
    uint32_t stride = (p->size + sizeof(void *) - 1) & ~(uint32_t)(sizeof(void *) - 1);
    char *at = block, *start = p->memory;
    if (at < start || at >= start + (size_t)p->count * stride || (size_t)(at - start) % stride != 0) {
        return osErrorParameter;
    }
    if (hermes_sem_count(&p->free_blocks) >= p->count) {
        return osErrorResource;
    }
    enter();
    *(void **)block = p->free_list;
    p->free_list = block;
    leave();
    hermes_sem_give(&p->free_blocks);
    return osOK;
}

uint32_t osMemoryPoolGetCapacity(osMemoryPoolId_t mp_id) { return mp_id ? ((struct os_pool *)mp_id)->count : 0; }
uint32_t osMemoryPoolGetBlockSize(osMemoryPoolId_t mp_id) { return mp_id ? ((struct os_pool *)mp_id)->size : 0; }
uint32_t osMemoryPoolGetSpace(osMemoryPoolId_t mp_id) { return mp_id ? hermes_sem_count(&((struct os_pool *)mp_id)->free_blocks) : 0; }
uint32_t osMemoryPoolGetCount(osMemoryPoolId_t mp_id) { return mp_id ? osMemoryPoolGetCapacity(mp_id) - osMemoryPoolGetSpace(mp_id) : 0; }

osStatus_t osMemoryPoolDelete(osMemoryPoolId_t mp_id) {
    struct os_pool *p = mp_id;
    if (p == NULL) {
        return osErrorParameter;
    }
    free(p->memory);
    free(p);
    return osOK;
}

struct os_queue {
    hermes_msgq_t *queue;
    uint32_t count;
    uint32_t size;
    const char *name;
};

osMessageQueueId_t osMessageQueueNew(uint32_t msg_count, uint32_t msg_size, const osMessageQueueAttr_t *attr) {
    if (msg_count == 0 || msg_size == 0) {
        return NULL;
    }
    struct os_queue *q = calloc(1, sizeof(*q));
    if (q == NULL || hermes_msgq_create(&q->queue, msg_size, msg_count) != 0) {
        free(q);
        return NULL;
    }
    q->count = msg_count;
    q->size = msg_size;
    q->name = attr ? attr->name : NULL;
    return q;
}

const char *osMessageQueueGetName(osMessageQueueId_t mq_id) { return mq_id ? ((struct os_queue *)mq_id)->name : NULL; }

osStatus_t osMessageQueuePut(osMessageQueueId_t mq_id, const void *msg_ptr, uint8_t msg_prio, uint32_t timeout) {
    struct os_queue *q = mq_id;
    (void)msg_prio;
    if (q == NULL || msg_ptr == NULL) {
        return osErrorParameter;
    }
    hermes_timeout_t ms = timeout == 0 ? HERMES_NO_WAIT : ticks_to_ms(timeout);
    return status_of(hermes_msgq_put(q->queue, msg_ptr, ms), ms);
}

osStatus_t osMessageQueueGet(osMessageQueueId_t mq_id, void *msg_ptr, uint8_t *msg_prio, uint32_t timeout) {
    struct os_queue *q = mq_id;
    if (q == NULL || msg_ptr == NULL) {
        return osErrorParameter;
    }
    hermes_timeout_t ms = timeout == 0 ? HERMES_NO_WAIT : ticks_to_ms(timeout);
    int error = hermes_msgq_get(q->queue, msg_ptr, ms);
    if (error == -ENOMSG && ms != HERMES_NO_WAIT) {
        return osErrorTimeout;
    }
    if (error == 0 && msg_prio != NULL) {
        *msg_prio = 0;
    }
    return status_of(error, ms);
}

uint32_t osMessageQueueGetCapacity(osMessageQueueId_t mq_id) { return mq_id ? ((struct os_queue *)mq_id)->count : 0; }
uint32_t osMessageQueueGetMsgSize(osMessageQueueId_t mq_id) { return mq_id ? ((struct os_queue *)mq_id)->size : 0; }
uint32_t osMessageQueueGetCount(osMessageQueueId_t mq_id) { return mq_id ? (uint32_t)hermes_msgq_count(((struct os_queue *)mq_id)->queue) : 0; }
uint32_t osMessageQueueGetSpace(osMessageQueueId_t mq_id) { return mq_id ? osMessageQueueGetCapacity(mq_id) - osMessageQueueGetCount(mq_id) : 0; }

osStatus_t osMessageQueueReset(osMessageQueueId_t mq_id) {
    struct os_queue *q = mq_id;
    if (q == NULL) {
        return osErrorParameter;
    }
    void *scratch = malloc(q->size);
    if (scratch == NULL) {
        return osErrorNoMemory;
    }
    while (hermes_msgq_get(q->queue, scratch, HERMES_NO_WAIT) == 0) {
    }
    free(scratch);
    return osOK;
}

osStatus_t osMessageQueueDelete(osMessageQueueId_t mq_id) {
    struct os_queue *q = mq_id;
    if (q == NULL) {
        return osErrorParameter;
    }
    hermes_msgq_destroy(q->queue);
    free(q);
    return osOK;
}
#endif
