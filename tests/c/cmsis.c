/* CMSIS-RTOS v2, as a CMSIS application has it: main sets the kernel up, makes a thread and starts the
 * kernel, which never returns, and the thread runs the cases. Each object, its timeouts in ticks, and what it
 * refuses, by the API's documentation. */
#include <cmsis_os2.h>
#include <hermes/test.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

static volatile int ran_before_start;

static void early(void *argument) {
    (void)argument;
    ran_before_start = 1;
}

static void the_kernel_starts_threads(void) {
    CHECK_EQ(osKernelGetState(), osKernelRunning);
    CHECK_EQ(osKernelGetTickFreq(), CONFIG_SYS_CLOCK_TICKS_PER_SEC);
    osVersion_t version;
    char id[16];
    CHECK_EQ(osKernelGetInfo(&version, id, sizeof(id)), osOK);
    CHECK_STR(id, "Hermes");
    CHECK(version.api >= 20010000);
    uint32_t before = osKernelGetTickCount();
    CHECK_EQ(osDelay(CONFIG_SYS_CLOCK_TICKS_PER_SEC / 50), osOK);
    CHECK(osKernelGetTickCount() - before >= CONFIG_SYS_CLOCK_TICKS_PER_SEC / 50);
    CHECK_EQ(osDelay(0), osErrorParameter);
    CHECK_EQ(ran_before_start, 1);
    CHECK_EQ(osKernelLock(), 0);
    CHECK_EQ(osKernelGetState(), osKernelLocked);
    CHECK_EQ(osKernelUnlock(), 1);
    CHECK(osKernelGetSysTimerFreq() > 0);
}

static void store(void *argument) { *(int *)argument = 42; }

static void wait_for_flags(void *argument) {
    uint32_t got = osThreadFlagsWait(0x3, osFlagsWaitAll, osWaitForever);
    *(uint32_t *)argument = got;
}

static void threads_join_and_flag(void) {
    int value = 0;
    osThreadAttr_t attr = {.name = "joinable", .attr_bits = osThreadJoinable, .stack_size = 2048, .priority = osPriorityAboveNormal};
    osThreadId_t t = osThreadNew(store, &value, &attr);
    CHECK(t != NULL);
    CHECK_STR(osThreadGetName(t), "joinable");
    CHECK_EQ(osThreadJoin(t), osOK);
    CHECK_EQ(value, 42);
    CHECK(osThreadNew(NULL, NULL, NULL) == NULL);
    osThreadAttr_t bad = {.priority = osPriorityISR};
    CHECK(osThreadNew(store, &value, &bad) == NULL);

    uint32_t got = 0;
    attr.name = "flags";
    attr.priority = osPriorityNormal;
    t = osThreadNew(wait_for_flags, &got, &attr);
    CHECK(t != NULL);
    osDelay(5);
    CHECK_EQ(osThreadFlagsSet(t, 0x1), 0x1);
    osDelay(5);
    CHECK_EQ(got, 0);
    CHECK_EQ(osThreadFlagsSet(t, 0x2) & 0x3, 0x3);
    CHECK_EQ(osThreadJoin(t), osOK);
    CHECK_EQ(got & 0x3, 0x3);
    /* A wait that times out, and one that gives up at once. */
    CHECK_EQ(osThreadFlagsWait(0x10, osFlagsWaitAny, 5), osFlagsErrorTimeout);
    CHECK_EQ(osThreadFlagsWait(0x10, osFlagsWaitAny, 0), osFlagsErrorResource);
    osThreadFlagsSet(osThreadGetId(), 0x30);
    CHECK_EQ(osThreadFlagsWait(0x10, osFlagsWaitAny | osFlagsNoClear, 0), 0x30);
    CHECK_EQ(osThreadFlagsGet(), 0x30);
    CHECK_EQ(osThreadFlagsClear(0x30), 0x30);
    CHECK_EQ(osThreadFlagsGet(), 0);
    CHECK_EQ(osThreadGetPriority(osThreadGetId()), osPriorityNormal);
    CHECK_EQ(osThreadSetPriority(osThreadGetId(), osPriorityBelowNormal), osOK);
    CHECK_EQ(osThreadGetPriority(osThreadGetId()), osPriorityBelowNormal);
    CHECK_EQ(osThreadSetPriority(osThreadGetId(), osPriorityNormal), osOK);
    CHECK_EQ(osThreadGetState(osThreadGetId()), osThreadRunning);
    CHECK_EQ(osThreadTerminate(t), osError);
}

static void detached(void *argument) {
    osDelay(5);
    *(volatile int *)argument = 1;
    osThreadExit();
}

