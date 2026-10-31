#!/usr/bin/env python3
"""Breaks each protection on purpose, one at a time, and checks that a test then fails.

A test that passes proves little until it's been seen to fail. This has found real gaps: tests
that would pass with no-execute switched off, and cases nothing covered. It works on the source
tree in place and restores each file, so run it on a clean checkout.

    ci/mutation_test.py            # all of them, which takes a while
    ci/mutation_test.py mpu loader # those with either word in their name
    ci/mutation_test.py sync:      # the synchronization primitives

Exits non-zero if any mutation survives, or can no longer be applied or built.
"""

import subprocess
import sys

# Name, file, text to replace, what with, and the test that must then fail.
MUTATIONS = [
 ("pmp: data executable","drivers/src/memprot/pmp.rs","Access::ReadWrite => CFG_R | CFG_W,","Access::ReadWrite => CFG_R | CFG_W | CFG_X,","//tests/user:user_qemu_riscv64"),
 ("pmp: code writable","drivers/src/memprot/pmp.rs","Access::ReadExecute => CFG_R | CFG_X,","Access::ReadExecute => CFG_R | CFG_W | CFG_X,","//tests/user:user_qemu_riscv32"),
 ("domain: never switches","kernel/src/domain.rs","if table.active != Some(id.0) {","if table.active.is_none() {","//tests/user:user_qemu_riscv64"),
 ("domain: never switches, MPU","kernel/src/domain.rs","if table.active != Some(id.0) {","if table.active.is_none() {","//tests/user:user_qemu_cortex_m3"),
 ("domain: never switches, MMU","kernel/src/domain.rs","if table.active != Some(id.0) {","if table.active.is_none() {","//tests/user:user_qemu_x86_64"),
 ("syscall: buffers unchecked","kernel/src/syscall.rs","if domain::allows(&mut guard.token, domain, addr, len, write) {","if domain::allows(&mut guard.token, domain, addr, len, write) || true {","//tests/user:user_qemu_arm64"),
 ("syscall: write checked as read","kernel/src/ipc.rs","crate::syscall::check_buffer(message.reply as usize, message.reply_capacity, true)?;","crate::syscall::check_buffer(message.reply as usize, message.reply_capacity, false)?;","//tests/loader:loader_qemu_riscv64"),
 ("arm64: kernel data readable by user","drivers/src/memprot/arm64_mmu.rs","Attr::KernelData => normal | UXN | PXN,","Attr::KernelData => normal | AP_EL0 | UXN | PXN,","//tests/user:user_qemu_arm64"),
 ("arm64: user data executable","drivers/src/memprot/arm64_mmu.rs","Attr::UserData => normal | AP_EL0 | UXN | PXN,","Attr::UserData => normal | AP_EL0 | PXN,","//tests/user:user_qemu_arm64"),
 ("arm64: kernel code writable","drivers/src/memprot/arm64_mmu.rs","Attr::KernelCode => normal | AP_READ_ONLY | UXN,","Attr::KernelCode => normal | UXN,","//tests/memprot:writes_kernel_code_qemu_arm64"),
 ("arm64: kernel data executable","drivers/src/memprot/arm64_mmu.rs","Attr::KernelData => normal | UXN | PXN,","Attr::KernelData => normal | UXN,","//tests/memprot:runs_kernel_data_qemu_arm64"),
 ("arm64: kernel rodata writable","drivers/src/memprot/arm64_mmu.rs","Attr::KernelReadOnly => normal | AP_READ_ONLY | UXN | PXN,","Attr::KernelReadOnly => normal | UXN | PXN,","//tests/memprot:writes_kernel_rodata_qemu_arm64"),
 ("x86: kernel data readable by user","drivers/src/memprot/x86_64_paging.rs","Attr::KernelData => WRITABLE | NO_EXECUTE,","Attr::KernelData => USER | WRITABLE | NO_EXECUTE,","//tests/user:user_qemu_x86_64"),
 ("x86: user data executable","drivers/src/memprot/x86_64_paging.rs","Attr::UserData => USER | WRITABLE | NO_EXECUTE,","Attr::UserData => USER | WRITABLE,","//tests/user:user_qemu_x86_64"),
 ("x86: NX left off","drivers/src/memprot/x86_64_paging.rs","const EFER_NO_EXECUTE: u32 = 1 << 11;","const EFER_NO_EXECUTE: u32 = 0;","//tests/memprot:runs_kernel_data_qemu_x86_64"),
 ("x86: write protect left off","drivers/src/memprot/x86_64_paging.rs","const CR0_WRITE_PROTECT: u64 = 1 << 16;","const CR0_WRITE_PROTECT: u64 = 0;","//tests/memprot:writes_kernel_code_qemu_x86_64"),
 ("x86: kernel code writable","drivers/src/memprot/x86_64_paging.rs","Attr::KernelCode => 0,","Attr::KernelCode => WRITABLE,","//tests/memprot:writes_kernel_code_qemu_x86_64"),
 ("x86: user may do I/O","arch/x86_64/src/lib.rs","const USER_FLAGS: u64 = 1 << 9 | 1 << 1;","const USER_FLAGS: u64 = 3 << 12 | 1 << 9 | 1 << 1;","//tests/user:user_qemu_x86_64"),
 ("x86: every gate open to user","arch/x86_64/src/lib.rs","let gate = if vector == VECTOR_SYSCALL {","let gate = if vector != usize::MAX {","//tests/user:user_qemu_x86_64"),
 ("x86: same kernel stack for all threads","kernel/src/thread.rs","Cpu::set_kernel_stack(k.slots[next.index()].kernel_sp);","if k.last_tick == 0 { Cpu::set_kernel_stack(k.slots[next.index()].kernel_sp); }","//tests/user:user_qemu_x86_64"),
 ("mpu: data executable","drivers/src/memprot/armv7m_mpu.rs","Access::ReadWrite => (AP_ALL_READ_WRITE, RASR_XN),","Access::ReadWrite => (AP_ALL_READ_WRITE, 0),","//tests/user:user_qemu_cortex_m3"),
 ("mpu: code writable","drivers/src/memprot/armv7m_mpu.rs","Access::ReadExecute => (AP_ALL_READ_ONLY, 0),","Access::ReadExecute => (AP_ALL_READ_WRITE, 0),","//tests/user:user_qemu_cortex_m3"),
 ("mpu: stale regions left on","drivers/src/memprot/armv7m_mpu.rs","        while index < REGIONS {\n            disable_region(index);\n            index += 1;\n        }\n","","//tests/user:user_qemu_cortex_m3"),
 ("m3: syscall return stays privileged","arch/cortex_m/src/lib.rs","    orr r2, r2, #1\n    msr control, r2","    msr control, r2","//tests/user:user_qemu_cortex_m3"),
 ("m3: user may use kernel return","arch/cortex_m/src/lib.rs","    // Only the kernel may come back this way.\n    tst r2, #1\n    bne __fault_entry\n","","//tests/user:user_qemu_cortex_m3"),
 ("m3: preemption loses privilege state","arch/cortex_m/src/lib.rs","    msr psp, r1\n    msr control, r2\n    // PendSV has","    msr psp, r1\n    // PendSV has","//tests/user:user_qemu_cortex_m3"),
 ("m3: drop to user keeps privilege","arch/cortex_m/src/lib.rs",'"movs r3, #3",','"movs r3, #2",',"//tests/user:user_qemu_cortex_m3"),
 ("riscv: mret stays in machine mode","arch/riscv/src/lib.rs",'"li t0, 0x1800",\n                "csrc mstatus, t0",','"li t0, 0x1800",\n                "csrs mstatus, t0",',"//tests/user:user_qemu_riscv64"),
 ("riscv: ecall not stepped over","arch/riscv/src/lib.rs","    addi t0, t0, 4\n    SX t0, SLOT_MEPC(sp)","    SX t0, SLOT_MEPC(sp)","//tests/user:user_qemu_riscv64"),
 ("riscv: user gp kept in kernel","arch/riscv/src/lib.rs","    LX gp, SLOT_GP(sp)\n","","//tests/user:user_qemu_riscv32"),
 ("arm64: sp_el0 not restored","arch/arm64/src/lib.rs","    msr sp_el0, x0\n    ldp x0, x1, [sp, #176]","    ldp x0, x1, [sp, #176]","//tests/user:user_qemu_arm64"),
 ("fault: kernel dies with user","kernel/src/syscall.rs",'    thread::end_current(thread::ThreadEnd::Faulted { cause, address });','    panic!("user fault");',"//tests/user:user_qemu_riscv64"),
 ("loader: skips relocation","kernel/src/loader.rs","    elf::relocate(image, plan, bytes, memory.as_ptr() as usize as u64).map_err(LoadError::Image)?;\n","","//tests/loader:loader_qemu_arm64"),
 ("loader: skips relocation, static","kernel/src/loader.rs","    elf::relocate(image, plan, bytes, memory.as_ptr() as usize as u64).map_err(LoadError::Image)?;\n","","//tests/loader:loader_qemu_cortex_m3"),
 ("loader: module data executable","kernel/src/loader.rs","SegmentAccess::ReadWrite => Access::ReadWrite,","SegmentAccess::ReadWrite => Access::ReadExecute,","//tests/loader:loader_qemu_riscv64"),
 ("loader: leaks on unload","kernel/src/loader.rs","    // SAFETY: no thread or handler can reach this memory now.\n    unsafe { mem::free(module.memory) };\n","","//tests/loader:loader_native_sim"),
 ("loader: leaks stacks","kernel/src/loader.rs","                mem::free(runner.user_stack);\n","","//tests/loader:loader_qemu_riscv32"),
 ("loader: priority not capped","kernel/src/loader.rs",".clamp(hermes_config::MODULE_MIN_PRIORITY, hermes_config::NUM_PRIORITIES - 2)",".clamp(0, hermes_config::NUM_PRIORITIES - 2)","//tests/loader:loader_native_sim"),
 ("loader: driver left executable","kernel/src/loader.rs","if irq::any_handler_in(start, end) || ipc::any_function_in(start, end) {","if false {","//tests/loader:loader_qemu_riscv64"),
 ("loader: driver code not executable","kernel/src/loader.rs","Protection::set_kernel_executable(code_start, code_size, true)","Protection::set_kernel_executable(code_start, code_size, false)","//tests/loader:loader_qemu_x86_64"),
 ("ipc: caller left hanging when service dies","kernel/src/ipc.rs","            call.result = Some(Err(Error::ServiceGone));\n            kernel(guard).finish_waiter(ThreadId(caller as u16));","            call.result = Some(Err(Error::ServiceGone));","//tests/loader:loader_native_sim"),
 ("ipc: anyone can serve","kernel/src/ipc.rs","Some(service) if service.backend == Backend::Domain(domain) => {}","Some(_) => {}","//tests/loader:loader_qemu_riscv64"),
 ("ipc: oversize reply truncated silently","kernel/src/ipc.rs","let result = if len > call.message.reply_capacity || len > MAX_MESSAGE {","let result = if false {","//tests/loader:loader_qemu_riscv64"),
 ("irq: shared line's first client lost","kernel/kcore/src/irq.rs","let start = cursor.max(entry.first_slot as usize);","let start = cursor.max(entry.first_slot as usize + 1);","//tests/kernel/irq_shared:irq_shared_native_sim"),
 ("irq: storm never masks","kernel/src/irq.rs","        Intc::disable(line);\n        drop(guard);","        drop(guard);","//tests/kernel/irq_shared:irq_storm_qemu_riscv64"),
 ("irq: stops at first claim","kernel/src/irq.rs","        claimed |= handler.call();","        claimed |= handler.call();\n        if claimed { break; }","//tests/kernel/irq_shared:irq_shared_qemu_arm64"),
 ("m3: failed system call stays pending","arch/cortex_m/src/lib.rs","    bic r3, r3, #(1 << 15)\n    str r3, [r2]\n","","//tests/user:user_qemu_cortex_m3"),
 ("time: sleep overflows","kernel/src/time.rs","ms.saturating_mul(TICK_HZ).div_ceil(1000)","ms.wrapping_mul(TICK_HZ).div_ceil(1000)","//tests/user:user_qemu_arm64"),
 ("domain: lookups use up handles","kernel/src/domain.rs","if let Object::Endpoint(endpoint) = object\n","if let Object::Endpoint(endpoint) = object\n        && false\n","//tests/user:user_qemu_riscv64"),
 ("fat: stale free count left on FAT32","kernel/kcore/src/fs/fat.rs","        self.invalidate_fs_info()?;\n","","//tests/storage:sd_fat32_qemu_riscv64"),
 ("fat: second FAT not updated","kernel/kcore/src/fs/fat.rs","for copy in 1..u64::from(l.fat_count) {","for copy in 1..1 {","//tests/storage:sd_fat16_qemu_arm64"),
 ("fat: dot-dot wrong in new directories","kernel/kcore/src/fs/fat.rs","self.write_entry(sector, ENTRY_SIZE, &dot(DOT_DOT, parent_cluster))?;","self.write_entry(sector, ENTRY_SIZE, &dot(DOT_DOT, cluster))?;","//tests/storage:sd_format_qemu_x86_64"),
 ("fat: format writes wrong media byte","kernel/kcore/src/fs/fat.rs","boot[21] = 0xf8;","boot[21] = 0xf0;","//tests/storage:sd_format_qemu_arm64"),
 ("sd: high capacity cards addressed by byte","kernel/kcore/src/storage/sdmmc.rs","CardKind::SdStandard => sector * SECTOR_SIZE as u64,","CardKind::SdStandard | CardKind::SdHigh => sector * SECTOR_SIZE as u64,","//tests/storage:sd_fat32_qemu_riscv64"),
 ("sd: old cards addressed by sector","kernel/kcore/src/storage/sdmmc.rs","CardKind::SdStandard => sector * SECTOR_SIZE as u64,","CardKind::SdStandard => sector,","//tests/storage:sd_fat16_qemu_riscv64"),
 ("sdhci: long responses not shifted","drivers/src/storage/sdhci.rs","raw[0] << 8,\n                raw[1] << 8 | raw[0] >> 24,","raw[0],\n                raw[1],","//tests/storage:sd_fat32_qemu_x86_64"),
 ("pci: memory decoding left off","drivers/src/storage/pci.rs","write(self.config + COMMAND, command | u32::from(COMMAND_MEMORY));","let _ = command;","//tests/storage:sd_fat16_qemu_riscv64"),
 ("cfi: no return to read mode","drivers/src/storage/cfi_flash.rs","                write_word(offset, READ_ARRAY);\n                return result;","                return result;","//tests/storage:pflash_qemu_riscv64"),
 ("cfi: erase never confirmed","drivers/src/storage/cfi_flash.rs","            write_word(at, CONFIRM);\n","","//tests/storage:pflash_qemu_arm64"),
 ("flash disk: no erase before rewrite","kernel/kcore/src/storage/flash_disk.rs","        self.flash.erase(offset, self.erase_size)?;\n","","//tests/storage:storage_native_sim"),
 ("flash disk: dirty blocks dropped on eviction","kernel/kcore/src/storage/flash_disk.rs","                self.write_back(way)?;\n                // If reading fails","                // If reading fails","//kernel/kcore:kcore_test"),
 ("fs: open files can be removed","kernel/src/fs.rs","        if is_open(mount, rest)? {\n            return Err(FsError::Busy);\n        }\n        mount.volume.remove_file(rest)","        mount.volume.remove_file(rest)","//tests/storage:storage_qemu_cortex_m3"),
 ("fs: no lock across threads","kernel/src/fs.rs","    LOCK.lock(Timeout::Forever).expect(\"waiting forever can't fail\");\n","","//tests/storage:storage_qemu_arm64"),
 ("heap: free doesn't merge","kernel/kcore/src/heap.rs","        let right = at + units;\n        if !in_use(memory, right) {","        let right = at + units;\n        if false {","//kernel/kcore:kcore_test"),
 ("pagetable: clone writes through","kernel/kcore/src/pagetable.rs","if self.owners[child] == owner {","if true {","//kernel/kcore:kcore_test"),
 ("elf: W+X accepted","kernel/kcore/src/elf.rs","if flags & PF_W != 0 && flags & PF_X != 0 {","if false {","//kernel/kcore:kcore_test"),
 ("elf: reloc target unchecked","kernel/kcore/src/elf.rs","let slot = memory.get_mut(at..end).ok_or(ElfError::OutOfBounds)?;","let slot = &mut memory[at..end];","//kernel/kcore:kcore_test"),
 ("sync: spinlock leaves interrupts on","kernel/src/sync/spin.rs",'let key = Cpu::irq_lock();\n        while self','let key = Cpu::irq_lock();\n        Cpu::irq_unlock(key);\n        while self',"//tests/kernel/sync_primitives:sync_primitives_qemu_riscv64"),
 ("sync: spinlock doesn't exclude","kernel/src/sync/spin.rs",".compare_exchange_weak(false, true, Ordering::Acquire, Ordering::Relaxed)",".compare_exchange_weak(self.locked.load(Ordering::Relaxed), true, Ordering::Acquire, Ordering::Relaxed)","//tests/kernel/sync_primitives:spin_relock_qemu_cortex_m3"),
 ("sync: spinlock turns interrupts on when released","kernel/src/sync/spin.rs",'        Cpu::irq_unlock(self.key);\n    }\n}\n\n/// Blocking','        let _ = self.key;\n        Cpu::irq_enable();\n    }\n}\n\n/// Blocking',"//tests/kernel/sync_primitives:sync_primitives_qemu_arm64"),
 ("sync: spinlock relock goes unnoticed","kernel/src/sync/spin.rs","self.holder.load(Ordering::Relaxed) != holder_tag(),","true,","//tests/kernel/sync_primitives:spin_relock_qemu_arm64"),
 ("sync: blocking under a spinlock goes unnoticed","kernel/src/sync/spin.rs",'assert!(HELD.load(Ordering::Relaxed) == 0, "blocking','assert!(true, "blocking',"//tests/kernel/sync_primitives:spin_block_qemu_x86_64"),
 ("sync: spinlocks released in any order","kernel/src/sync/spin.rs","assert!(held == self.depth,","assert!(true || held == self.depth,","//tests/kernel/sync_primitives:spin_order_qemu_riscv32"),
 ("sync: inheritance stops after one step","kernel/kcore/src/sync/pi.rs",'        thread = next;\n','        let _ = next;\n        return;\n',"//tests/kernel/sync_primitives:sync_primitives_qemu_arm64"),
 ("sync: inheritance stops after one step, kcore","kernel/kcore/src/sync/pi.rs",'        thread = next;\n','        let _ = next;\n        return;\n',"//kernel/kcore:kcore_test"),
 ("sync: inheritance looks at one held mutex","kernel/kcore/src/sync/pi.rs",'        held = graph.next_held(lock);\n','        held = None;\n',"//tests/kernel/sync_primitives:sync_primitives_qemu_riscv64"),
 ("sync: a thread that inherits keeps its place","kernel/src/thread.rs",'            State::Blocked => {\n                if let Some(WaitOn(list)) = slot.wait_on {','            State::Blocked => {\n                if let (Some(WaitOn(list)), true) = (slot.wait_on, false) {',"//tests/kernel/sync_primitives:sync_primitives_native_sim"),
 ("sync: a waiter that gives up leaves its boost","kernel/src/thread.rs",'            if let Some(mutex) = kernel(&mut guard).expire_thread(ThreadId(timeout.0)) {\n                crate::sync::mutex_waiter_left(&mut guard, mutex);\n            }',"            kernel(&mut guard).expire_thread(ThreadId(timeout.0));","//tests/kernel/sync_primitives:sync_primitives_qemu_x86_64"),
 ("sync: releasing a mutex keeps the boost","kernel/src/sync.rs",'            pi::propagate(&mut Graph(guard), me);\n        }\n\n        /// Lets go','        }\n\n        /// Lets go',"//tests/kernel/sync_primitives:sync_primitives_native_sim"),
 ("sync: a new owner doesn't get the held list","kernel/src/sync.rs",'            k.set_held_mutex(thread, Some(self));\n',"","//tests/kernel/sync_primitives:sync_primitives_qemu_riscv32"),
 ("sync: Locked gives out a second guard","kernel/src/sync.rs",'                return Err(MutexError::Recursive);\n            }\n            self.lock_unowned','                self.inner.get(&mut guard.token).depth += 1;\n                return Ok(());\n            }\n            self.lock_unowned',"//tests/kernel/sync_primitives:sync_primitives_qemu_arm64"),
 ("sync: futex waits whatever the word holds","kernel/src/sync/futex.rs","if value != expected {","if false && value != expected {","//tests/kernel/sync_primitives:sync_primitives_qemu_riscv32"),
 ("sync: futex word not checked at all","kernel/src/sync/futex.rs","&& domain::allows(&mut guard.token, domain, addr, size_of::<AtomicU32>(), true)","","//tests/user_sync:user_sync_qemu_riscv64"),
 ("sync: futex word checked as read-only","kernel/src/sync/futex.rs","size_of::<AtomicU32>(), true)","size_of::<AtomicU32>(), false)","//tests/user_sync:user_sync_qemu_x86_64"),
 ("sync: futex word's alignment not checked","kernel/src/sync/futex.rs",'if addr.is_multiple_of(align_of::<AtomicU32>())\n            && domain',"if domain","//tests/user_sync:user_sync_qemu_arm64"),
 ("sync: futex expected value cut down","kernel/src/sync/futex.rs","let expected = u32::try_from(expected).map_err(|_| Error::Invalid)?;","let expected = expected as u32;","//tests/user_sync:user_sync_native_sim"),
 ("sync: futex queue reused while in use","kernel/kcore/src/sync/futex.rs","self.keys[*queue].is_none() || is_empty(*queue)","self.keys[*queue].is_none() || is_empty(*queue) || *queue == 0","//tests/kernel/sync_primitives:sync_primitives_qemu_cortex_m3"),
 ("sync: futex queue reused while in use, kcore","kernel/kcore/src/sync/futex.rs","self.keys[*queue].is_none() || is_empty(*queue)","self.keys[*queue].is_none() || is_empty(*queue) || *queue == 0","//kernel/kcore:kcore_test"),
 ("sync: futex waiters get two queues","kernel/kcore/src/sync/futex.rs",'        if let Some(queue) = self.queue_of(key) {\n            return Some(queue);\n        }\n',"","//tests/kernel/sync_primitives:sync_primitives_qemu_x86_64"),
 ("sync: futex wake wakes everyone","kernel/src/sync/futex.rs","while woken < count {","while woken < usize::MAX {","//tests/kernel/sync_primitives:sync_primitives_native_sim"),
 ("sync: wake for a killed thread is lost","kernel/src/thread.rs",'    crate::sync::futex_thread_killed(&mut guard, id);\n',"","//tests/user_sync:user_sync_qemu_riscv64"),
 ("sync: wake for a killed thread is lost, sim","kernel/src/thread.rs",'    crate::sync::futex_thread_killed(&mut guard, id);\n',"","//tests/user_sync:user_sync_native_sim"),
 ("sync: used wake passed on by a later kill","kernel/src/sync/futex.rs",'        TABLE.get(&mut guard.token).clear_woken(me.index());\n','        let _ = me;\n',"//tests/user_sync:user_sync_qemu_cortex_m3"),
 ("sync: killed waiter left on its queue","kernel/src/thread.rs",'                // SAFETY: as in `expire_thread`.\n                let list = unsafe { &mut *list.cast_mut() };\n                list.0.remove(&mut k.wait_links, id);\n            }\n        }\n        State::Ready => {}','                let _ = list;\n            }\n        }\n        State::Ready => {}',"//tests/user_sync:user_sync_qemu_arm64"),
 ("sync: barrier opens early","kernel/kcore/src/sync/barrier.rs","if self.arrived == self.parties {","if self.arrived + 1 >= self.parties {","//tests/kernel/sync_primitives:sync_primitives_native_sim"),
 ("sync: barrier timeout not uncounted","kernel/kcore/src/sync/barrier.rs",'            self.arrived -= 1;\n',"","//tests/kernel/sync_primitives:sync_primitives_qemu_riscv64"),
 ("sync: barrier timeout that lost the race","kernel/kcore/src/sync/barrier.rs","if round == self.round {","if true {","//tests/kernel/sync_primitives:sync_primitives_qemu_x86_64"),
 ("sync: event all treated as any","kernel/kcore/src/sync/event.rs","Mode::All => seen == self.mask && self.mask != 0,","Mode::All => seen != 0,","//tests/kernel/sync_primitives:sync_primitives_qemu_arm64"),
 ("sync: event consume ignored","kernel/kcore/src/sync/event.rs","if wanted.consume {","if false {","//tests/kernel/sync_primitives:sync_primitives_native_sim"),
 ("sync: event post reaches only the first waiter","kernel/src/sync/event.rs",'            cursor = k.next_waiter(id);\n','            cursor = None;\n',"//tests/kernel/sync_primitives:sync_primitives_qemu_riscv32"),
 ("sync: event post wakes nobody","kernel/src/sync/event.rs",'self.state.get(&mut guard.token).post(bits);\n        self.deliver(&mut guard);',"self.state.get(&mut guard.token).post(bits);","//tests/kernel/sync_primitives:sync_primitives_qemu_cortex_m3"),
 ("sync: event wait result isn't what it saw","kernel/src/sync/event.rs","k.set_wait_data(id, WaitData { a: seen, ..data });","k.set_wait_data(id, WaitData { a: data.a, ..data });","//tests/kernel/sync_primitives:sync_primitives_native_sim"),
 ("sync: event bits cut down","kernel/src/syscall.rs","u32::try_from(bits).map_err(|_| Error::Invalid)","Ok(bits as u32)","//tests/user_sync:user_sync_qemu_riscv64"),
 ("sync: event wait consumes what it can't report","kernel/src/syscall.rs",'    write_struct(addr, request)?;\n    let wanted',"    let wanted","//tests/user_sync:user_sync_qemu_x86_64"),
 ("sync: event flags not validated","kernel/kcore/src/sync/event.rs","if flags & !(event_flags::ALL | event_flags::CONSUME) != 0 {","if false {","//tests/user_sync:user_sync_native_sim"),
 ("sync: event handle from any domain","kernel/src/domain.rs",'    TABLE.get(token).domains[id.0 as usize]\n        .objects\n        .get(handle)','    let _ = id;\n    TABLE.get(token).domains[0]\n        .objects\n        .get(handle)',"//tests/user_sync:user_sync_qemu_arm64"),
 ("sync: condvar keeps the mutex while it waits","kernel/src/sync/condvar.rs",'        mutex.release_all_for_wait(&mut guard)?;\n',"","//tests/kernel/sync_primitives:sync_primitives_native_sim"),
 ("sync: condvar doesn't take the mutex back","kernel/src/sync/condvar.rs",'        mutex.lock(Timeout::Forever).expect("waiting forever can\'t fail");\n',"","//tests/kernel/sync_primitives:sync_primitives_qemu_riscv64"),
 ("sync: condvar notify_all wakes one","kernel/src/sync/condvar.rs","wake_all(unsafe { &mut *waiters }) > 0","wake_one(unsafe { &mut *waiters }).is_some()","//tests/kernel/sync_primitives:sync_primitives_qemu_cortex_m3"),
 ("sync: condvar held recursively lets go anyway","kernel/src/sync.rs",'            if inner.depth > 1 {\n                return Err(MutexError::Recursive);\n            }\n',"","//tests/kernel/sync_primitives:sync_primitives_qemu_arm64"),
 ("sync: message queue takes newest first","kernel/src/sync/msgq.rs","let message = if LIFO { ring.pop_back() } else { ring.pop() }?;","let message = ring.pop_back()?;","//tests/kernel/sync_primitives:sync_primitives_qemu_riscv32"),
 ("sync: stack takes oldest first","kernel/src/sync/msgq.rs","let message = if LIFO { ring.pop_back() } else { ring.pop() }?;","let message = ring.pop()?;","//tests/kernel/sync_primitives:sync_primitives_native_sim"),
 ("sync: waiting writer's message dropped","kernel/src/sync/msgq.rs","let pushed = self.ring.get(&mut guard.token).push(MaybeUninit::new(message));","let pushed: Result<(), T> = { let _ = message; Ok(()) };","//tests/kernel/sync_primitives:sync_primitives_qemu_arm64"),
 ("sync: waiting writer not admitted","kernel/src/sync/msgq.rs",'        self.admit_writers(guard);\n        // SAFETY: only a `T`',"        // SAFETY: only a `T`","//tests/kernel/sync_primitives:sync_primitives_qemu_x86_64"),
 ("sync: waiting reader handed nothing","kernel/src/sync/msgq.rs","unsafe { (k.wait_data(reader).ptr as *mut T).write(message) };","let _ = message;","//tests/kernel/sync_primitives:sync_primitives_qemu_riscv64"),
 ("sync: message size not checked","kernel/src/syscall.rs","Some(Object::MsgQueue(queue)) if queue.message_size() == len => Ok(queue),","Some(Object::MsgQueue(queue)) => Ok(queue),","//tests/user_sync:user_sync_native_sim"),
 ("sync: message sent from unchecked memory","kernel/src/sync/msgq.rs",'crate::syscall::check_buffer(addr, size_of::<T>(), false)?;\n',"","//tests/user_sync:user_sync_qemu_riscv32"),
 ("sync: message received loses it to a bad buffer","kernel/src/sync/msgq.rs",'            crate::syscall::check_buffer(addr, size_of::<T>(), true)?;\n            let message',"            let message","//tests/user_sync:user_sync_qemu_cortex_m3"),
 ("sync: rwlock writer doesn't wait for readers","kernel/kcore/src/sync/rwlock.rs",'if self.writer || self.readers > 0 {\n            return false;','if self.writer {\n            return false;',"//tests/kernel/sync_primitives:sync_primitives_native_sim"),
 ("sync: rwlock readers pass a waiting writer","kernel/kcore/src/sync/rwlock.rs","if self.writer || writers_waiting {","if self.writer {","//tests/kernel/sync_primitives:sync_primitives_qemu_arm64"),
 ("sync: rwlock readers stuck behind a writer that left","kernel/kcore/src/sync/rwlock.rs","if readers_waiting && !writers_waiting && !self.writer {","if false {","//tests/kernel/sync_primitives:sync_primitives_qemu_riscv64"),
 ("sync: rwlock prefers readers","kernel/kcore/src/sync/rwlock.rs",'} else if writers_waiting {\n            Handoff::Writer\n        } else if readers_waiting {\n            Handoff::Readers','} else if readers_waiting {\n            Handoff::Readers\n        } else if writers_waiting {\n            Handoff::Writer',"//tests/kernel/sync_primitives:sync_primitives_qemu_x86_64"),
 ("sync: pipe reader never wakes writers","kernel/src/sync/pipe.rs",'        if count > 0 {\n            self.wake_writers(guard);\n        }\n',"","//tests/kernel/sync_primitives:sync_primitives_qemu_riscv32"),
 ("sync: pipe writer never wakes readers","kernel/src/sync/pipe.rs",'        if count > 0 {\n            self.wake_readers(guard);\n        }\n',"","//tests/kernel/sync_primitives:sync_primitives_qemu_cortex_m3"),
 ("sync: pipe partial write reported as failure","kernel/src/sync/pipe.rs","(0, Err(error)) if !data.is_empty() => Err(error),","(_, Err(error)) => Err(error),","//tests/kernel/sync_primitives:sync_primitives_native_sim"),
 ("sync: slab freed block not handed to waiter","kernel/src/sync/slab.rs","if let Some(waiter) = k.first_waiter(unsafe { &*waiters }) {","if let (Some(waiter), true) = (k.first_waiter(unsafe { &*waiters }), false) {","//tests/kernel/sync_primitives:sync_primitives_qemu_arm64"),
 ("sync: slab value not dropped","kernel/src/sync/slab.rs",'        unsafe { self.slab.block(self.index).drop_in_place() };\n',"","//tests/kernel/sync_primitives:sync_primitives_native_sim"),
 ("sync: slab block handed out twice","kernel/kcore/src/sync/pool.rs",'        self.top -= 1;\n        let index = self.free[self.top] as usize;',"        let index = self.free[self.top - 1] as usize;","//tests/kernel/sync_primitives:sync_primitives_qemu_riscv64"),
 ("sync: slab double free allowed","kernel/kcore/src/sync/pool.rs",'assert!(self.in_use[index], "freed a block that isn\'t allocated");',"","//kernel/kcore:kcore_test"),
 ("sync: timer fires once though periodic","kernel/src/sync/timer.rs","if inner.period > 0 {","if false {","//tests/kernel/sync_primitives:sync_primitives_qemu_riscv32"),
 ("sync: stopped timer still fires","kernel/src/sync/timer.rs",'            thread::kernel(&mut guard).cancel_timer(slot as usize);\n','            let _ = slot;\n',"//tests/kernel/sync_primitives:sync_primitives_qemu_arm64"),
 ("sync: timer delay ignored","kernel/src/sync/timer.rs","now.saturating_add(time::millis_to_ticks(delay_ms).max(1))","now.saturating_add(1)","//tests/kernel/sync_primitives:sync_primitives_native_sim"),
 ("sync: timer waiter not woken","kernel/src/sync/timer.rs",'    if waiting {\n','    if false {\n',"//tests/kernel/sync_primitives:sync_primitives_qemu_x86_64"),
 ("sync: timer table overrun not refused","kernel/src/sync/timer.rs",".ok_or(TimerError::NoSlots)?",".unwrap_or(0)","//tests/kernel/sync_primitives:timer_limit_qemu_cortex_m3"),
 ("sync: polled wait times out at once","kernel/src/sync.rs","Timeout::Ticks(ticks) => Some(crate::time::now().saturating_add(ticks)),","Timeout::Ticks(ticks) => Some(crate::time::now().saturating_add(ticks & 0)),","//tests/kernel/sync_single:sync_single_qemu_riscv64"),
 ("sync: single-threaded event never looks again","kernel/src/sync/event.rs","crate::sync::poll(timeout, |guard| self.state.get(&mut guard.token).take(&wanted))",'let mut first = true;\n        crate::sync::poll(timeout, |guard| if core::mem::take(&mut first) { self.state.get(&mut guard.token).take(&wanted) } else { None })',"//tests/kernel/sync_single:sync_single_qemu_arm64"),
 ("sync: user mutex always calls the kernel","kernel/user/src/lib.rs","if self.mutex.word.swap(UNLOCKED, Ordering::Release) == CONTENDED {",'self.mutex.word.store(UNLOCKED, Ordering::Release);\n        if true {',"//tests/user_sync:user_sync_qemu_riscv64"),
 ("sync: user mutex never wakes a waiter","kernel/user/src/lib.rs",'            let _ = futex_wake(&self.mutex.word, 1);\n',"","//tests/user_sync:user_sync_qemu_x86_64"),
 ("sync: user mutex doesn't exclude","kernel/user/src/lib.rs","while self.word.swap(CONTENDED, Ordering::Acquire) != UNLOCKED {","while false && self.word.swap(CONTENDED, Ordering::Acquire) != UNLOCKED {","//tests/user_sync:user_sync_qemu_cortex_m3"),
 ("sync: user mutex doesn't say it's contended","kernel/user/src/lib.rs","while self.word.swap(CONTENDED, Ordering::Acquire) != UNLOCKED {","while self.word.swap(LOCKED, Ordering::Acquire) != UNLOCKED {","//tests/user_sync:user_sync_native_sim"),
 ("log queue: drops not counted","kernel/kcore/src/log/queue.rs","            self.totals.dropped += 1;\n            return false;\n        }\n        if report_len","            return false;\n        }\n        if report_len","//kernel/kcore:kcore_test"),
 ("log queue: a report repeats forever","kernel/kcore/src/log/queue.rs","            self.append(&report[..report_len]);\n            self.unreported = 0;","            self.append(&report[..report_len]);","//kernel/kcore:kcore_test"),
 ("log queue: wraps wrongly","kernel/kcore/src/log/queue.rs","            at = (at + 1) % N;","            at = (at + 1).min(N - 1);","//kernel/kcore:kcore_test"),
 ("log queue: overfills by a byte","kernel/kcore/src/log/queue.rs","needed > self.room()","needed > self.room() + 1","//kernel/kcore:kcore_test"),
 ("log queue: overfills on the board","kernel/kcore/src/log/queue.rs","needed > self.room()","needed > self.room() + 20","//tests/logging:logging_qemu_riscv64"),
 ("log filter: one level too strict","kernel/kcore/src/log/filter.rs","    level as u8 <= current\n","    (level as u8) < current\n","//kernel/kcore:kcore_test"),
 ("log rate: credit without limit","kernel/kcore/src/log/rate.rs","                .saturating_add(elapsed.saturating_mul(rate as u64))\n                .min(limit);","                .saturating_add(elapsed.saturating_mul(rate as u64));","//kernel/kcore:kcore_test"),
 ("log rate: never refills","kernel/kcore/src/log/rate.rs","elapsed.saturating_mul(rate as u64)","0","//kernel/kcore:kcore_test"),
 ("log record: oversize number accepted","kernel/kcore/src/log/record.rs","if i == 9 && bits > 1 {","if false {","//kernel/kcore:kcore_test"),
 ("log record: length unchecked","kernel/kcore/src/log/record.rs","        if len > self.bytes.len() {\n            return Err(DecodeError::Short);\n        }\n","","//kernel/kcore:kcore_test"),
 ("log record: signed width lost","kernel/kcore/src/log/record.rs","TAG_I8 => Arg::I8(reader.signed(i8::MIN as i64, i8::MAX as i64)? as i8),","TAG_I8 => Arg::I8(reader.signed(i64::MIN, i64::MAX)? as i8),","//kernel/kcore:kcore_test"),
 ("log record: text cut mid character","kernel/kcore/src/log/record.rs","    while !text.is_char_boundary(end) {\n        end -= 1;\n    }\n","","//kernel/kcore:kcore_test"),
 ("log frame: checksum ignored","kernel/kcore/src/log/frame.rs","if crc16(&out[..len]) != expected {","if false {","//kernel/kcore:kcore_test"),
 ("log format: names let through","kernel/kcore/src/log/format.rs","    if bytes[i] != b':' {\n        return Err(\"binary logging takes arguments in order: no {0} or {name}\");\n    }\n","","//kernel/kcore:kcore_test"),
 ("log sanitize: control characters kept","kernel/kcore/src/log/record.rs","if *byte < 0x20 || *byte == 0x7f {","if false {","//kernel/kcore:kcore_test"),
 ("log sanitize: seen from the host","kernel/kcore/src/log/record.rs","if *byte < 0x20 || *byte == 0x7f {","if false {","//tests/logging:roundtrip_binary_qemu_arm64"),
 ("log: panic doesn't flush","kernel/src/lib.rs","    log::on_panic();\n","","//tests/logging:panic_flush_string_qemu_riscv32"),
 ("log: panic doesn't flush, binary","kernel/src/lib.rs","    log::on_panic();\n","","//tests/logging:panic_flush_binary_qemu_arm64"),
 ("log: disabled calls compiled in","kernel/src/log/mod.rs","    filter::compiled_in(level, MAX_LEVEL, ceiling)\n","    let _ = (level, ceiling);\n    true\n","//tests/logging:compile_level_qemu_cortex_m3"),
 ("log: disabled calls in the image","kernel/src/log/mod.rs","    filter::compiled_in(level, MAX_LEVEL, ceiling)\n","    let _ = (level, ceiling);\n    true\n","//tests/logging:image_checks"),
 ("log: runtime filter off","kernel/src/log/mod.rs","        filter::passes(level, self.current.load(Ordering::Relaxed))\n","        let _ = level;\n        true\n","//tests/logging:logging_native_sim"),
 ("log: runtime filter off, binary","kernel/src/log/mod.rs","        filter::passes(level, self.current.load(Ordering::Relaxed))\n","        let _ = level;\n        true\n","//tests/logging:roundtrip_binary_qemu_x86_64"),
 ("log: raised past its ceiling","kernel/src/log/mod.rs","let level = filter::clamp(level, self.ceiling);","","//tests/logging:logging_qemu_arm64"),
 ("log: order lost by two drainers","kernel/src/log/mod.rs","        if DRAINING.load(Ordering::Relaxed) {\n            return 0;\n        }\n","","//tests/logging:logging_qemu_riscv64"),
 ("log: flush doesn't wait for a drainer","kernel/src/log/mod.rs","QUEUE.get(&mut guard.token).is_empty() && !DRAINING.load(Ordering::Relaxed)","QUEUE.get(&mut guard.token).is_empty()","//tests/logging:logging_qemu_arm64"),
 ("log: thread never woken","kernel/src/log/mod.rs","        let _ = kernel(guard).wake_one(unsafe { &mut *list });\n","        let _ = (guard, list);\n","//tests/logging:logging_qemu_x86_64"),
 ("log: thread never started","kernel/src/log/mod.rs","    thread::start();\n","    let _ = thread::start as fn();\n","//tests/logging:logging_native_sim"),
 ("log: interrupts not marked","kernel/src/log/mod.rs","    let from_isr = crate::irq::in_isr();","    let from_isr = false;","//tests/logging:logging_qemu_cortex_m3"),
 ("log: records dropped in immediate mode","kernel/src/log/mod.rs","    ACCEPTED.fetch_add(1, Ordering::Relaxed);\n    backend::write_masked(record);","    ACCEPTED.fetch_add(1, Ordering::Relaxed);","//tests/logging:immediate_qemu_riscv64"),
 ("log: flooding isn't limited","kernel/src/log/user.rs","if !within_rate(crate::time::now()) {","if false {","//tests/logging:user_qemu_riscv64"),
 ("log: one allowance for all domains","kernel/src/log/user.rs","let bucket = &mut BUCKETS.get(&mut guard.token)[domain.0 as usize];","let _ = domain;\n    let bucket = &mut BUCKETS.get(&mut guard.token)[0];","//tests/logging:user_qemu_arm64"),
 ("log: new domain inherits a flood","kernel/src/log/user.rs","    BUCKETS.get(token)[domain.0 as usize] = TokenBucket::new();\n","    let _ = (token, domain);\n","//tests/logging:user_native_sim"),
 ("log: user text unchecked","kernel/src/log/user.rs","    check_buffer(call.text as usize, call.text_len, false)?;\n","","//tests/logging:user_qemu_riscv32"),
 ("log: user module name unchecked","kernel/src/log/user.rs","    check_buffer(call.module as usize, call.module_len, false)?;\n","","//tests/logging:user_qemu_arm64"),
 ("log: user level unchecked","kernel/src/log/user.rs","Level::from_raw(call.level).ok_or(Error::Invalid)?","Level::from_raw(call.level).unwrap_or(Level::Info)","//tests/logging:user_native_sim"),
 ("log: user name length unchecked","kernel/src/log/user.rs","if call.module_len == 0 || call.module_len > LOG_MODULE_NAME_LEN {","if false {","//tests/logging:user_qemu_x86_64"),
 ("log: user filter ignored","kernel/src/log/user.rs","    compiled_in(level, __HERMES_LOG_CEILING) && __HERMES_LOG_MODULE.passes(level)\n","    compiled_in(level, __HERMES_LOG_CEILING)\n","//tests/logging:user_qemu_cortex_m3"),
 ("log: format strings loaded with the image","arch/linker_common.ld","hermes_log_dict 0 (INFO) :","hermes_log_dict :","//tests/logging:image_checks"),
 ("log: file overwritten, not appended","kernel/src/log/file.rs","                append: true,\n","","//tests/logging:file_qemu_riscv64"),
 ("log: file errors unnoticed","kernel/src/log/file.rs","                LOST.fetch_add(1, Ordering::Relaxed);\n                // The volume may have gone.","                // The volume may have gone.","//tests/logging:file_native_sim"),
 ("log_decode: damaged frames believed","tools/log_decode/log_decode.py","if binascii.crc_hqx(data, 0) != int(match[3], 16):","if False:","//tools/log_decode:log_decode_test"),
 ("log_decode: negative hex wrong","tools/log_decode/log_decode.py","format(value & ((1 << bits) - 1) if value < 0 else value,","format(abs(value),","//tests/logging:roundtrip_binary_qemu_riscv64"),
 ("log_decode: zero padding ignores the sign","tools/log_decode/log_decode.py","missing = max(0, width - len(sign) - len(prefix) - len(digits))","missing = max(0, width - len(digits))","//tests/logging:roundtrip_binary_native_sim"),
 ("log_decode: wrong level on a line","tools/log_decode/log_decode.py","LEVELS = {1: \"err\", 2: \"wrn\", 3: \"inf\", 4: \"dbg\"}","LEVELS = {1: \"wrn\", 2: \"err\", 3: \"inf\", 4: \"dbg\"}","//tests/logging:roundtrip_binary_qemu_cortex_m3"),
 ("log_decode: colliding sites accepted","tools/log_decode/log_decode.py","if sites.setdefault(site.site_id, site) != site:","if False:","//tools/log_decode:log_decode_test"),
 ("log_decode: quoted frames decoded","tools/log_decode/log_decode.py","        if TEXT_LINE_RE.match(line):\n            result.lines.append(_normalise_text_line(line, show_time, show_thread))\n            continue\n","","//tools/log_decode:log_decode_test"),
 ("log harness: log not compared","tools/qemu_runner/qemu_runner.py","    log_problems = check_logs(args, output)\n","    log_problems = []\n","//tests/logging:log_mismatch_qemu_riscv64"),
 ("log harness: telemetry not compared","tools/qemu_runner/qemu_runner.py","        if missing:\n","        if False:\n","//tools/qemu_runner:qemu_runner_test"),
 ("telemetry: interrupts uncounted","kernel/src/irq.rs","        crate::telemetry::on_irq(line);\n","        let _ = line;\n","//tests/telemetry:telemetry_qemu_arm64"),
 ("telemetry: interrupts uncounted without threads","kernel/src/irq.rs","        crate::telemetry::on_irq(line);\n","        let _ = line;\n","//tests/telemetry:single_qemu_riscv32"),
 ("telemetry: context switches uncounted","kernel/src/telemetry.rs","        SWITCHES.fetch_add(1, Ordering::Relaxed);\n","","//tests/telemetry:telemetry_qemu_riscv64"),
 ("telemetry: CPU time to the wrong thread","kernel/src/telemetry.rs","CPU_TICKS[from.index()].fetch_add","CPU_TICKS[to.index()].fetch_add","//tests/telemetry:telemetry_qemu_cortex_m3"),
 ("telemetry: service not offered","kernel/src/telemetry.rs","    service::register();\n","","//tests/telemetry:telemetry_native_sim"),
 ("telemetry: a page loses its last entry","kernel/src/telemetry.rs","next = at.min(END as usize - 1) as u16;","next = (at + 1).min(END as usize - 1) as u16;","//tests/telemetry:telemetry_qemu_x86_64"),
 ("telemetry: reply beyond the caller's buffer","kernel/src/telemetry.rs","let room = reply_capacity.min(MAX_REPLY);","let room = { let _ = reply_capacity; MAX_REPLY };","//tests/telemetry:telemetry_qemu_riscv64"),
 ("telemetry: long request not refused","kernel/src/telemetry.rs","        if request_len > MAX_REQUEST {\n            return Error::Invalid.to_wire();\n        }\n","","//tests/telemetry:telemetry_qemu_arm64"),
 ("telemetry: snapshots don't repeat","kernel/src/telemetry.rs","        if period != 0 {\n            WORK.schedule(u64::from(period));\n        }\n    }\n\n    /// Logs every","    }\n\n    /// Logs every","//tests/telemetry:telemetry_qemu_riscv32"),
 ("telemetry: snapshots can't be stopped","kernel/src/telemetry.rs","        PERIOD_MS.store(ms, Ordering::Relaxed);\n        if ms != 0 {\n            WORK.schedule(u64::from(ms));\n        } else {\n            WORK.cancel();\n        }\n","        if ms != 0 {\n            PERIOD_MS.store(ms, Ordering::Relaxed);\n            WORK.schedule(u64::from(ms));\n        }\n","//tests/telemetry:telemetry_native_sim"),
 ("telemetry: statistics not added up","kernel/src/stats.rs","self.0.fetch_add(amount, Ordering::Relaxed);","self.0.store(amount, Ordering::Relaxed);","//tests/telemetry:telemetry_qemu_arm64"),
 ("telemetry: wrong dropped count","kernel/src/telemetry.rs","\"kernel.log_dropped\", || crate::log::stats().dropped","\"kernel.log_dropped\", || crate::log::stats().accepted","//tests/telemetry:telemetry_qemu_riscv32"),
 ("telemetry wire: entry length unchecked","kernel/kcore/src/telemetry.rs","        if rest.len() < len + 8 {\n            return Err(WireError::Short);\n        }\n","","//kernel/kcore:kcore_test"),
 ("telemetry wire: page overruns its buffer","kernel/kcore/src/telemetry.rs","        if needed > self.buffer.len() - self.len {\n            return false;\n        }\n","","//kernel/kcore:kcore_test"),
]

def main():
    wanted = sys.argv[1:]
    survivors, errors = [], []
    for name, path, old, new, target in MUTATIONS:
        if wanted and not any(word in name for word in wanted):
            continue
        with open(path) as f:
            source = f.read()
        if old not in source:
            errors.append(name + ": the text to replace has changed")
            print("?? ", name, flush=True)
            continue
        with open(path, "w") as f:
            f.write(source.replace(old, new, 1))
        try:
            result = subprocess.run(
                ["bazel", "test", target, "--test_output=summary", "--cache_test_results=no", "--color=no"],
                capture_output=True,
                text=True,
                errors="replace",
                timeout=420,
            )
            output = result.stdout + result.stderr
            if "FAILED TO BUILD" in output:
                errors.append(name + ": didn't build")
                print("BLD", name, flush=True)
            elif result.returncode == 0:
                survivors.append(name)
                print("SURVIVED", name, flush=True)
            else:
                print("ok ", name, flush=True)
        finally:
            with open(path, "w") as f:
                f.write(source)
    print(f"\nsurvived: {survivors}\nerrors: {errors}")
    return 1 if survivors or errors else 0


if __name__ == "__main__":
    sys.exit(main())
