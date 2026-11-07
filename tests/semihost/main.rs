//! `hermes::semihost`, with QEMU on the host's end: files the image writes and reads back, one the
//! runner put there for it to read, and one it leaves for the runner to read. QEMU runs in a directory
//! of the test's own, which relative paths are relative to.
#![no_std]
#![no_main]

use hermes::semihost::{self, Error, OpenMode};

/// What the runner wrote, by `semihost_put` in BUILD.bazel.
const FROM_HOST: &[u8] = b"Written by the test's runner, on the host.\n";
/// What the runner looks for afterwards, by `semihost_expect`.
const TO_HOST: &[u8] = b"Written by Hermes, by semihosting.\n";

hermes::ktest! {
    fn writes_a_file_and_reads_it_back() {
        let text = b"0123456789abcdef, a file of the host's.";
        let fd = semihost::open(c"round_trip.txt", OpenMode::WPlusB).unwrap();
        semihost::write(fd, text).unwrap();
        assert_eq!(semihost::flen(fd), Ok(text.len()));
        semihost::seek(fd, 0).unwrap();
        let mut back = [0u8; 64];
        assert_eq!(semihost::read(fd, &mut back), Ok(text.len()));
        assert_eq!(&back[..text.len()], text);
        semihost::close(fd).unwrap();
    }

    fn seeks_into_the_middle_and_reads_to_the_end() {
        let fd = semihost::open(c"seek.txt", OpenMode::WB).unwrap();
        semihost::write(fd, b"before|after").unwrap();
        semihost::close(fd).unwrap();
        let fd = semihost::open(c"seek.txt", OpenMode::RB).unwrap();
        assert_eq!(semihost::flen(fd), Ok(12));
        semihost::seek(fd, 7).unwrap();
        let mut rest = [0u8; 3];
        assert_eq!(semihost::read(fd, &mut rest), Ok(3));
        assert_eq!(&rest, b"aft");
        // Short at the end, and then nothing.
        let mut more = [0u8; 8];
        assert_eq!(semihost::read(fd, &mut more), Ok(2));
        assert_eq!(&more[..2], b"er");
        assert_eq!(semihost::read(fd, &mut more), Err(Error::EndOfFile));
        // flen doesn't move it: back to the start, and read it all.
        assert_eq!(semihost::flen(fd), Ok(12));
        semihost::seek(fd, 0).unwrap();
        let mut all = [0u8; 12];
        assert_eq!(semihost::read(fd, &mut all), Ok(12));
        assert_eq!(&all, b"before|after");
        semihost::close(fd).unwrap();
    }

    fn reads_what_the_host_wrote() {
        let fd = semihost::open(c"from_host.txt", OpenMode::RB).unwrap();
        assert_eq!(semihost::flen(fd), Ok(FROM_HOST.len()));
        let mut got = [0u8; 64];
        assert_eq!(semihost::read(fd, &mut got), Ok(FROM_HOST.len()));
        assert_eq!(&got[..FROM_HOST.len()], FROM_HOST);
        semihost::close(fd).unwrap();
    }

    fn leaves_a_file_for_the_host() {
        let fd = semihost::open(c"to_host.txt", OpenMode::W).unwrap();
        semihost::write(fd, TO_HOST).unwrap();
        semihost::close(fd).unwrap();
    }

    fn a_missing_file_wont_open() {
        let answer = semihost::open(c"no_such_file.txt", OpenMode::R);
        assert!(matches!(answer, Err(Error::Host(_))), "{answer:?}");
        // Arm's SYS_ERRNO says why; Xtensa's simulator calls have nothing to ask.
        #[cfg(not(target_arch = "xtensa"))]
        assert_eq!(answer, Err(Error::Host(2)), "ENOENT");
    }

    fn the_hosts_console_takes_bytes() {
        // To QEMU's standard error, which the runner reads with its standard output.
        for byte in b"semihost console: hello\n" {
            semihost::poll_out(*byte);
        }
        let fd = semihost::open(c":tt", OpenMode::W).unwrap();
        semihost::write(fd, b"semihost :tt: hello\n").unwrap();
    }
}

hermes::ktest_main!("semihost");