static void detached_threads_go_by_themselves(void) {
    volatile int done = 0;
    osThreadId_t t = osThreadNew(detached, (void *)&done, NULL);
    CHECK(t != NULL);
    CHECK_EQ(osThreadJoin(t), osErrorResource);
    uint32_t count = osThreadGetCount();
    CHECK(count >= 2);
    while (!done) {
        osDelay(1);
    }
    osDelay(5);
    CHECK_EQ(osThreadGetCount(), count - 1);
}

static osMutexId_t shared;
static volatile int acquired_elsewhere;
static void try_mutex(void *argument) {
    acquired_elsewhere = osMutexAcquire(shared, (uint32_t)(uintptr_t)argument);
    if (acquired_elsewhere == osOK) {
        osMutexRelease(shared);
    }
}

static int contend(uint32_t ticks) {
    osThreadAttr_t attr = {.attr_bits = osThreadJoinable};
    osThreadId_t t = osThreadNew(try_mutex, (void *)(uintptr_t)ticks, &attr);
    osThreadJoin(t);
    return acquired_elsewhere;
}

static void mutexes_recursive_or_not(void) {
    shared = osMutexNew(NULL);
    CHECK(shared != NULL);
    CHECK_EQ(osMutexAcquire(shared, 0), osOK);
    CHECK(osMutexGetOwner(shared) == osThreadGetId());
    CHECK_EQ(osMutexAcquire(shared, 0), osErrorResource);
    CHECK_EQ(contend(0), osErrorResource);
    CHECK_EQ(contend(10), osErrorTimeout);
    CHECK_EQ(osMutexRelease(shared), osOK);
    CHECK_EQ(osMutexRelease(shared), osErrorResource);
    CHECK_EQ(contend(0), osOK);
    CHECK_EQ(osMutexDelete(shared), osOK);
    osMutexAttr_t attr = {.name = "recursive", .attr_bits = osMutexRecursive | osMutexPrioInherit};
    shared = osMutexNew(&attr);
    CHECK_STR(osMutexGetName(shared), "recursive");
    CHECK_EQ(osMutexAcquire(shared, osWaitForever), osOK);
    CHECK_EQ(osMutexAcquire(shared, osWaitForever), osOK);
    CHECK_EQ(osMutexRelease(shared), osOK);
    CHECK_EQ(contend(0), osErrorResource);
    CHECK_EQ(osMutexRelease(shared), osOK);
    CHECK(osMutexGetOwner(shared) == NULL);
    CHECK_EQ(contend(0), osOK);
    osMutexDelete(shared);
}

static void semaphores_and_pools(void) {
    osSemaphoreId_t s = osSemaphoreNew(2, 1, NULL);
    CHECK(s != NULL);
    CHECK(osSemaphoreNew(1, 2, NULL) == NULL);
    CHECK_EQ(osSemaphoreRelease(s), osOK);
    CHECK_EQ(osSemaphoreRelease(s), osErrorResource);
    CHECK_EQ(osSemaphoreGetCount(s), 2);
    CHECK_EQ(osSemaphoreAcquire(s, 0), osOK);
    CHECK_EQ(osSemaphoreAcquire(s, 0), osOK);
    CHECK_EQ(osSemaphoreAcquire(s, 0), osErrorResource);
    CHECK_EQ(osSemaphoreAcquire(s, 5), osErrorTimeout);
    CHECK_EQ(osSemaphoreDelete(s), osOK);

    osMemoryPoolId_t pool = osMemoryPoolNew(3, 10, NULL);
    CHECK(pool != NULL);
    CHECK_EQ(osMemoryPoolGetCapacity(pool), 3);
    CHECK_EQ(osMemoryPoolGetBlockSize(pool), 10);
    void *blocks[3];
    for (int i = 0; i < 3; i++) {
        blocks[i] = osMemoryPoolAlloc(pool, 0);
        CHECK(blocks[i] != NULL);
        memset(blocks[i], i, 10);
    }
    CHECK(blocks[0] != blocks[1] && blocks[1] != blocks[2]);
    CHECK(osMemoryPoolAlloc(pool, 0) == NULL);
    CHECK(osMemoryPoolAlloc(pool, 5) == NULL);
    CHECK_EQ(osMemoryPoolGetCount(pool), 3);
    CHECK_EQ(osMemoryPoolFree(pool, (char *)blocks[1] + 1), osErrorParameter);
    CHECK_EQ(osMemoryPoolFree(pool, blocks[1]), osOK);
    CHECK_EQ(osMemoryPoolGetSpace(pool), 1);
    CHECK(osMemoryPoolAlloc(pool, 0) == blocks[1]);
    CHECK_EQ(((char *)blocks[2])[9], 2);
    CHECK_EQ(osMemoryPoolDelete(pool), osOK);
}

struct reading {
    uint16_t id;
    int32_t value;
};

