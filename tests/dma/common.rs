// What every controller's tests have in common, as `include!`d by each. It's all of memory, by what's
// asked of `DmaController`, the `unsafe` way: a device with what it's given, and checks of what comes of it.

use core::sync::atomic::{AtomicU32, AtomicUsize, Ordering::SeqCst};
use hermes::cache::{self, DmaAligned, DmaDirection};
use hermes::dma::{
    Block, Channel, Config, DmaError, DmaRef, Event, Finished, Invalid, Notify, Options, State, device_address,
};
#[cfg(not(target_has_atomic = "ptr"))]
use hermes_arch_api::atomic::*;

const BUFFER: usize = if hermes_config::SMALL_RAM { 256 } else { 8192 };

struct Memory(core::cell::UnsafeCell<DmaAligned<[u8; BUFFER]>>);
// SAFETY: one case runs at a time, and each takes what it uses from here, on its own terms.
unsafe impl Sync for Memory {}

static SOURCE_MEMORY: Memory = Memory(core::cell::UnsafeCell::new(DmaAligned::new([0; BUFFER])));
static DEST_MEMORY: Memory = Memory(core::cell::UnsafeCell::new(DmaAligned::new([0; BUFFER])));

fn base(memory: &'static Memory) -> *mut u8 {
    // SAFETY: only makes a pointer.
    unsafe { (*memory.0.get()).value.as_mut_ptr() }
}

fn source_base() -> *mut u8 {
    base(&SOURCE_MEMORY)
}

fn dest_base() -> *mut u8 {
    base(&DEST_MEMORY)
}

/// A different byte for each place, and each pattern, so that a piece from anywhere else shows.
fn pattern(seed: u32, at: usize) -> u8 {
    let mixed = (at as u32)
        .wrapping_mul(2654435761)
        .wrapping_add(seed.wrapping_mul(40503));
    (mixed >> 24) as u8 ^ (at as u8) ^ seed as u8
}

const UNTOUCHED: u8 = 0x5a;

/// All of the source has a pattern, and all of the destination is something else, and a device can see them.
fn prepare(seed: u32) {
    // SAFETY: nothing's running, and these are this test's.
    unsafe {
        for at in 0..BUFFER {
            source_base().add(at).write_volatile(pattern(seed, at));
            dest_base().add(at).write_volatile(UNTOUCHED);
        }
    }
    cache::dma_sync_for_device(source_base(), BUFFER, DmaDirection::ToDevice).unwrap();
    cache::dma_sync_for_device(dest_base(), BUFFER, DmaDirection::FromDevice).unwrap();
}

/// What the CPU can see of it, once the device's finished.
fn dest_for_cpu() {
    // SAFETY: nothing's running, and this is this test's.
    unsafe { cache::dma_sync_for_cpu(dest_base(), BUFFER, DmaDirection::FromDevice).unwrap() };
}

fn dest_byte(at: usize) -> u8 {
    // SAFETY: inside it, and nothing's running.
    unsafe { dest_base().add(at).read_volatile() }
}

/// `size` bytes at `dest_at` came from `source_at`, and nothing's touched either side of that.
fn assert_copied(seed: u32, source_at: usize, dest_at: usize, size: usize) {
    for at in 0..size {
        assert_eq!(
            dest_byte(dest_at + at),
            pattern(seed, source_at + at),
            "at {at} of {size}"
        );
    }
    if dest_at > 0 {
        assert_eq!(dest_byte(dest_at - 1), UNTOUCHED, "just before");
    }
    if dest_at + size < BUFFER {
        assert_eq!(dest_byte(dest_at + size), UNTOUCHED, "just after");
    }
}

fn source_address(at: usize) -> u64 {
    device_address(source_base() as usize + at)
}

fn dest_address(at: usize) -> u64 {
    device_address(dest_base() as usize + at)
}

/// What a callback's been told, for one transfer.
struct Heard {
    blocks: AtomicU32,
    completes: AtomicU32,
    errors: AtomicU32,
    last_error_is_bus: AtomicU32,
    last_channel: AtomicU32,
    last_block: AtomicUsize,
}

static HEARD: Heard = Heard {
    blocks: AtomicU32::new(0),
    completes: AtomicU32::new(0),
    errors: AtomicU32::new(0),
    last_error_is_bus: AtomicU32::new(0),
    last_channel: AtomicU32::new(u32::MAX),
    last_block: AtomicUsize::new(0),
};

fn reset_heard() {
    HEARD.blocks.store(0, SeqCst);
    HEARD.completes.store(0, SeqCst);
    HEARD.errors.store(0, SeqCst);
    HEARD.last_error_is_bus.store(0, SeqCst);
    HEARD.last_channel.store(u32::MAX, SeqCst);
    HEARD.last_block.store(0, SeqCst);
}

