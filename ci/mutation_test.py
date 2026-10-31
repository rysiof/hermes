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
 ("sync: spinlock doesn't exclude","kernel/src/sync/spin.rs",".compare_exchange_weak(false, true, Ordering::Acquire, Ordering::Relaxed)",".compare_exchange_weak(self.locked.load(Ordering::Relaxed), true, Ordering::Acquire, Ordering::Relaxed)","//tests/kernel/sync_primitives:sync_primitives_qemu_cortex_m3"),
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
