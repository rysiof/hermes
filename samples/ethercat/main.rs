//! An EtherCAT master on a network interface of its own, running a line of three slaves: digital outputs,
//! digital inputs wired to them, and an analogue module. It finds them, reads their EEPROMs, takes them to
//! OP with their process data mapped into one image, puts their clocks in step, and runs 300 cycles, one LRW
//! each, held to the working counter. The slaves are `tools/ethercat_sim`, a simulator of ETG.1000's written
//! for this repository, on the far end of QEMU's `-netdev socket`, which pulls a cable out for 20 frames
//! part of the way through.
//!
//!     bazel test //samples/ethercat:ethercat_test_qemu_riscv64
#![no_std]
#![no_main]

use hermes::ethercat::{self, State};
use hermes::{ExitCode, println};

fn entry() {
    println!("Hermes EtherCAT sample: a master and a line of three");
    let mut master = ethercat::open("eth0").expect("the overlay has an interface");
    let found = master.scan().unwrap();
    println!("scan: {found} slaves");
    for slave in master.slaves() {
        println!(
            "slave {} at {:#06x}: {}, vendor {:#010x}, product {:#06x}, distributed clocks {}",
            slave.position,
            slave.station,
            slave.name(),
            slave.vendor,
            slave.product,
            if slave.dc { "yes" } else { "no" }
        );
    }
    master.request(State::PreOp).unwrap();
    println!("esm: PREOP; straight to OP: {:?}", master.request(State::Op));
    master.configure().unwrap();
    let (outputs, inputs) = master.image_sizes();
    println!(
        "image: {outputs} bytes out, {inputs} in, working counter {}",
        master.expected_wkc()
    );
    master.request(State::SafeOp).unwrap();
    println!("esm: SAFEOP");
    let worst = master.setup_clocks().unwrap().unwrap_or(0);
    println!(
        "dc: delays {} and {} ns, clocks within {worst} ns",
        master.slaves()[1].delay_ns,
        master.slaves()[2].delay_ns
    );

    let mut image_in = [0u8; 5];
    master.cycle(&[0; 3], &mut image_in).unwrap();
    master.request(State::Op).unwrap();
    println!("esm: OP");
    let mut broken = None;
    for n in 0..300u32 {
        let setpoint = (n * 100) as u16;
        let set = setpoint.to_le_bytes();
        let cycle = master.cycle(&[n as u8, set[0], set[1]], &mut image_in).unwrap();
        match (cycle.ok, broken) {
            (false, None) => {
                println!(
                    "cycle {n}: working counter {}, not {}",
                    cycle.wkc,
                    master.expected_wkc()
                );
                broken = Some(n);
            }
            (true, Some(from)) => {
                println!("cycle {n}: the line's whole again, after {} cycles", n - from);
                broken = None;
            }
            _ => {}
        }
        if n % 100 == 0 {
            println!(
                "cycle {n}: DO8 {:#04x}, DI8 {:#04x}, AIO {:#06x}",
                n as u8,
                image_in[0],
                u16::from_le_bytes([image_in[1], image_in[2]])
            );
        }
    }
    let stats = master.stats;
    println!(
        "{} cycles, {} with the wrong working counter, {} frames lost",
        stats.cycles, stats.wkc_errors, stats.lost
    );
    master.request(State::Init).unwrap();
    println!("esm: INIT");
    println!("done");
    hermes::exit(ExitCode::Success);
}

hermes::main!(entry);