static void message_queues_and_event_flags(void) {
    osMessageQueueId_t q = osMessageQueueNew(2, sizeof(struct reading), NULL);
    CHECK(q != NULL);
    struct reading r = {1, -5};
    CHECK_EQ(osMessageQueuePut(q, &r, 0, 0), osOK);
    r.id = 2;
    CHECK_EQ(osMessageQueuePut(q, &r, 0, 0), osOK);
    CHECK_EQ(osMessageQueuePut(q, &r, 0, 0), osErrorResource);
    CHECK_EQ(osMessageQueuePut(q, &r, 0, 5), osErrorTimeout);
    CHECK_EQ(osMessageQueueGetCount(q), 2);
    CHECK_EQ(osMessageQueueGetSpace(q), 0);
    uint8_t prio;
    CHECK_EQ(osMessageQueueGet(q, &r, &prio, 0), osOK);
    CHECK(r.id == 1 && r.value == -5);
    CHECK_EQ(osMessageQueueReset(q), osOK);
    CHECK_EQ(osMessageQueueGetCount(q), 0);
    CHECK_EQ(osMessageQueueGet(q, &r, NULL, 0), osErrorResource);
    CHECK_EQ(osMessageQueueGet(q, &r, NULL, 5), osErrorTimeout);
    CHECK_EQ(osMessageQueueDelete(q), osOK);

    osEventFlagsId_t e = osEventFlagsNew(NULL);
    CHECK_EQ(osEventFlagsSet(e, 0x5), 0x5);
    CHECK_EQ(osEventFlagsWait(e, 0x3, osFlagsWaitAll, 0), osFlagsErrorResource);
    CHECK_EQ(osEventFlagsWait(e, 0x3, osFlagsWaitAny, 0), 0x5);
    CHECK_EQ(osEventFlagsGet(e), 0x4);
    CHECK_EQ(osEventFlagsClear(e, 0x4), 0x4);
    CHECK_EQ(osEventFlagsWait(e, 0x1, osFlagsWaitAny, 5), osFlagsErrorTimeout);
    CHECK_EQ(osEventFlagsSet(e, osFlagsError), osFlagsErrorParameter);
    CHECK_EQ(osEventFlagsDelete(e), osOK);
}

static volatile int ticks;
static void on_timer(void *argument) { ticks += *(int *)argument; }

static void timers_once_and_periodic(void) {
    int step = 1;
    osTimerId_t once = osTimerNew(on_timer, osTimerOnce, &step, NULL);
    osTimerId_t periodic = osTimerNew(on_timer, osTimerPeriodic, &step, NULL);
    CHECK(once != NULL && periodic != NULL);
    CHECK_EQ(osTimerStop(once), osErrorResource);
    ticks = 0;
    CHECK_EQ(osTimerStart(once, 5), osOK);
    CHECK(osTimerIsRunning(once));
    osDelay(30);
    CHECK_EQ(ticks, 1);
    CHECK(!osTimerIsRunning(once));
    ticks = 0;
    CHECK_EQ(osTimerStart(periodic, CONFIG_SYS_CLOCK_TICKS_PER_SEC / 100), osOK);
    osDelay(CONFIG_SYS_CLOCK_TICKS_PER_SEC / 10 + 2);
    CHECK_EQ(osTimerStop(periodic), osOK);
    int seen = ticks;
    CHECK(seen >= 8 && seen <= 11);
    osDelay(30);
    CHECK_EQ(ticks, seen);
    CHECK_EQ(osTimerStart(periodic, 0), osErrorParameter);
    CHECK_EQ(osTimerDelete(once), osOK);
    CHECK_EQ(osTimerDelete(periodic), osOK);
}

static const struct hermes_test_case cases[] = {
    HERMES_CASE(the_kernel_starts_threads),
    HERMES_CASE(threads_join_and_flag),
    HERMES_CASE(detached_threads_go_by_themselves),
    HERMES_CASE(mutexes_recursive_or_not),
    HERMES_CASE(semaphores_and_pools),
    HERMES_CASE(message_queues_and_event_flags),
    HERMES_CASE(timers_once_and_periodic),
};

static void app_main(void *argument) {
    (void)argument;
    exit(hermes_test_run("c_cmsis", cases, HERMES_CASES(cases)));
}

int main(void) {
    CHECK_EQ(osKernelInitialize(), osOK);
    CHECK_EQ(osKernelGetState(), osKernelReady);
    CHECK(osThreadNew(early, NULL, NULL) != NULL);
    osThreadAttr_t attr = {.name = "app_main", .stack_size = 8192};
    CHECK(osThreadNew(app_main, NULL, &attr) != NULL);
    osDelay(10);
    /* Nothing runs before the kernel starts. */
    CHECK_EQ(ran_before_start, 0);
    osKernelStart();
    return 1;
}
