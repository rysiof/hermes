//! Loading apps, services and drivers from memory, while the system runs.
//!
//! An image anywhere in memory goes in, and a running module comes out. Apps and services get
//! a domain of their own and a thread in user mode, so a wrong or hostile one can only hurt
//! itself. Drivers run in the kernel and can do anything the kernel can, so they're only for
//! code as trusted as the kernel: the loader checks their format, but can't check their intent.
//!
//! The image is never used after loading, so it can be anywhere, in any state, and be reused.
//!
//! With `CONFIG_MODULE_SIG`, an image's Ed25519 signature is checked before anything else is looked at,
//! against `CONFIG_MODULE_SIG_KEY`: see `hermes_crypto::module_sig` for the format. That says who built
//! a module, not that it's any good.

use crate::domain::{self, Access, DomainError, DomainId, Region};
use crate::lock::{KCell, KernelGuard};
use crate::mem;
use crate::thread::{self, ThreadEnd, UserEntry};
use crate::{Arch, Cpu, ipc, irq};
use core::ptr::NonNull;
use hermes_abi::{DriverApi, DriverIrqHandler, DriverServiceHandler, Error, Manifest, ModuleKind, driver_op};
use hermes_drivers::memprot::{GRANULE, MemProtect, Protection};
use hermes_kcore::elf::{self, ElfError, Machine, Plan, SegmentAccess};
use hermes_kcore::{Priority, ThreadId};

pub use hermes_abi::ModuleKind as Kind;

const MAX_MODULES: usize = hermes_config::MAX_MODULES as usize;
const KERNEL_STACK: usize = hermes_config::USER_KERNEL_STACK_SIZE as usize;

/// Why a module couldn't be loaded.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum LoadError {
    /// The image is malformed, or isn't for this kernel.
    Image(ElfError),
    /// Not enough memory, or `CONFIG_MAX_MODULES` are already loaded.
    NoResources,
    /// The memory protection hardware can't express the module's layout.
    Domain(DomainError),
    /// A driver's init returned this code.
    DriverInit(usize),
    /// It has no signature, and `CONFIG_MODULE_SIG_FORCE` says it needs one.
    Unsigned,
    /// Its signature isn't `CONFIG_MODULE_SIG_KEY`'s, of this image, or its trailer makes no sense.
    BadSignature,
}

/// The image to load, once its signature is seen to be right: everything before the trailer.
#[cfg(CONFIG_MODULE_SIG)]
fn check_signature(image: &[u8]) -> Result<&[u8], LoadError> {
    use hermes_crypto::module_sig::{self, SignatureError};
    const KEY: [u8; 32] = module_sig::public_key_from_hex(hermes_config::MODULE_SIG_KEY);
    match module_sig::verify(image, &KEY) {
        Ok(image) => Ok(image),
        Err(SignatureError::Unsigned) if !cfg!(CONFIG_MODULE_SIG_FORCE) => Ok(image),
        Err(SignatureError::Unsigned) => Err(LoadError::Unsigned),
        Err(SignatureError::Malformed | SignatureError::BadSignature) => Err(LoadError::BadSignature),
    }
}

#[cfg(not(CONFIG_MODULE_SIG))]
fn check_signature(image: &[u8]) -> Result<&[u8], LoadError> {
    Ok(image)
}

/// Why a module couldn't be unloaded.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum UnloadError {
    /// No such module.
    NotLoaded,
    /// A driver left an interrupt handler or a service behind, and its code would be gone
    /// when that next ran. Its exit routine has run, and it stays loaded.
    StillInUse,
}

/// A loaded module.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct ModuleId(u16);

/// A module's memory and what uses it.
#[derive(Clone, Copy)]
struct Module {
    manifest: Manifest,
    kind: ModuleKind,
    memory: NonNull<u8>,
    span: usize,
    entry: usize,
    runner: Option<Runner>,
    code: (usize, usize),
}

/// What a user-mode module has, that a driver doesn't.
#[derive(Clone, Copy)]
struct Runner {
    domain: DomainId,
    thread: ThreadId,
    user_stack: NonNull<u8>,
    kernel_stack: NonNull<u8>,
}

// SAFETY: these pointers are to heap memory owned by the table entry.
unsafe impl Send for Module {}

static MODULES: KCell<[Option<Module>; MAX_MODULES]> = KCell::new([None; MAX_MODULES]);

/// A module stored in the image by its build rule.
pub struct Embedded {
    pub image: &'static [u8],
}

