//! Modules embedded in an image start by themselves: a service, an app using it, an app that
//! crashes without anyone minding, and a driver. A module could come from anywhere in memory
//! just as well, and this also loads one more copy of the greeter that way.
#![no_std]
#![no_main]

use hermes::thread::{ThreadEnd, sleep};
use hermes::{ExitCode, ipc, irq, loader, println};

fn report(name: &str) {
    let module = loader::find(name).expect("embedded modules start by themselves");
    match loader::wait(module) {
        Some(ThreadEnd::Exited(code)) => println!("{} exited with {}", name, code),
        Some(ThreadEnd::Faulted { cause, address }) => {
            println!("{} crashed, cause {:#x} at {:#x}, and that's all", name, cause, address)
        }
        other => println!("{} ended as {:?}", name, other),
    }
    loader::unload(module).unwrap();
}

fn entry() {
    println!("Hermes modules sample");
    report("greeter");
    report("buggy");

    // Nothing says a module has to have been built in. This copy could have come from a
    // network or a filesystem, and the image doesn't have to know about it in advance.
    let image = loader::embedded("greeter").unwrap();
    let again = loader::load(image).unwrap();
    println!("greeter loaded again at {:#x}", loader::info(again).unwrap().1);
    loader::wait(again);
    loader::unload(again).unwrap();

    // Two presses, far enough apart to be two: raised twice before it's taken, a line is only
    // pending, once.
    irq::raise_soft();
    sleep(2);
    irq::raise_soft();
    sleep(5);
    let mut presses = [0u8; 4];
    ipc::call("button", b"", &mut presses).unwrap();
    println!(
        "the button driver has seen {} interrupt(s)",
        u32::from_le_bytes(presses)
    );

    println!("done");
    hermes::exit(ExitCode::Success);
}

hermes::main!(entry);
