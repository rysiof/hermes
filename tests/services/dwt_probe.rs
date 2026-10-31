#![no_std]
#![no_main]
use hermes::println;
fn entry() {
    unsafe {
        let demcr = 0xe000_edfc as *mut u32;
        println!("demcr {:#x}", demcr.read_volatile());
        demcr.write_volatile(demcr.read_volatile() | 1 << 24);
        println!("demcr {:#x}", demcr.read_volatile());
        let ctrl = 0xe000_1000 as *mut u32;
        println!("ctrl {:#x}", ctrl.read_volatile());
        ctrl.write_volatile(ctrl.read_volatile() | 1);
        println!("ctrl {:#x}", ctrl.read_volatile());
        let cyc = 0xe000_1004 as *mut u32;
        let a = cyc.read_volatile();
        for _ in 0..10000 {
            core::hint::spin_loop();
        }
        let b = cyc.read_volatile();
        println!("cyc {} {}", a, b);
    }
    hermes::test::begin("x", 0);
    hermes::test::finish(0);
    hermes::Cpu::exit(hermes::ExitCode::Success)
}
use hermes::Arch;
hermes::main!(entry);
