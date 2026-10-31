//! The simulated watchdog ending the process, which only the runner can see: it passes this test only
//! if the process ended with the status that nothing but the watchdog uses. See `BUILD.bazel`.
#![no_std]
#![no_main]

use hermes::watchdog::{self, Action, Window};
use hermes::{println, time};

fn entry() {
    println!("HERMES-TEST-BEGIN suite=watchdog_sim_exit cases=1");
    let d = watchdog::get("watchdog0").unwrap();
    let channel = d.install_timeout(Window::up_to(100), Action::Reset).unwrap();
    d.setup().unwrap();
    let start = time::uptime_millis();
    while time::uptime_millis() - start < 300 {
        d.feed(channel).unwrap();
    }
    println!("fed for a while, and stopping");
    loop {
        time::uptime_millis();
    }
}

hermes::main!(entry);