const ARG: usize = 0x5ca1ab1e;

fn listen(arg: usize, channel: u32, event: Event) {
    assert_eq!(arg, ARG);
    HEARD.last_channel.store(channel, SeqCst);
    match event {
        Event::Block(index) => {
            HEARD.last_block.store(index, SeqCst);
            HEARD.blocks.fetch_add(1, SeqCst);
        }
        Event::Complete => {
            HEARD.completes.fetch_add(1, SeqCst);
        }
        Event::Error(error) => {
            if error == DmaError::Bus {
                HEARD.last_error_is_bus.store(1, SeqCst);
            }
            HEARD.errors.fetch_add(1, SeqCst);
        }
    }
}

/// Until something happens, by the clock, as a slow host can stall any device. Nothing passes on the strength of this.
fn wait_until(what: &str, condition: impl Fn() -> bool) {
    let deadline = hermes::time::uptime_millis() + 20_000;
    while !condition() {
        assert!(hermes::time::uptime_millis() < deadline, "never happened: {what}");
        hermes::time::sleep(1);
    }
}

fn wait_for_complete() {
    wait_until("completion", || HEARD.completes.load(SeqCst) > 0);
}

fn controller(name: &str) -> DmaRef {
    hermes::dma::get(name).expect("it should have started")
}

fn channels_of(dma: DmaRef) -> u32 {
    dma.capabilities().channels
}

/// One copy with everything said by the raw interface, from the callback's point of view.
fn raw_copy(dma: DmaRef, channel: u32, config: Config) {
    reset_heard();
    // SAFETY: this test's own memory, got ready by `prepare`.
    unsafe { dma.configure(channel, &config.callback(listen, ARG)).unwrap() };
    dma.start(channel).unwrap();
    wait_for_complete();
    wait_until("idle", || !dma.status(channel).unwrap().busy);
    dest_for_cpu();
}

/// Sizes of each sort that fit a buffer, smallest first, as many as there's room for.
const SIZES: [usize; 11] = [1, 2, 3, 4, 7, 16, 63, 64, 65, 200, 255];
const BIG_SIZES: [usize; 5] = [256, 1024, 4095, 4096, 4099];

fn each_size(mut f: impl FnMut(usize)) {
    for size in SIZES {
        f(size);
    }
    if !hermes_config::SMALL_RAM {
        for size in BIG_SIZES {
            f(size);
        }
    }
}

/// Data arrives right whatever its size, and wherever it starts: the two ends of a transfer needn't line up.
fn patterns_by_size_and_alignment(dma: DmaRef, unit: usize) {
    let channel = dma.request_channel(None).unwrap();
    let mut seed = 1;
    each_size(|size| {
        if size % unit != 0 || size + 64 > BUFFER {
            return;
        }
        for (source_at, dest_at) in [
            (0, 0),
            (unit, 0),
            (0, unit),
            (3 * unit, 5 * unit),
            (16 * unit, 32 * unit),
        ] {
            seed += 1;
            prepare(seed);
            let block = [Block::new(source_address(source_at), dest_address(dest_at), size)];
            raw_copy(dma, channel, Config::memory_to_memory(&block).data_size(unit as u8));
            assert_eq!(HEARD.completes.load(SeqCst), 1);
            assert_eq!(HEARD.last_channel.load(SeqCst), channel);
            assert_copied(seed, source_at, dest_at, size);
        }
    });
    dma.release_channel(channel).unwrap();
}

/// Each burst there's supposed to be, and data sizes, which come out the same, whether they did what they say or not.
fn data_sizes_and_bursts(dma: DmaRef, bursts: &[u16]) {
    let capabilities = dma.capabilities();
    let channel = dma.request_channel(None).unwrap();
    let mut seed = 500;
    for unit in [1usize, 2, 4, 8] {
        if capabilities.data_sizes & (unit as u16) == 0 {
            continue;
        }
        for &burst in bursts {
            seed += 1;
            prepare(seed);
            let size = unit * usize::from(burst) * 3 + unit;
            let block = [Block::new(source_address(0), dest_address(0), size)];
            raw_copy(
                dma,
                channel,
                Config::memory_to_memory(&block).data_size(unit as u8).burst(burst),
            );
            assert_copied(seed, 0, 0, size);
        }
    }
    dma.release_channel(channel).unwrap();
}