/// A host link only defines a section's bounds if the section exists, so there's always
/// one record, which is skipped because it's empty.
#[used]
#[unsafe(link_section = "hermes_modules")]
static SENTINEL: Embedded = Embedded { image: &[] };

unsafe extern "C" {
    // Only the addresses matter, so the type is an opaque placeholder.
    static __start_hermes_modules: u8;
    static __stop_hermes_modules: u8;
}

fn embedded_images() -> impl Iterator<Item = &'static [u8]> {
    // SAFETY: the linker brackets the section, holding only records placed by the build rule.
    let records = unsafe {
        let start = (&raw const __start_hermes_modules).cast::<Embedded>();
        let end = (&raw const __stop_hermes_modules).cast::<Embedded>();
        core::slice::from_raw_parts(start, end.offset_from(start) as usize)
    };
    records.iter().map(|r| r.image).filter(|i| !i.is_empty())
}

/// The image embedded under this module name, if there is one.
pub fn embedded(name: &str) -> Option<&'static [u8]> {
    embedded_images().find(|image| {
        elf::parse(image, Machine::native(), hermes_config::MODULE_MAX_SIZE as usize)
            .and_then(|plan| elf::find_manifest(image, &plan))
            .is_ok_and(|m| m.name() == Some(name))
    })
}

/// Loads and starts every module embedded in the image. One that fails is reported and
/// skipped, as it's no reason to stop the rest of the system from coming up.
pub fn start_embedded() {
    for image in embedded_images() {
        if let Err(error) = load(image) {
            crate::println!("loader: a module embedded in the image didn't load: {:?}", error);
        }
    }
}

fn access_of(access: SegmentAccess) -> Access {
    match access {
        SegmentAccess::ReadOnly => Access::ReadOnly,
        SegmentAccess::ReadWrite => Access::ReadWrite,
        SegmentAccess::ReadExecute => Access::ReadExecute,
    }
}

/// Everything allocated so far, given back if a later step fails.
struct Cleanup {
    memory: Option<NonNull<u8>>,
    user_stack: Option<NonNull<u8>>,
    kernel_stack: Option<NonNull<u8>>,
    domain: Option<DomainId>,
}

impl Drop for Cleanup {
    fn drop(&mut self) {
        if let Some(domain) = self.domain {
            let _ = domain::destroy(domain);
        }
        for memory in [self.memory, self.user_stack, self.kernel_stack].into_iter().flatten() {
            // SAFETY: nothing has run from this memory, which is exclusively this load's.
            unsafe { mem::free(memory) };
        }
    }
}

/// Memory on the alignment the MPU boards need for a region, which on others is just tidy.
fn alloc_aligned(size: usize, minimum: usize) -> Result<NonNull<u8>, LoadError> {
    let align = size.next_power_of_two().max(minimum);
    mem::alloc_zeroed(size, align).map_err(|_| LoadError::NoResources)
}

/// A module's regions, relative to where it loads, and how much memory they take in all.
struct Layout {
    regions: [Option<Region>; elf::MAX_SEGMENTS],
    span: usize,
}

/// Works out the regions of a module. Neighbouring pages with the same access are one region,
/// as regions are what run out.
///
/// An MPU has so few that it's worth giving up some precision: read-only data is executable,
/// and writable memory carries on to the end of a block, so that it starts small where it's
/// aligned small and then doubles. That can only take in more of the module's own memory.
fn layout(plan: &Plan) -> Layout {
    let scarce = Protection::SCARCE_POWER_OF_TWO_REGIONS;
    let mut out = Layout {
        regions: [None; elf::MAX_SEGMENTS],
        span: plan.span,
    };
    let mut count = 0;
    for segment in plan.segments.iter().flatten() {
        let (start, size) = segment.pages();
        let access = match access_of(segment.access) {
            Access::ReadOnly if scarce => Access::ReadExecute,
            access => access,
        };
        let merged = count > 0
            && out.regions[count - 1]
                .is_some_and(|last: Region| last.access == access && start <= last.start + last.size);
        if merged && let Some(last) = &mut out.regions[count - 1] {
            last.size = (start + size).max(last.start + last.size) - last.start;
        } else {
            out.regions[count] = Some(Region::new(start, size, access));
            count += 1;
        }
    }
    if scarce
        && count > 0
        && let Some(last) = &mut out.regions[count - 1]
        && last.access == Access::ReadWrite
    {
        let mut end = last.start;
        while end < last.start + last.size {
            end += 1 << end.trailing_zeros();
        }
        last.size = end - last.start;
        out.span = out.span.max(end);
    }
    out
}

