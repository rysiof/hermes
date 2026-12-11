//! Log messages to a syslog server, `LOG_BACKEND_NET`: `tools/net_peer`'s syslog port, through QEMU's slirp, takes
//! each datagram apart by RFC 5424's ABNF (`syslog_peer.py`, itself held to util-linux's `logger`), and says what
//! it found, which this holds to what was logged.
#![no_std]
#![no_main]

use hermes::irq;
use hermes::log;

include!("common.rs");

hermes::log_module!(syslog_test, Debug);

/// The Nth message the server has, as the peer describes it, waiting for it to come.
fn message<'a>(index: usize, answer: &'a mut [u8]) -> &'a str {
    let mut question = [0; 32];
    let question = format_into(&mut question, format_args!("syslog {index}"));
    for _ in 0..500 {
        let mut probe = [0; 1024];
        if ask(question, &mut probe) != "none" {
            break;
        }
        hermes::thread::sleep(10);
    }
    ask(question, answer)
}

fn field<'a>(line: &'a str, key: &str) -> &'a str {
    let at = line.find(key).unwrap_or_else(|| panic!("no {key} in {line}"));
    let rest = &line[at + key.len()..];
    if key == " msg=" {
        rest
    } else {
        rest.split(' ').next().unwrap()
    }
}

static ISR_LOGGED: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);

fn from_interrupt() {
    hermes::log_warn!("from a handler {}", 7);
    ISR_LOGGED.store(true, core::sync::atomic::Ordering::SeqCst);
}

hermes::ktest! {
    fn each_message_is_an_rfc_5424_datagram() {
        let server = service("syslog");
        log::net::set_server(server);
        let (sent_before, lost_before) = (log::net::sent(), log::net::lost());

        hermes::log_info!("hello {}", 42);
        hermes::log_error!("it went wrong: {}", "badly");
        irq::connect(irq::SOFT_LINE, 1, from_interrupt).unwrap();
        irq::raise_soft();
        while !ISR_LOGGED.load(core::sync::atomic::Ordering::SeqCst) {
            hermes::thread::sleep(1);
        }
        irq::disconnect(irq::SOFT_LINE);
        // Longer than LOG_BACKEND_NET_MAX_BUF_SIZE: cut short, and still a message.
        hermes::log_debug!("{}", "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef");
        assert!(log::flush());

        let mut answer = [0; 1024];
        let first = message(0, &mut answer);
        assert!(!first.starts_with("invalid"), "{first}");
        // local0, information, version 1, a time since boot, and the thread's number.
        assert_eq!(field(first, "facility="), "16");
        assert_eq!(field(first, "severity="), "6");
        assert_eq!(field(first, "version="), "1");
        assert!(field(first, "timestamp=").starts_with("1970-01-01T00:"), "{first}");
        assert!(field(first, "timestamp=").ends_with('Z'));
        assert_eq!(field(first, "hostname="), "hermes");
        assert!(field(first, "app=").starts_with('t'));
        assert_eq!(field(first, "procid="), "-");
        assert_eq!(field(first, "msgid="), "-");
        assert_eq!(field(first, "sd="), "-");
        assert_eq!(field(first, " msg="), "syslog_test: hello 42");

        let mut answer = [0; 1024];
        let second = message(1, &mut answer);
        assert_eq!(field(second, "severity="), "3");
        assert_eq!(field(second, " msg="), "syslog_test: it went wrong: badly");

        let mut answer = [0; 1024];
        let third = message(2, &mut answer);
        assert_eq!(field(third, "severity="), "4");
        assert_eq!(field(third, "app="), "isr");
        assert_eq!(field(third, " msg="), "syslog_test: from a handler 7");

        let mut answer = [0; 1024];
        let fourth = message(3, &mut answer);
        assert!(!fourth.starts_with("invalid"), "{fourth}");
        assert_eq!(field(fourth, "severity="), "7");
        let cut = field(fourth, " msg=");
        assert!(cut.starts_with("syslog_test: 0123456789abcdef"), "{cut}");
        // The whole of it is 13 + 96 bytes, which with the header is more than the 128 a datagram may have.
        assert!(cut.len() < 13 + 96, "not cut short: {cut}");

        assert_eq!(log::net::sent() - sent_before, 4);
        assert_eq!(log::net::lost(), lost_before);
    }
}

hermes::ktest_main!("syslog");