/// A chain's pieces go where they're told, in order, by whatever the hardware does with a chain.
fn chain_at_end(dma: DmaRef) {
    let channel = dma.request_channel(None).unwrap();
    prepare(700);
    let blocks = [
        Block::new(source_address(0), dest_address(64), 16),
        Block::new(source_address(100), dest_address(16), 32),
        Block::new(source_address(50), dest_address(128), 7),
    ];
    raw_copy(dma, channel, Config::memory_to_memory(&blocks));
    assert_eq!(HEARD.completes.load(SeqCst), 1);
    assert_eq!(HEARD.blocks.load(SeqCst), 0, "not asked for");
    let status = dma.status(channel).unwrap();
    assert_eq!(status.state, State::Done);
    assert_eq!(status.pending, 0);
    assert_eq!(status.copied, 55);
    for (from, to, size) in [(0, 64, 16), (100, 16, 32), (50, 128, 7)] {
        for at in 0..size {
            assert_eq!(dest_byte(to + at), pattern(700, from + at));
        }
    }
    assert_eq!(dest_byte(15), UNTOUCHED);
    assert_eq!(dest_byte(48), UNTOUCHED);
    assert_eq!(dest_byte(63), UNTOUCHED);
    assert_eq!(dest_byte(80), UNTOUCHED);
    assert_eq!(dest_byte(135), UNTOUCHED);
    dma.release_channel(channel).unwrap();
}

/// A notification per block, each one once, however quickly they all happen.
fn chain_each_block(dma: DmaRef) {
    let channel = dma.request_channel(None).unwrap();
    prepare(701);
    let blocks = [
        Block::new(source_address(0), dest_address(0), 8),
        Block::new(source_address(8), dest_address(8), 8),
        Block::new(source_address(16), dest_address(16), 8),
        Block::new(source_address(24), dest_address(24), 8),
    ];
    raw_copy(
        dma,
        channel,
        Config::memory_to_memory(&blocks).notify(Notify::EachBlock),
    );
    assert_eq!(HEARD.blocks.load(SeqCst), 3);
    assert_eq!(HEARD.last_block.load(SeqCst), 2);
    assert_eq!(HEARD.completes.load(SeqCst), 1);
    assert_copied(701, 0, 0, 32);
    dma.release_channel(channel).unwrap();
}

/// Every channel it says it has does what it should, and uses its own interrupt.
fn every_channel(dma: DmaRef) {
    let count = channels_of(dma);
    for number in 0..count {
        assert_eq!(dma.request_channel(None), Ok(number));
    }
    assert_eq!(dma.request_channel(None), Err(DmaError::NoChannel));
    for number in 0..count {
        let seed = 800 + number;
        prepare(seed);
        let size = 48 + number as usize;
        let block = [Block::new(source_address(0), dest_address(0), size)];
        raw_copy(dma, number, Config::memory_to_memory(&block));
        assert_eq!(HEARD.last_channel.load(SeqCst), number);
        assert_copied(seed, 0, 0, size);
    }
    for number in 0..count {
        dma.release_channel(number).unwrap();
    }
    assert_eq!(dma.release_channel(0), Err(DmaError::NotRequested));
    assert_eq!(dma.release_channel(count), Err(DmaError::BadChannel));
}

/// One channel's configuration, used again with another address and size.
fn reload(dma: DmaRef) {
    let channel = dma.request_channel(None).unwrap();
    prepare(900);
    let block = [Block::new(source_address(0), dest_address(0), 32)];
    raw_copy(dma, channel, Config::memory_to_memory(&block));
    assert_copied(900, 0, 0, 32);
    prepare(901);
    reset_heard();
    // SAFETY: this test's own memory, got ready by `prepare`.
    unsafe { dma.reload(channel, source_address(32), dest_address(128), 40).unwrap() };
    dma.start(channel).unwrap();
    wait_for_complete();
    wait_until("idle", || !dma.status(channel).unwrap().busy);
    dest_for_cpu();
    assert_copied(901, 32, 128, 40);
    assert_eq!(dest_byte(0), UNTOUCHED, "not where it went before");
    // And the same again from the start.
    prepare(902);
    reset_heard();
    dma.start(channel).unwrap();
    wait_for_complete();
    wait_until("idle", || !dma.status(channel).unwrap().busy);
    dest_for_cpu();
    assert_copied(902, 32, 128, 40);
    dma.release_channel(channel).unwrap();
}