/// Loads the module in `image` and starts it. Returns once an app or service's thread is ready,
/// which it may already have started on, or when a driver's init has returned.
pub fn load(image: &[u8]) -> Result<ModuleId, LoadError> {
    let image = check_signature(image)?;
    let machine = Machine::native();
    let plan = elf::parse(image, machine, hermes_config::MODULE_MAX_SIZE as usize).map_err(LoadError::Image)?;
    let manifest = elf::find_manifest(image, &plan).map_err(LoadError::Image)?;
    let kind = ModuleKind::from_raw(manifest.kind).ok_or(LoadError::Image(ElfError::BadManifest))?;

    let slot = {
        let mut guard = KernelGuard::lock();
        let table = MODULES.get(&mut guard.token);
        table.iter().position(Option::is_none).ok_or(LoadError::NoResources)?
    };

    let mut cleanup = Cleanup {
        memory: None,
        user_stack: None,
        kernel_stack: None,
        domain: None,
    };
    let regions = layout(&plan);
    let memory = alloc_aligned(regions.span, machine.base_align())?;
    cleanup.memory = Some(memory);
    place(image, &plan, memory)?;

    let module = match kind {
        ModuleKind::Driver => start_driver(&plan, memory, regions.span, manifest)?,
        ModuleKind::App | ModuleKind::Service => start_user(&plan, &regions, memory, manifest, kind, &mut cleanup)?,
    };
    // Now owned by the module table.
    core::mem::forget(cleanup);

    let mut guard = KernelGuard::lock();
    let table = MODULES.get(&mut guard.token);
    // A slot may have been taken by a load on another thread since it was chosen above, as
    // loading takes long enough that the lock can't be held throughout.
    let free = table.iter().position(Option::is_none).unwrap_or(slot);
    assert!(table[free].is_none(), "CONFIG_MAX_MODULES loads raced to the last slot");
    table[free] = Some(module);
    Ok(ModuleId(free as u16))
}

/// Copies a module to its memory and fixes it up for that address.
fn place(image: &[u8], plan: &Plan, memory: NonNull<u8>) -> Result<(), LoadError> {
    // SAFETY: the allocation is `span` bytes and exclusively this function's for now.
    let bytes = unsafe { core::slice::from_raw_parts_mut(memory.as_ptr(), plan.span) };
    elf::copy_segments(image, plan, bytes).map_err(LoadError::Image)?;
    elf::relocate(image, plan, bytes, memory.as_ptr() as usize as u64).map_err(LoadError::Image)?;
    Cpu::sync_icache(memory.as_ptr() as usize, plan.span);
    Ok(())
}

fn start_user(
    plan: &Plan,
    regions: &Layout,
    memory: NonNull<u8>,
    manifest: Manifest,
    kind: ModuleKind,
    cleanup: &mut Cleanup,
) -> Result<Module, LoadError> {
    let base = memory.as_ptr() as usize;
    let domain = domain::create().map_err(LoadError::Domain)?;
    cleanup.domain = Some(domain);

    for region in regions.regions.iter().flatten() {
        let placed = Region::new(base + region.start, region.size, region.access);
        domain::add_region(domain, placed).map_err(LoadError::Domain)?;
    }

    let mut stack_size = (manifest.stack_size as usize).max(GRANULE).next_multiple_of(GRANULE);
    if Protection::SCARCE_POWER_OF_TWO_REGIONS {
        stack_size = stack_size.next_power_of_two();
    }
    let user_stack = alloc_aligned(stack_size, GRANULE)?;
    cleanup.user_stack = Some(user_stack);
    let stack_region = Region::new(user_stack.as_ptr() as usize, stack_size, Access::ReadWrite);
    domain::add_region(domain, stack_region).map_err(LoadError::Domain)?;

    let kernel_stack = mem::alloc(KERNEL_STACK, 16).map_err(|_| LoadError::NoResources)?;
    cleanup.kernel_stack = Some(kernel_stack);

    let priority = manifest
        .priority
        .clamp(hermes_config::MODULE_MIN_PRIORITY, hermes_config::NUM_PRIORITIES - 2) as Priority;
    let thread = thread::spawn_user(
        UserEntry {
            pc: base + plan.entry,
            arg: 0,
            sp: (user_stack.as_ptr() as usize + stack_size) & !15,
            domain,
            own_stack: None,
        },
        (kernel_stack.as_ptr(), KERNEL_STACK),
        priority,
    );
    Ok(Module {
        manifest,
        kind,
        memory,
        span: regions.span,
        entry: plan.entry,
        runner: Some(Runner {
            domain,
            thread,
            user_stack,
            kernel_stack,
        }),
        code: (0, 0),
    })
}

