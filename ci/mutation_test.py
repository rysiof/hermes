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
 ("device: boot order ignored","kernel/kcore/src/device.rs",".filter(|key| after.is_none_or(|after| *key > after))\n        .min()",".filter(|key| after.is_none_or(|after| *key > after))\n        .next()","//tests/device:device_qemu_riscv64"),
 ("device: ordinal ignored within a level","kernel/kcore/src/device.rs","order: device.identity.ordinal,","order: 0,","//tests/device:device_native_sim"),
 ("device: failure marked ready","kernel/src/device.rs","device.set_status(DeviceStatus::Failed(code));","device.set_status(DeviceStatus::Ready);","//tests/device:device_qemu_arm64"),
 ("device: never marked ready","kernel/src/device.rs","Ok(()) => device.set_status(DeviceStatus::Ready),","Ok(()) => {}","//tests/device:device_qemu_x86_64"),
 ("device: a failure stops boot","kernel/src/device.rs","crate::println!(\"device: {}: failed to start: {}\", device.path(), code);","panic!(\"device: {}: failed to start: {}\", device.path(), code);","//tests/device:device_qemu_cortex_m3"),
 ("device: post-kernel level skipped","kernel/src/thread.rs","    crate::device::run_level(InitLevel::PostKernel);\n","","//tests/device:device_qemu_riscv32"),
 ("device: application level skipped, no threads","kernel/src/lib.rs","    device::run_level(InitLevel::Application);\n","","//tests/device:device_single_qemu_arm64"),
 ("device: early level late","kernel/src/lib.rs","    device::run_level(InitLevel::Early);\n    #[cfg(CONFIG_HEAP)]\n    mem::init();\n    irq::init();\n    device::run_level(InitLevel::PreKernel1);","    #[cfg(CONFIG_HEAP)]\n    mem::init();\n    irq::init();\n    device::run_level(InitLevel::PreKernel1);\n    device::run_level(InitLevel::Early);","//tests/device:device_native_sim"),
 ("device: label lookup ignored","kernel/src/device.rs","d.identity.labels.contains(&name) || d.path() == name","d.path() == name","//tests/device:device_qemu_riscv64"),
 ("pm: holds not counted","kernel/kcore/src/pm/tree.rs","    update(tree, device, |n| n.usage = usage);\n    if usage > 0 {\n        return Ok(());\n    }\n","    update(tree, device, |n| n.usage = 0);\n","//tests/pm:device_qemu_riscv64"),
 ("pm: suspended while held","kernel/kcore/src/pm/tree.rs","if node.usage > 0 || any_child_awake(tree, device) {","if any_child_awake(tree, device) {","//tests/pm:device_native_sim"),
 ("pm: domain suspended under an active child","kernel/kcore/src/pm/tree.rs","if node.usage > 0 || any_child_awake(tree, device) {","if node.usage > 0 {","//kernel/kcore:kcore_test"),
 ("pm: resume ignores its domain","kernel/kcore/src/pm/tree.rs","    if !parent_is_active(tree, device) {\n        return Err(PmError::DomainNotActive);\n    }\n","","//tests/pm:device_qemu_arm64"),
 ("pm: transition state not shown","kernel/kcore/src/pm/tree.rs","    update(tree, device, |n| n.state = during);\n","    let _ = during;\n","//tests/pm:device_qemu_x86_64"),
 ("pm: failed action changes the state","kernel/kcore/src/pm/tree.rs","            update(tree, device, |n| n.state = before);\n            Err(PmError::Driver(code))","            update(tree, device, |n| n.state = after);\n            Err(PmError::Driver(code))","//tests/pm:device_qemu_cortex_m3"),
 ("pm: hold doesn't reach the domain","kernel/kcore/src/pm/tree.rs","    if let Some(parent) = parent {\n        get(tree, parent)?;\n    }\n","","//tests/pm:device_qemu_riscv32"),
 ("pm: put doesn't reach the domain","kernel/kcore/src/pm/tree.rs","    if let Some(parent) = tree.parent(device) {\n        result = result.and(put(tree, parent));\n    }\n","","//tests/pm:device_native_sim"),
 ("pm: failed get keeps the domain's hold","kernel/kcore/src/pm/tree.rs","            // The get is failing anyway, so a failure to suspend adds nothing.\n            let _ = put(tree, parent);\n","            let _ = parent;\n","//tests/pm:device_qemu_riscv64"),
 ("pm: more puts than gets allowed","kernel/kcore/src/pm/tree.rs","    let node = tree.node(device);\n    if node.usage == 0 || node.pending_put {\n        return Err(PmError::NotHeld);\n    }\n    release(tree, device)","    let node = tree.node(device);\n    if node.usage == 0 {\n        return Ok(());\n    }\n    release(tree, device)","//tests/pm:device_qemu_arm64"),
 ("pm: async put doesn't wait","kernel/kcore/src/pm/tree.rs","if node.pending_put && node.deadline <= now {","if node.pending_put {","//kernel/kcore:kcore_test"),
 ("pm: async put never finishes","kernel/src/pm/device.rs","            let (next, result) = tree::run_due_puts(devices, now());\n            schedule_for(next);\n            result","            let _ = devices;\n            Ok(())","//tests/pm:device_qemu_x86_64"),
 ("pm: async timer only for the newest","kernel/src/pm/device.rs",".filter(|n| n.pending_put)\n                .map(|n| n.deadline)\n                .min();",".filter(|n| n.pending_put)\n                .map(|n| n.deadline)\n                .max();","//tests/pm:device_native_sim"),
 ("pm: get doesn't cancel an async put","kernel/kcore/src/pm/tree.rs","        // A put that hadn't happened yet: its hold is this one now.\n        update(tree, device, |n| n.pending_put = false);\n        return Ok(());","        return Ok(());","//tests/pm:device_qemu_riscv32"),
 ("pm: interrupt handlers not refused","kernel/src/pm/device.rs","    if in_isr() {\n        return Err(PmError::InInterrupt);\n    }\n","","//tests/pm:device_qemu_riscv64"),
 ("pm: operations overlap","kernel/src/pm/device.rs","        LOCK.lock(crate::time::Timeout::Forever).expect(\"waiting forever can't fail\");\n","","//tests/pm:device_qemu_arm64"),
 ("pm: domain refuses for no held child","kernel/kcore/src/pm/tree.rs","    if (0..tree.len()).any(|d| is_within(tree, d, root) && tree.node(d).usage > 0) {\n        return Err(PmError::Busy);\n    }\n","","//tests/pm:domain_qemu_riscv64"),
 ("pm: domain refusal only looks at itself","kernel/kcore/src/pm/tree.rs","is_within(tree, d, root) && tree.node(d).usage > 0","d == root && tree.node(d).usage > 0","//kernel/kcore:kcore_test"),
 ("pm: domain off leaves children on","kernel/kcore/src/pm/tree.rs","    for child in children(tree, device) {\n        if tree.node(child).state != PowerState::Off {\n            take_power(tree, child, root)?;\n        }\n    }\n    let was","    let was","//tests/pm:domain_qemu_x86_64"),
 ("pm: domain off before its children","kernel/kcore/src/pm/tree.rs","    let was = tree.node(device).state;\n    if was == PowerState::Active {\n        step(tree, device, PmAction::Suspend)?;\n    }\n    if let Err(error) = step(tree, device, PmAction::TurnOff) {\n        if was == PowerState::Active {\n            // Nothing can be done if this fails as well, and the original error says more.\n            let _ = step(tree, device, PmAction::Resume);\n        }\n        return Err(error);\n    }\n    let restore","    let was = tree.node(device).state;\n    let restore","//kernel/kcore:kcore_test"),
 ("pm: turn on leaves children off","kernel/kcore/src/pm/tree.rs","        step(tree, device, PmAction::Resume)?;\n    }\n    restore_below(tree, device)\n}","        step(tree, device, PmAction::Resume)?;\n    }\n    Ok(())\n}","//tests/pm:domain_qemu_riscv32"),
 ("pm: turn on ignores the domain above","kernel/kcore/src/pm/tree.rs","    if let Some(parent) = tree.parent(device) {\n        turn_on(tree, parent)?;\n    }\n","","//tests/pm:domain_native_sim"),
 ("pm: everything comes back active","kernel/kcore/src/pm/tree.rs","(false, _) => Restore::ToSuspended,","(false, _) => Restore::ToActive,","//tests/pm:domain_qemu_arm64"),
 ("pm: refused turn off isn't undone","kernel/kcore/src/pm/tree.rs","        // Nothing can be done if a device won't come back, and the original error says more.\n        let _ = restore_below(tree, root);\n","","//tests/pm:domain_qemu_cortex_m3"),
 ("pm: explicit off comes back with its domain","kernel/kcore/src/pm/tree.rs","(true, _) => Restore::Keep,","(true, _) => Restore::ToActive,","//kernel/kcore:kcore_test"),
 ("pm: get under an off domain leaves neighbours off","kernel/kcore/src/pm/tree.rs","        // The hold succeeded. A device below that didn't come back says so when it's next used.\n        let _ = restore_below(tree, device);\n","","//tests/pm:domain_qemu_riscv64"),
 ("pm: devicetree domains ignored","tools/dts/dtgenerate.py","    parent = \"None\" if domain is None else f\"Some({by_path[domain]['ordinal']})\"","    parent = \"None\"","//tests/pm:domain_native_sim"),
 ("pm: cycle of domains accepted","tools/dts/dtgenerate.py","            if domain in seen:\n                raise ValueError(f\"{node['path']}: a cycle of power domains through {domain}\")\n","            if domain in seen:\n                break\n","//tools/dts:dts_test"),
 ("pm: sim domain never switches","drivers/src/power_domain/sim.rs","PmAction::TurnOff => domain.set(false),","PmAction::TurnOff => {}","//tests/pm:domain_qemu_riscv64"),
 ("pm: exit latency ignored","kernel/kcore/src/pm/policy.rs","Some(us) => us >= u64::from(info.min_residency_us) + u64::from(info.exit_latency_us),","Some(us) => us >= u64::from(info.min_residency_us),","//tests/pm:policy_dt_qemu_riscv64"),
 ("pm: min residency ignored","kernel/kcore/src/pm/policy.rs","Some(us) => us >= u64::from(info.min_residency_us) + u64::from(info.exit_latency_us),","Some(us) => us >= u64::from(info.exit_latency_us),","//tests/pm:system_qemu_arm64"),
 ("pm: locks ignored","kernel/kcore/src/pm/policy.rs","            && !locks.is_locked(info.state)\n","","//tests/pm:system_qemu_x86_64"),
 ("pm: shallowest state chosen","kernel/kcore/src/pm/policy.rs","            && info.state > best\n","            && (best == SystemState::Active || info.state < best)\n","//tests/pm:system_native_sim"),
 ("pm: default policy turns the machine off","kernel/kcore/src/pm/policy.rs","        if info.state != SystemState::SoftOff\n            && info.state > best","        if info.state > best","//tests/pm:system_qemu_riscv64"),
 ("pm: a policy beats locks","kernel/kcore/src/pm/policy.rs","    if locks.is_locked(wanted) {\n        choose(states, locks, us_until_due)\n    } else {\n        wanted\n    }","    let _ = (states, locks, us_until_due);\n    wanted","//tests/pm:system_qemu_cortex_m3"),
 ("pm: policy override ignored","kernel/src/pm/policy.rs","    match inner.policy {","    match None::<Policy> {","//tests/pm:system_native_sim"),
 ("pm: devicetree states ignored","kernel/src/pm/policy.rs","            min_residency_us,\n            exit_latency_us,\n        };\n        i += 1;","            min_residency_us: 0 * min_residency_us,\n            exit_latency_us: 0 * exit_latency_us,\n        };\n        i += 1;","//tests/pm:policy_dt_native_sim"),
 ("pm: idle thread doesn't say what's due","kernel/src/thread.rs","crate::pm::system::idle(next_due);","let _ = next_due;\n                crate::pm::system::idle(None);","//tests/pm:system_qemu_riscv32"),
 ("pm: idle thread doesn't use the policy","kernel/src/thread.rs","crate::pm::system::idle(next_due);","let _ = next_due;\n                Cpu::idle_wait();","//tests/pm:system_native_sim"),
 ("pm: no threads, sleep doesn't say what's due","kernel/src/time.rs","crate::pm::system::idle(Some(tick));","crate::pm::system::idle(None);","//tests/pm:system_single_qemu_arm64"),
 ("pm: devices not suspended in deep states","kernel/src/pm/system.rs","    if state.suspends_devices() && !in_progress() {\n        suspend_devices();\n    }\n","","//tests/pm:system_qemu_riscv64"),
 ("pm: devices suspended in runtime idle","kernel/kcore/src/pm/mod.rs","(self as u8) >= (Self::SuspendToIdle as u8)","(self as u8) >= (Self::RuntimeIdle as u8)","//tests/pm:system_qemu_x86_64"),
 ("pm: devices never come back","kernel/src/pm/system.rs","    if state.suspends_devices() {\n        resume_devices();\n    }\n","","//tests/pm:system_qemu_cortex_m3"),
 ("pm: devices back in the wrong order","kernel/src/pm/system.rs","    for device in crate::device::walk_forward() {","    for device in crate::device::walk_reverse() {","//tests/pm:system_native_sim"),
 ("pm: suspended in boot order","kernel/src/pm/system.rs","    for device in crate::device::walk_reverse() {","    for device in crate::device::walk_forward() {","//tests/pm:system_qemu_riscv32"),
 ("pm: refusing device not undone","kernel/src/pm/system.rs","            crate::println!(\"pm: {} won't suspend: {:?}\", path_of(device), error);\n            resume_devices();\n            return;","            crate::println!(\"pm: {} won't suspend: {:?}\", path_of(device), error);\n            return;","//kernel/kcore:kcore_test"),
 ("pm: held devices suspended by the system","kernel/kcore/src/pm/tree.rs","        || node.usage > 0\n        || !tree.has_action(device)","        || !tree.has_action(device)","//tests/pm:system_qemu_riscv64"),
 ("pm: system wakes what it didn't suspend","kernel/kcore/src/pm/tree.rs","    if !tree.node(device).system_suspended {\n        return Ok(());\n    }\n","    if tree.node(device).state != PowerState::Suspended {\n        return Ok(());\n    }\n","//tests/pm:system_qemu_arm64"),
 ("pm: interrupt runs before devices are back","kernel/src/irq.rs","    #[cfg(CONFIG_PM)]\n    crate::pm::system::wake();\n","","//tests/pm:system_qemu_x86_64"),
 ("pm: interrupt runs before devices are back, sim","kernel/src/irq.rs","    #[cfg(CONFIG_PM)]\n    crate::pm::system::wake();\n","","//tests/pm:system_native_sim"),
 ("pm: wake only from interrupts","kernel/src/pm/system.rs","            Cpu::idle_wait();\n            wake();\n","            Cpu::idle_wait();\n","//tests/pm:system_qemu_riscv64"),
 ("pm: notifiers not told of entry","kernel/src/pm/system.rs","    notify(state, Phase::Entering);\n","","//tests/pm:system_qemu_riscv64"),
 ("pm: notifiers not told of exit","kernel/src/pm/system.rs","    notify(state, Phase::Exited);\n","","//tests/pm:system_qemu_arm64"),
 ("pm: idle changes devices during an operation","kernel/src/pm/system.rs","state.suspends_devices() && !in_progress()","state.suspends_devices()","//tests/pm:device_qemu_riscv64"),
 ("pm: soft off ignores locks","kernel/src/pm/system.rs","    if policy::is_locked(SystemState::SoftOff) {\n        return Err(PmError::Busy);\n    }\n","","//tests/pm:system_native_sim"),
 ("pm: soft off skips notifiers and devices","kernel/src/pm/system.rs","    enter(SystemState::SoftOff);\n","","//tests/pm:soft_off_qemu_riscv64"),
 ("pm: x86 soft off doesn't reach ACPI","arch/x86_64/src/lib.rs","const PM1_SOFT_OFF: u16 = 1 << 13;","const PM1_SOFT_OFF: u16 = 0;","//tests/pm:soft_off_qemu_x86_64"),
 ("pm: arm64 soft off is a failure","arch/arm64/src/lib.rs","const PSCI_SYSTEM_OFF: u64 = 0x8400_0008;","const PSCI_SYSTEM_OFF: u64 = 0x8400_0088;","//tests/pm:soft_off_qemu_arm64"),
 ("reset: warm request lost","kernel/src/boot.rs","ResetKind::Warm => retained::request_warm(block(&mut guard.token)),","ResetKind::Warm => {}","//tests/pm:reboot_qemu_riscv64"),
 ("reset: cold is warm","kernel/src/boot.rs","ResetKind::Cold => retained::request_cold(block(&mut guard.token)),","ResetKind::Cold => retained::request_warm(block(&mut guard.token)),","//tests/pm:reboot_qemu_arm64"),
 ("reset: checksum not checked","kernel/kcore/src/retained.rs","        && crc32(body) == *crc\n","","//tests/pm:reboot_qemu_x86_64"),
 ("reset: checksum not updated on write","kernel/kcore/src/retained.rs","        data[at / 4] = u32::from_le_bytes(word);\n    }\n    seal(block);","        data[at / 4] = u32::from_le_bytes(word);\n    }","//tests/pm:reboot_qemu_cortex_m3"),
 ("reset: retained RAM always wiped at boot","kernel/kcore/src/retained.rs","    if is_valid(block) {\n        let reason","    if false && is_valid(block) {\n        let reason","//tests/pm:reboot_qemu_riscv32"),
 ("reset: retained RAM never believed on a size change","kernel/kcore/src/retained.rs","        && body[WORD_SIZE] == block.len() as u32\n","","//kernel/kcore:kcore_test"),
 ("reset: reboot count not kept","kernel/kcore/src/retained.rs","block[WORD_BOOTS] = block[WORD_BOOTS].wrapping_add(1);","block[WORD_BOOTS] = 1;","//tests/pm:reboot_qemu_riscv64"),
 ("reset: request outlives its boot","kernel/kcore/src/retained.rs","        block[WORD_REQUEST] = REQUEST_NONE;\n","","//tests/pm:reboot_native_sim"),
 ("reset: reason ignores the cold mark","kernel/kcore/src/retained.rs","let reason = if is_cold_marked(block) {","let reason = if false {","//tests/pm:reboot_qemu_arm64"),
 ("reset: retained RAM in the heap","arch/linker_common.ld","__heap_end = __retained_start;","__heap_end = ORIGIN(RAM) + LENGTH(RAM);","//tests/pm:reboot_qemu_riscv64"),
 ("reset: riscv exits instead","arch/riscv/src/lib.rs","const SIFIVE_TEST_RESET: u32 = 0x7777;","const SIFIVE_TEST_RESET: u32 = 0x5555;","//tests/pm:reboot_qemu_riscv64"),
 ("reset: arm64 turns off instead","arch/arm64/src/lib.rs","const PSCI_SYSTEM_RESET: u64 = 0x8400_0009;","const PSCI_SYSTEM_RESET: u64 = 0x8400_0008;","//tests/pm:reboot_qemu_arm64"),
 ("reset: cortex-m never resets","arch/cortex_m/src/lib.rs","const AIRCR_SYSRESETREQ: u32 = 1 << 2;","const AIRCR_SYSRESETREQ: u32 = 1 << 3;","//tests/pm:reboot_qemu_cortex_m3"),
 ("reset: x86 never resets","arch/x86_64/src/lib.rs","const RESET_WARM: u8 = 0x06;","const RESET_WARM: u8 = 0x02;","//tests/pm:reboot_qemu_x86_64"),
 ("reset: sim exits instead","arch/sim/src/lib.rs","        unsafe { execv(c\"/proc/self/exe\".as_ptr(), ARGV.load(Relaxed)) };\n        panic!(\"sim: can't replace the process\");","        Self::exit(ExitCode::Success)","//tests/pm:reboot_native_sim"),
 ("reset: sim keeps no retained RAM","arch/sim/src/lib.rs","const MAP_SHARED: i32 = 0x01;","const MAP_SHARED: i32 = 0x02;","//tests/pm:reboot_native_sim"),
 ("reset: runner ignores QEMU's log","tools/qemu_runner/qemu_runner.py","    if seen != expected:\n","    if False:\n","//tools/qemu_runner:qemu_runner_test"),
 ("reset: harness allows a reset to be skipped","build/registry.bzl","CPU_RESETS_AT_START = 2","CPU_RESETS_AT_START = 3","//tests/pm:reboot_qemu_riscv64"),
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