/// Reconfiguring, and asking the wrong things, says so and doesn't do them.
fn refusals(dma: DmaRef) {
    let channel = dma.request_channel(None).unwrap();
    assert_eq!(dma.start(channel), Err(DmaError::NotConfigured));
    let bad = [Block::new(source_address(0), dest_address(0), 0)];
    // SAFETY: it's refused, and if it weren't it would be this test's memory.
    let refused = unsafe { dma.configure(channel, &Config::memory_to_memory(&bad)) };
    assert_eq!(refused, Err(DmaError::Invalid(Invalid::EmptyBlock)));
    assert_eq!(dma.start(channel), Err(DmaError::NotConfigured));
    assert_eq!(dma.stop(channel), Ok(()));
    let other = channel + 1;
    if other < channels_of(dma) {
        assert_eq!(dma.start(other), Err(DmaError::NotRequested));
    }
    assert_eq!(dma.start(channels_of(dma)), Err(DmaError::BadChannel));
    dma.release_channel(channel).unwrap();
}

/// Owning a buffer, the whole way round.
struct Owned(core::cell::UnsafeCell<DmaAligned<[u8; 64]>>);
// SAFETY: taken once, by the only test that does, and then it's the reference's.
unsafe impl Sync for Owned {}

fn owned_transfer(dma: DmaRef, source: &'static [u8], dest: &'static mut [u8]) -> (&'static [u8], &'static mut [u8]) {
    let channel = Channel::request(dma).unwrap();
    let transfer = channel.transfer(source, dest, Options::new()).ok().unwrap();
    let Finished {
        source,
        dest,
        channel,
        result,
    } = transfer.wait();
    result.unwrap();
    drop(channel);
    (source, dest)
}

static OWNED_SOURCE: Owned = Owned(core::cell::UnsafeCell::new(DmaAligned::new([0; 64])));
static OWNED_DEST: Owned = Owned(core::cell::UnsafeCell::new(DmaAligned::new([0; 64])));

/// The safe ways to use one, on real instructions for a cache, if not a real cache: on a stack, and owned.
fn safe_ways(dma: DmaRef) {
    let mut channel = Channel::request(dma).unwrap();
    let mut source = DmaAligned::new([0u8; 64]);
    let mut dest = DmaAligned::new([UNTOUCHED; 64]);
    for (at, byte) in source.value.iter_mut().enumerate() {
        *byte = pattern(1100, at);
    }
    channel.copy(&source.value, &mut dest.value).unwrap();
    assert_eq!(source.value, dest.value);
    dest.value.fill(UNTOUCHED);
    channel.scope(|scope| scope.start(&source.value, &mut dest.value).unwrap().wait().unwrap());
    assert_eq!(source.value, dest.value);
    drop(channel);

    // SAFETY: only this test takes these, and it's only run the once.
    let (source, dest) = unsafe { (&mut (*OWNED_SOURCE.0.get()).value, &mut (*OWNED_DEST.0.get()).value) };
    for (at, byte) in source.iter_mut().enumerate() {
        *byte = pattern(1101, at);
    }
    dest.fill(UNTOUCHED);
    let (source, dest) = owned_transfer(dma, &*source, dest);
    assert_eq!(source, &*dest);

    // A destination with a neighbour in its first and last lines can't be got right, where there's a cache.
    let mut lines = DmaAligned::new([UNTOUCHED; 192]);
    let channel = Channel::request(dma).unwrap();
    let inside = &mut lines.value[1..65];
    let mut channel = channel;
    let result = channel.copy(source, inside);
    if cache::dma_needs_maintenance() {
        assert_eq!(result, Err(DmaError::SharedCacheLine));
        assert_eq!(lines.value[1], UNTOUCHED);
    } else {
        assert_eq!(result, Ok(()));
        assert_eq!(&lines.value[1..65], source);
    }
}

/// Stops a channel from a callback, at its first block, so that the rest don't happen. On hardware that does a
/// block all at once, as QEMU's models do, it's the only stopping there can be, and a chain's the only way to tell.
static STOP_FROM: AtomicUsize = AtomicUsize::new(0);

fn stop_at_first_block(arg: usize, channel: u32, event: Event) {
    listen(ARG, channel, event);
    let _ = arg;
    if matches!(event, Event::Block(0)) {
        // SAFETY: it's what `stop_part_way` stored, from a `DmaRef`.
        let dma = unsafe { *(STOP_FROM.load(SeqCst) as *const DmaRef) };
        dma.stop(channel).unwrap();
    }
}