fn code_range(plan: &Plan, base: usize) -> (usize, usize) {
    let code = plan
        .segments
        .iter()
        .flatten()
        .find(|s| s.access == SegmentAccess::ReadExecute);
    code.map_or((0, 0), |segment| {
        let (start, size) = segment.pages();
        (base + start, size)
    })
}

type DriverEntry = extern "C" fn(usize, *const DriverApi) -> usize;

fn driver_entry(memory: NonNull<u8>, entry: usize) -> DriverEntry {
    let address = memory.as_ptr() as usize + entry;
    // SAFETY: the module's entry point, in code just mapped executable, follows this ABI by
    // virtue of being a driver.
    unsafe { core::mem::transmute::<usize, DriverEntry>(address) }
}

fn start_driver(plan: &Plan, memory: NonNull<u8>, span: usize, manifest: Manifest) -> Result<Module, LoadError> {
    let (code_start, code_size) = code_range(plan, memory.as_ptr() as usize);
    let hardware = {
        let _guard = KernelGuard::lock();
        Protection::set_kernel_executable(code_start, code_size, true)
    };
    hardware.map_err(|_| LoadError::Domain(DomainError::Hardware))?;

    let status = driver_entry(memory, plan.entry)(driver_op::INIT, &DRIVER_API);
    if status != 0 {
        let _guard = KernelGuard::lock();
        let _ = Protection::set_kernel_executable(code_start, code_size, false);
        return Err(LoadError::DriverInit(status));
    }
    Ok(Module {
        manifest,
        kind: ModuleKind::Driver,
        memory,
        span,
        entry: plan.entry,
        runner: None,
        code: (code_start, code_size),
    })
}

/// How a user-mode module's thread finished, if it has. A driver has no thread, and so `None`.
pub fn end_of(id: ModuleId) -> Option<ThreadEnd> {
    let module = module(id)?;
    thread::end_of(module.runner?.thread)
}

/// Waits until a user-mode module's thread has finished, checking once per millisecond.
pub fn wait(id: ModuleId) -> Option<ThreadEnd> {
    let thread = module(id)?.runner?.thread;
    loop {
        if let Some(end) = thread::end_of(thread) {
            return Some(end);
        }
        thread::sleep(1);
    }
}

fn module(id: ModuleId) -> Option<Module> {
    let mut guard = KernelGuard::lock();
    MODULES.get(&mut guard.token).get(id.0 as usize).copied().flatten()
}

/// What a module says it is, and where it landed.
pub fn info(id: ModuleId) -> Option<(ModuleKind, usize, usize)> {
    module(id).map(|m| (m.kind, m.memory.as_ptr() as usize, m.span))
}

/// Goes through what's loaded, in no special order, with each one's name, kind and memory.
pub fn for_each(mut visit: impl FnMut(&str, ModuleKind, usize)) {
    for index in 0..MAX_MODULES {
        // On a copy, since this can take as long as `visit` likes.
        if let Some(module) = module(ModuleId(index as u16)) {
            visit(module.manifest.name().unwrap_or("?"), module.kind, module.span);
        }
    }
}

/// Finds a loaded module by name.
pub fn find(name: &str) -> Option<ModuleId> {
    let mut guard = KernelGuard::lock();
    let table = MODULES.get(&mut guard.token);
    table
        .iter()
        .position(|m| m.as_ref().is_some_and(|m| m.manifest.name() == Some(name)))
        .map(|index| ModuleId(index as u16))
}

/// Stops a module and gives back all its memory, whatever it's doing. A driver has to agree:
/// its exit routine runs, and if a handler of it is still connected it stays.
pub fn unload(id: ModuleId) -> Result<(), UnloadError> {
    let module = module(id).ok_or(UnloadError::NotLoaded)?;
    match module.runner {
        Some(runner) => {
            thread::kill(runner.thread);
            thread::reap(runner.thread);
            ipc::domain_ended(runner.domain);
            domain::destroy(runner.domain).expect("the domain's only thread just ended");
            // SAFETY: the thread is gone, and with it everything that used these.
            unsafe {
                mem::free(runner.user_stack);
                mem::free(runner.kernel_stack);
            }
        }
        None => {
            driver_entry(module.memory, module.entry)(driver_op::EXIT, &DRIVER_API);
            let (start, end) = (
                module.memory.as_ptr() as usize,
                module.memory.as_ptr() as usize + module.span,
            );
            if irq::any_handler_in(start, end) || ipc::any_function_in(start, end) {
                return Err(UnloadError::StillInUse);
            }
            let _guard = KernelGuard::lock();
            Protection::set_kernel_executable(module.code.0, module.code.1, false)
                .expect("taking away access can't need more resources");
        }
    }
    let mut guard = KernelGuard::lock();
    MODULES.get(&mut guard.token)[id.0 as usize] = None;
    drop(guard);
    // SAFETY: no thread or handler can reach this memory now.
    unsafe { mem::free(module.memory) };
    Ok(())
}

