//! An EtherCAT master on a virtio-net interface, with a line of three slaves on the other end of QEMU's
//! `-netdev socket`: `tools/ethercat_sim`, this repository's own simulator of ETG.1000's slaves, which is what
//! there is, as no real slave is here. It judges too: the run fails if it says the line never got to OP or its
//! clocks aren't in step.
#![no_std]
#![no_main]

use hermes::ethercat::{self, Error, State};

hermes::ktest! {
    fn a_line_of_three_found_configured_and_run() {
        let mut master = ethercat::open("eth0").unwrap();
        assert_eq!(master.scan(), Ok(3));
        let names: [&str; 3] = core::array::from_fn(|at| master.slaves()[at].name());
        assert_eq!(names, ["HRM-DO8", "HRM-DI8", "HRM-AIO"], "from their EEPROMs' strings");
        for (at, slave) in master.slaves().iter().enumerate() {
            assert_eq!(slave.vendor, 0x4852_4d53);
            assert_eq!(slave.station, 0x1000 + at as u16);
            assert_eq!(slave.serial, 0x1000 + slave.product);
            assert!(slave.dc);
        }
        assert_eq!(master.slaves()[2].product, 0x0a10);

        master.request(State::PreOp).unwrap();
        // Straight to OP is refused, by each, and each is acknowledged so that it can be asked again.
        assert_eq!(master.request(State::Op), Err(Error::State { position: 0, status: 0x12, code: 0x0011 }));
        master.configure().unwrap();
        assert_eq!(master.image_sizes(), (3, 5));
        assert_eq!(master.expected_wkc(), 6);
        let slaves = master.slaves();
        assert_eq!((slaves[0].output_at, slaves[2].output_at, slaves[1].input_at, slaves[2].input_at), (0, 1, 3, 4));
        master.request(State::SafeOp).unwrap();

        let worst = master.setup_clocks().unwrap().expect("they have clocks");
        assert!(worst <= 100, "{worst} ns");
        let slaves = master.slaves();
        assert_eq!((slaves[1].delay_ns, slaves[2].delay_ns), (500, 1000), "the simulator's 500 ns a hop");

        // OP wants outputs first: the two with outputs refuse it, saying so.
        assert_eq!(master.request(State::Op), Err(Error::State { position: 0, status: 0x14, code: 0x001b }));
        let mut inputs = [0u8; 5];
        for _ in 0..5 {
            assert!(master.cycle(&[0; 3], &mut inputs).unwrap().ok);
        }
        master.request(State::Op).unwrap();

        // DO8's outputs are wired to DI8's inputs, which the frame reaches next. AIO answers the setpoint it
        // had by the frame before, inverted, and counts.
        let mut good = 0;
        let mut aio_had = 0u16;
        let mut bad = 0;
        let mut last_time = 0;
        let mut last_count = 0;
        for n in 0..400u32 {
            let setpoint = (n * 3) as u16;
            let mut outputs = [n as u8, 0, 0];
            outputs[1..].copy_from_slice(&setpoint.to_le_bytes());
            let before = inputs;
            let cycle = master.cycle(&outputs, &mut inputs).unwrap();
            let time = cycle.system_time.expect("the reference's time, by FRMW");
            assert!(time > last_time);
            last_time = time;
            if !cycle.ok {
                // The line's broken after DI8: only DO8's write and DI8's read are counted.
                assert_eq!(cycle.wkc, 3);
                assert_eq!(inputs, before, "inputs aren't taken from a cycle that didn't count");
                bad += 1;
                continue;
            }
            good += 1;
            assert_eq!(inputs[0], n as u8, "DI8 sees DO8");
            assert_eq!(u16::from_le_bytes([inputs[1], inputs[2]]), !aio_had);
            aio_had = setpoint;
            let count = u16::from_le_bytes([inputs[3], inputs[4]]);
            assert!(count > last_count);
            last_count = count;
        }
        assert_eq!(bad, 20, "the simulator breaks the line for 20 frames");
        assert_eq!(good, 380);
        assert_eq!(master.stats.wkc_errors, 20);
        assert_eq!(master.stats.lost, 0);
        assert_eq!(master.states(), Ok((State::Op as u16, 3)), "all three still in OP, and all there");

        master.request(State::Init).unwrap();
        hermes::println!(
            "ethercat: {} frames, {} cycles, {} with the wrong working counter, clocks within {worst} ns",
            master.stats.frames, master.stats.cycles, master.stats.wkc_errors
        );
    }
}

hermes::ktest_main!("ethercat");