/// A chain that's stopped part way leaves the rest alone, and can be started again.
fn stop_part_way(dma: &'static DmaRef) {
    let channel = dma.request_channel(None).unwrap();
    prepare(950);
    reset_heard();
    STOP_FROM.store(core::ptr::from_ref(dma) as usize, SeqCst);
    let blocks = [
        Block::new(source_address(0), dest_address(0), 16),
        Block::new(source_address(16), dest_address(16), 16),
        Block::new(source_address(32), dest_address(32), 16),
    ];
    let config = Config::memory_to_memory(&blocks)
        .notify(Notify::EachBlock)
        .callback(stop_at_first_block, ARG);
    // SAFETY: this test's own memory, got ready by `prepare`.
    unsafe { dma.configure(channel, &config).unwrap() };
    dma.start(channel).unwrap();
    wait_until("the first block", || HEARD.blocks.load(SeqCst) > 0);
    wait_until("stopping", || !dma.status(channel).unwrap().busy);
    dest_for_cpu();
    assert_eq!(dma.status(channel).unwrap().state, State::Stopped);
    assert_eq!(HEARD.completes.load(SeqCst), 0);
    assert_eq!(HEARD.blocks.load(SeqCst), 1);
    assert_copied(950, 0, 0, 16);
    assert_eq!(dest_byte(32), UNTOUCHED, "the third never ran");
    // Nothing's wrong with it now, and it's only got as far as the first again.
    prepare(951);
    reset_heard();
    dma.start(channel).unwrap();
    wait_until("the first block", || HEARD.blocks.load(SeqCst) > 0);
    wait_until("stopping", || !dma.status(channel).unwrap().busy);
    dest_for_cpu();
    assert_copied(951, 0, 0, 16);
    dma.release_channel(channel).unwrap();
}

/// Two at once. Whether they overlap is up to the controller, and a model that does each as it's told won't.
fn two_channels(dma: DmaRef) {
    let first = dma.request_channel(None).unwrap();
    let second = dma.request_channel(None).unwrap();
    prepare(960);
    let half = BUFFER / 2;
    let size = (half - 16).min(2048);
    let a = [Block::new(source_address(0), dest_address(0), size)];
    let b = [Block::new(source_address(half), dest_address(half), size)];
    reset_heard();
    // SAFETY: this test's own memory, got ready by `prepare`, and they don't overlap.
    unsafe {
        dma.configure(first, &Config::memory_to_memory(&a).callback(listen, ARG))
            .unwrap();
        dma.configure(second, &Config::memory_to_memory(&b).callback(listen, ARG))
            .unwrap();
    }
    dma.start(first).unwrap();
    dma.start(second).unwrap();
    wait_until("both", || HEARD.completes.load(SeqCst) == 2);
    wait_until("idle", || {
        !dma.status(first).unwrap().busy && !dma.status(second).unwrap().busy
    });
    dest_for_cpu();
    assert_copied(960, 0, 0, size);
    assert_copied(960, half, half, size);
    dma.release_channel(first).unwrap();
    dma.release_channel(second).unwrap();
}

/// Cyclic goes round, until something stops it. A model that does each round in the write that starts it has
/// each round's interrupt come straight after the last one's, so that nothing else ever runs. So it's
/// only stopped from the callback, as nothing else gets a chance to.
static ROUNDS_BEFORE_STOP: AtomicU32 = AtomicU32::new(0);

fn stop_after_rounds(arg: usize, channel: u32, event: Event) {
    listen(ARG, channel, event);
    let _ = arg;
    if ROUNDS_BEFORE_STOP.fetch_sub(1, SeqCst) == 1 {
        // SAFETY: it's what `cyclic` stored, from a `DmaRef`.
        let dma = unsafe { *(STOP_FROM.load(SeqCst) as *const DmaRef) };
        dma.stop(channel).unwrap();
    }
}

fn cyclic(dma: &'static DmaRef) {
    let channel = dma.request_channel(None).unwrap();
    prepare(970);
    reset_heard();
    STOP_FROM.store(core::ptr::from_ref(dma) as usize, SeqCst);
    ROUNDS_BEFORE_STOP.store(3, SeqCst);
    let block = [Block::new(source_address(0), dest_address(0), 32)];
    let config = Config::memory_to_memory(&block)
        .cyclic()
        .callback(stop_after_rounds, ARG);
    // SAFETY: this test's own memory, got ready by `prepare`.
    unsafe { dma.configure(channel, &config).unwrap() };
    dma.start(channel).unwrap();
    wait_until("three rounds", || HEARD.blocks.load(SeqCst) >= 3);
    wait_until("idle", || !dma.status(channel).unwrap().busy);
    assert_eq!(HEARD.completes.load(SeqCst), 0);
    assert_eq!(dma.status(channel).unwrap().state, State::Stopped);
    hermes::time::sleep(5);
    assert_eq!(HEARD.blocks.load(SeqCst), 3, "nothing after stopping");
    dest_for_cpu();
    assert_copied(970, 0, 0, 32);
    dma.release_channel(channel).unwrap();
}
