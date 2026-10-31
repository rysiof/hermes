#!/usr/bin/env python3
"""Breaks each protection on purpose, one at a time, and checks that a test then fails.

A test that passes proves little until it's been seen to fail. This has found real gaps: tests
that would pass with no-execute switched off, and cases nothing covered. It works on the source
tree in place and restores each file, so run it on a clean checkout.

    ci/mutation_test.py            # all of them, which takes a while
    ci/mutation_test.py mpu loader # those with either word in their name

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
