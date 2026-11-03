//! RTIO's I2C and SPI iodevs over QEMU's own controllers on MPS2: its SBCon with a TMP105 and an AT24
//! on it, and its PL022 in its loopback mode, by polling or, in `qemu_buses_by_interrupt`, by the
//! PL022's interrupt.
#![no_std]
#![no_main]

use hermes::rtio::{CqeBuf, I2cIodev, SpiIodev, Sqe};
use hermes::spi::SpiConfig;
use hermes::time::Timeout;

hermes::rtio_define!(R, sqes = 4, cqes = 8);

static TMP105: I2cIodev = I2cIodev::new("i2c_shield1", 0x48);
static EEPROM: I2cIodev = I2cIodev::new("i2c_shield1", 0x50);
static LOOPBACK: SpiIodev = SpiIodev::new("spi_apb", SpiConfig::new(1_000_000).loopback(), None);

const SECOND: Timeout = Timeout::from_millis(1000);

macro_rules! buf {
    ($n:expr) => {{
        static mut BUF: [u8; $n] = [0; $n];
        // SAFETY: each test runs once, and this is the only place that takes this buffer.
        unsafe { &mut *core::ptr::addr_of_mut!(BUF) }
    }};
}

fn take() -> hermes::rtio::Cqe<'static> {
    R.consume_block(SECOND).expect("a completion within a second")
}

hermes::ktest! {
    // Written from TI's datasheet: the first byte picks a register, and a read after it reads that one.
    fn a_tmp105_register_is_written_and_read_back_as_one_transfer() {
        static SET: [u8; 3] = [0x02, 0x12, 0x30];
        R.prepare(Sqe::write(&TMP105, &SET)).unwrap();
        R.prepare(Sqe::tiny_write(&TMP105, &[0x02]).unwrap().transaction()).unwrap();
        R.prepare(Sqe::read(&TMP105, buf!(2)).userdata(7)).unwrap();
        R.submit(3, SECOND).unwrap();
        assert_eq!(take().result, Ok(3));
        assert_eq!(take().result, Ok(3));
        let cqe = take();
        assert_eq!(cqe.userdata, 7);
        let CqeBuf::Rx(rx) = cqe.buf else { panic!("the buffer comes back") };
        assert_eq!(rx, [0x12, 0x30]);
    }

    fn an_eeprom_keeps_what_a_chain_writes_and_reads() {
        static PAGE: [u8; 5] = [0x40, 9, 8, 7, 6];
        // QEMU's AT24 has no write cycle, so the read can follow at once.
        R.prepare(Sqe::write(&EEPROM, &PAGE).chained()).unwrap();
        R.prepare(Sqe::tiny_write(&EEPROM, &[0x40]).unwrap().transaction()).unwrap();
        R.prepare(Sqe::read(&EEPROM, buf!(4))).unwrap();
        R.submit(3, SECOND).unwrap();
        take();
        take();
        let CqeBuf::Rx(rx) = take().buf else { panic!("the buffer comes back") };
        assert_eq!(rx, [9, 8, 7, 6]);
    }

    fn nobody_at_an_address_fails_the_request() {
        static NOBODY: I2cIodev = I2cIodev::new("i2c_shield1", 0x51);
        R.prepare(Sqe::read(&NOBODY, buf!(1))).unwrap();
        R.submit(1, SECOND).unwrap();
        assert!(take().result.is_err());
    }

    fn the_pl022_loops_back_a_long_transceive() {
        static OUT: [u8; 600] = {
            let mut out = [0; 600];
            let mut at = 0;
            while at < 600 {
                out[at] = (at as u8).wrapping_mul(13);
                at += 1;
            }
            out
        };
        R.prepare(Sqe::transceive(&LOOPBACK, &OUT, buf!(600))).unwrap();
        R.submit(1, SECOND).unwrap();
        let cqe = take();
        assert_eq!(cqe.result, Ok(600));
        let CqeBuf::Both { rx, .. } = cqe.buf else { panic!("both come back") };
        assert_eq!(rx, OUT);
    }
}

hermes::ktest_main!("rtio_qemu_buses");