extern "C" fn api_print(text: *const u8, len: usize) {
    // SAFETY: a driver is as trusted as the kernel, so its word is good for this.
    let text = unsafe { core::slice::from_raw_parts(text, len) };
    if let Ok(text) = core::str::from_utf8(text) {
        crate::print!("{}", text);
    }
}

extern "C" fn api_irq_connect_shared(line: u32, priority: u32, handler: DriverIrqHandler, arg: usize) -> i64 {
    match irq::connect_shared_raw(line, priority as u8, irq::Handler::SharedC(handler, arg)) {
        Ok(handle) => handle.to_raw() as i64,
        Err(_) => Error::NoResources.to_wire() as isize as i64,
    }
}

extern "C" fn api_irq_disconnect(handle: i64) {
    irq::disconnect_handle(irq::IrqHandle::from_raw(handle as u64));
}

extern "C" fn api_irq_raise_soft() {
    irq::raise_soft();
}

extern "C" fn api_alloc(size: usize, align: usize) -> *mut u8 {
    mem::alloc(size, align).map_or(core::ptr::null_mut(), NonNull::as_ptr)
}

extern "C" fn api_free(memory: *mut u8) {
    if let Some(memory) = NonNull::new(memory) {
        // SAFETY: a driver is as trusted as the kernel, so its word is good for this.
        unsafe { mem::free(memory) };
    }
}

extern "C" fn api_service_register(name: *const u8, len: usize, handler: DriverServiceHandler, arg: usize) -> i64 {
    // SAFETY: a driver is as trusted as the kernel, so its word is good for this.
    let name = unsafe { core::slice::from_raw_parts(name, len) };
    match ipc::register_function(name, handler, arg) {
        Ok(handle) => handle as i64,
        Err(error) => error.to_wire() as isize as i64,
    }
}

extern "C" fn api_service_unregister(handle: i64) {
    ipc::unregister_function(handle as usize);
}

extern "C" fn api_panic(text: *const u8, len: usize) -> ! {
    // SAFETY: a driver is as trusted as the kernel, so its word is good for this.
    let text = unsafe { core::slice::from_raw_parts(text, len) };
    panic!("in a loaded driver: {}", core::str::from_utf8(text).unwrap_or("?"));
}

/// A driver is as trusted as the kernel, but its bytes get the same treatment as any others'.
extern "C" fn api_log(level: usize, module: *const u8, module_len: usize, text: *const u8, text_len: usize) {
    #[cfg(CONFIG_LOG)]
    if let Some(level) = hermes_abi::LogLevel::from_raw(level)
        && crate::log::user::wanted(level)
    {
        use hermes_kcore::log::record::sanitize;
        // SAFETY: a driver can do what it likes anyway, so it's trusted to pass its own memory.
        let name = unsafe { core::slice::from_raw_parts(module, module_len) };
        // SAFETY: as above.
        let message = unsafe { core::slice::from_raw_parts(text, text_len) };
        let mut name_copy = [0; hermes_abi::LOG_MODULE_NAME_LEN];
        let name_len = name.len().min(name_copy.len());
        name_copy[..name_len].copy_from_slice(&name[..name_len]);
        let mut copy = [0; crate::log::MAX_RECORD];
        let len = message.len().min(copy.len());
        copy[..len].copy_from_slice(&message[..len]);
        crate::log::log_raw(level, sanitize(&mut name_copy[..name_len]), sanitize(&mut copy[..len]));
    }
    #[cfg(not(CONFIG_LOG))]
    let _ = (level, module, module_len, text, text_len);
}

static DRIVER_API: DriverApi = DriverApi {
    print: api_print,
    irq_connect_shared: api_irq_connect_shared,
    irq_disconnect: api_irq_disconnect,
    irq_raise_soft: api_irq_raise_soft,
    irq_soft_line: irq::SOFT_LINE,
    alloc: api_alloc,
    free: api_free,
    service_register: api_service_register,
    service_unregister: api_service_unregister,
    panic: api_panic,
    log: api_log,
};
