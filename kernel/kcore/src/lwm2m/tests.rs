//! The client against a server written out here with CoAP's codec, as OMA's Transport binding lays its
//! requests out. Leshan is the real server: see `tests/lwm2m`.

use super::client::{Client, Event, State, UPDATE_EARLY_MS};
use super::objects::{Device, Objects, Temperature};
use super::{FORMAT_LINK, FORMAT_SENML_JSON, FORMAT_TEXT, FORMAT_TLV, Path, tlv};
use crate::net::coap::{self, Builder, Code, Kind, Message};
use std::string::String;
use std::vec::Vec;

const DEVICE: Device = Device {
    manufacturer: "Hermes",
    model: "qemu",
    serial: "0001",
    firmware: "1.0",
    device_type: "test",
    hardware_version: "1",
    software_version: "2",
};

fn objects() -> Objects {
    Objects::new(
        b"coap://10.0.2.2:5683",
        30,
        DEVICE,
        Some(Temperature::new(21.5, -40.0, 85.0)),
    )
}

struct Server {
    client: Client<'static>,
    now: u64,
    sent: Vec<Vec<u8>>,
    next_id: u16,
}

#[derive(Debug)]
struct Seen {
    kind: Kind,
    code: Code,
    id: u16,
    token: Vec<u8>,
    options: Vec<(u16, Vec<u8>)>,
    payload: Vec<u8>,
}

impl Seen {
    fn of(bytes: &[u8]) -> Self {
        let m = Message::parse(bytes).unwrap();
        Self {
            kind: m.kind,
            code: m.code,
            id: m.id,
            token: m.token.to_vec(),
            options: m.options().map(|(n, v)| (n, v.to_vec())).collect(),
            payload: m.payload.to_vec(),
        }
    }

    fn option(&self, number: u16) -> Vec<String> {
        self.options
            .iter()
            .filter(|(n, _)| *n == number)
            .map(|(_, v)| String::from_utf8_lossy(v).into_owned())
            .collect()
    }

    fn uint(&self, number: u16) -> Option<u32> {
        self.options
            .iter()
            .find(|(n, _)| *n == number)
            .map(|(_, v)| v.iter().fold(0, |a, b| a << 8 | u32::from(*b)))
    }

    fn text(&self) -> String {
        String::from_utf8_lossy(&self.payload).into_owned()
    }
}

impl Server {
    fn new() -> Self {
        Self {
            client: Client::new("hermes-test", objects(), 0x1234_5678),
            now: 0,
            sent: Vec::new(),
            next_id: 0x700,
        }
    }

    fn take(&mut self) -> Vec<Seen> {
        core::mem::take(&mut self.sent).iter().map(|m| Seen::of(m)).collect()
    }

    fn one(&mut self) -> Seen {
        let mut all = self.take();
        assert_eq!(all.len(), 1, "{all:?}");
        all.remove(0)
    }

    fn give(&mut self, bytes: &[u8]) -> Option<Event> {
        let mut sent = Vec::new();
        let event = self.client.input(bytes, self.now, &mut |b| sent.push(b.to_vec()));
        self.sent.extend(sent);
        event
    }

    fn poll_at(&mut self, now: u64) -> Option<Event> {
        self.now = now;
        let mut sent = Vec::new();
        let event = self.client.poll(now, &mut |b| sent.push(b.to_vec()));
        self.sent.extend(sent);
        event
    }

    fn start(&mut self) {
        let mut sent = Vec::new();
        self.client.start(self.now, &mut |b| sent.push(b.to_vec()));
        self.sent = sent;
    }

    fn answer(&mut self, to: &Seen, code: Code, location: &[&str]) -> Option<Event> {
        let mut out = [0; 256];
        let mut b = Builder::new(&mut out, Kind::Acknowledgement, code, to.id, &to.token).unwrap();
        for segment in location {
            b.option(8, segment.as_bytes()).unwrap();
        }
        let length = b.finish(&[]).unwrap();
        self.give(&out[..length])
    }

    fn registered(&mut self) {
        self.start();
        let register = self.one();
        assert_eq!(
            self.answer(&register, Code(2, 1), &["rd", "Xy12"]),
            Some(Event::Registered)
        );
    }

    /// A request from the server, confirmable, and the client's piggybacked answer.
    #[allow(clippy::too_many_arguments)]
    fn ask(&mut self, code: Code, path: &str, options: &[(u16, &[u8])], payload: &[u8]) -> (Seen, Option<Event>) {
        self.next_id += 1;
        let mut out = [0; 1024];
        let mut b = Builder::new(
            &mut out,
            Kind::Confirmable,
            code,
            self.next_id,
            &[0xab, self.next_id as u8],
        )
        .unwrap();
        let mut all: Vec<(u16, Vec<u8>)> = path
            .split('/')
            .filter(|s| !s.is_empty())
            .map(|s| (coap::OPTION_URI_PATH, s.as_bytes().to_vec()))
            .collect();
        all.extend(options.iter().map(|(n, v)| (*n, v.to_vec())));
        all.sort_by_key(|(n, _)| *n);
        for (n, v) in &all {
            b.option(*n, v).unwrap();
        }
        let length = b.finish(payload).unwrap();
        let event = self.give(&out[..length]);
        let reply = self.one();
        assert_eq!(reply.kind, Kind::Acknowledgement);
        assert_eq!(reply.id, self.next_id);
        (reply, event)
    }
}

fn format(f: u16) -> Vec<u8> {
    f.to_be_bytes().iter().copied().skip_while(|b| *b == 0).collect()
}

#[test]
fn registration_says_what_it_has() {
    let mut s = Server::new();
    s.start();
    let register = s.one();
    assert_eq!((register.kind, register.code), (Kind::Confirmable, coap::POST));
    assert_eq!(register.option(coap::OPTION_URI_PATH), ["rd"]);
    assert_eq!(
        register.option(coap::OPTION_URI_QUERY),
        ["ep=hermes-test", "lt=30", "lwm2m=1.1", "b=U"]
    );
    assert_eq!(register.uint(coap::OPTION_CONTENT_FORMAT), Some(u32::from(FORMAT_LINK)));
    assert_eq!(
        register.text(),
        "</>;rt=\"oma.lwm2m\";ct=110,</1>;ver=1.1,</1/0>,</3/0>,</3303/0>"
    );
    assert!(!register.text().contains("</0"), "Security is never registered");
    assert_eq!(
        s.answer(&register, Code(2, 1), &["rd", "Xy12"]),
        Some(Event::Registered)
    );
    assert_eq!(s.client.location(), b"rd/Xy12");
    assert_eq!(s.client.state(), State::Registered);
}

#[test]
fn updates_go_before_the_lifetime_ends() {
    let mut s = Server::new();
    s.registered();
    let due = s.client.update_due().unwrap();
    // A 30 s lifetime: the update's due 10 s early, and certainly not after the server would forget.
    assert_eq!(due, 30_000 - UPDATE_EARLY_MS);
    assert!(s.client.next_deadline().unwrap() <= due);
    assert_eq!(s.poll_at(due - 1), None);
    assert!(s.take().is_empty());
    s.poll_at(due);
    let update = s.one();
    assert_eq!(update.code, coap::POST);
    assert_eq!(update.option(coap::OPTION_URI_PATH), ["rd", "Xy12"]);
    assert!(
        update.option(coap::OPTION_URI_QUERY).is_empty(),
        "nothing's changed to say"
    );
    assert_eq!(s.answer(&update, Code(2, 4), &[]), Some(Event::Updated));
    assert_eq!(s.client.update_due(), Some(due + 30_000 - UPDATE_EARLY_MS));

    // A short lifetime is updated halfway.
    let mut short = Server::new();
    short.client.objects.lifetime = 8;
    short.registered();
    assert_eq!(short.client.update_due(), Some(4000));
}

#[test]
fn a_lifetime_written_is_updated_at_once_with_it() {
    let mut s = Server::new();
    s.registered();
    let (reply, event) = s.ask(coap::PUT, "/1/0/1", &[(12, &format(FORMAT_TEXT))], b"120");
    assert_eq!(reply.code, Code(2, 4));
    assert_eq!(event, Some(Event::Written(Path::resource(1, 0, 1))));
    s.poll_at(1);
    let update = s.one();
    assert_eq!(update.option(coap::OPTION_URI_QUERY), ["lt=120"]);
    s.answer(&update, Code(2, 4), &[]);
    assert_eq!(s.client.update_due(), Some(1 + 120_000 - UPDATE_EARLY_MS));
    // A lifetime of nothing isn't one.
    let (reply, _) = s.ask(coap::PUT, "/1/0/1", &[(12, &format(FORMAT_TEXT))], b"0");
    assert_eq!(reply.code, Code(4, 0));
}

#[test]
fn forgotten_by_the_server_it_registers_again() {
    let mut s = Server::new();
    s.registered();
    let due = s.client.update_due().unwrap();
    s.poll_at(due);
    let update = s.one();
    assert_eq!(s.answer(&update, Code(4, 4), &[]), None);
    let again = s.one();
    assert_eq!(again.option(coap::OPTION_URI_PATH), ["rd"]);
    assert_eq!(s.answer(&again, Code(2, 1), &["rd", "new"]), Some(Event::Registered));
    assert_eq!(s.client.location(), b"rd/new");
}

#[test]
fn retransmitted_then_given_up() {
    let mut s = Server::new();
    s.start();
    let first = s.one();
    let mut times = Vec::new();
    while let Some(at) = s.client.next_deadline() {
        if s.poll_at(at) == Some(Event::RegistrationFailed) {
            break;
        }
        let again = s.one();
        assert_eq!((again.id, again.token.clone()), (first.id, first.token.clone()));
        times.push(at);
    }
    assert_eq!(times.len(), coap::MAX_RETRANSMIT as usize);
    // Each wait twice the last.
    let gaps: Vec<u64> = times.windows(2).map(|w| w[1] - w[0]).collect();
    assert!(gaps.windows(2).all(|g| g[1] == 2 * g[0]), "{gaps:?}");
    assert!((2000..3000).contains(&times[0]));
    assert_eq!(s.client.state(), State::Failed);
}

#[test]
fn refused_registration_fails() {
    let mut s = Server::new();
    s.start();
    let register = s.one();
    assert_eq!(s.answer(&register, Code(4, 3), &[]), Some(Event::RegistrationFailed));
    assert_eq!(s.client.state(), State::Failed);
}

#[test]
fn reads_in_each_format() {
    let mut s = Server::new();
    s.registered();
    let (reply, _) = s.ask(coap::GET, "/3303/0/5700", &[], b"");
    assert_eq!((reply.code, reply.uint(12)), (Code(2, 5), Some(u32::from(FORMAT_TEXT))));
    assert_eq!(reply.text(), "21.5");
    let (reply, _) = s.ask(coap::GET, "/3/0", &[(17, &format(FORMAT_TLV))], b"");
    assert_eq!(reply.uint(12), Some(u32::from(FORMAT_TLV)));
    let items: Vec<_> = tlv::Reader::new(&reply.payload).map(Result::unwrap).collect();
    assert_eq!(items[0].id, 0);
    assert_eq!(items[0].value, b"Hermes");
    let errors = items.iter().find(|t| t.id == 11).unwrap();
    assert_eq!(errors.tag, tlv::Tag::MultipleResource);
    assert!(items.iter().all(|t| t.id != 4), "Reboot can't be read");
    let (reply, _) = s.ask(coap::GET, "/3303/0", &[(17, &format(FORMAT_SENML_JSON))], b"");
    assert_eq!(reply.uint(12), Some(u32::from(FORMAT_SENML_JSON)));
    let text = reply.text();
    assert!(text.starts_with("[{\"n\":\"/3303/0/5601\",\"v\":21.5}"), "{text}");
    assert!(text.contains("{\"n\":\"/3303/0/5701\",\"vs\":\"Cel\"}"), "{text}");
    let (reply, _) = s.ask(coap::GET, "/3303", &[(17, &format(FORMAT_TLV))], b"");
    let outer: Vec<_> = tlv::Reader::new(&reply.payload).map(Result::unwrap).collect();
    assert_eq!((outer.len(), outer[0].tag), (1, tlv::Tag::ObjectInstance));
}

#[test]
fn what_cant_be_read() {
    let mut s = Server::new();
    s.registered();
    for (path, accept, code) in [
        ("/0/0", None, Code(4, 1)),
        ("/3/0/4", None, Code(4, 5)),
        ("/3/1", None, Code(4, 4)),
        ("/9", None, Code(4, 4)),
        ("/3/0/99", None, Code(4, 4)),
        ("/3/0", Some(FORMAT_TEXT), Code(4, 6)),
        ("/3/0/0", Some(11543), Code(4, 6)),
    ] {
        let accept = accept.map(format);
        let options: Vec<(u16, &[u8])> = accept.iter().map(|a| (17u16, a.as_slice())).collect();
        let (reply, _) = s.ask(coap::GET, path, &options, b"");
        assert_eq!(reply.code, code, "{path}");
        assert!(reply.payload.is_empty());
    }
}

#[test]
fn writes_in_each_format_all_or_nothing() {
    let mut s = Server::new();
    s.registered();
    let mut body = [0; 64];
    let length = tlv::write(tlv::Tag::Resource, 5750, b"greenhouse", &mut body).unwrap();
    let (reply, event) = s.ask(coap::PUT, "/3303/0/5750", &[(12, &format(FORMAT_TLV))], &body[..length]);
    assert_eq!(reply.code, Code(2, 4));
    assert_eq!(event, Some(Event::Written(Path::resource(3303, 0, 5750))));
    assert_eq!(
        s.client.objects.temperature.unwrap().application.as_bytes(),
        b"greenhouse"
    );
    let senml = br#"[{"bn":"/1/0/","n":"2","v":5},{"n":"3","v":50}]"#;
    let (reply, _) = s.ask(coap::POST, "/1/0", &[(12, &format(FORMAT_SENML_JSON))], senml);
    assert_eq!(reply.code, Code(2, 4));
    assert_eq!((s.client.objects.default_pmin, s.client.objects.default_pmax), (5, 50));
    // One resource that can't be written spoils it all: pmin's left as it was.
    let senml = br#"[{"n":"/1/0/2","v":7},{"n":"/1/0/0","v":9}]"#;
    let (reply, _) = s.ask(coap::POST, "/1/0", &[(12, &format(FORMAT_SENML_JSON))], senml);
    assert_eq!(reply.code, Code(4, 5));
    assert_eq!(s.client.objects.default_pmin, 5);
    // Nor outside what's addressed, nor in a format that isn't here, nor without saying which.
    let senml = br#"[{"n":"/3/0/14","vs":"+01:00"}]"#;
    let (reply, _) = s.ask(coap::POST, "/1/0", &[(12, &format(FORMAT_SENML_JSON))], senml);
    assert_eq!(reply.code, Code(4, 0));
    let (reply, _) = s.ask(coap::PUT, "/3/0/14", &[(12, &format(11543))], b"x");
    assert_eq!(reply.code, Code(4, 15));
    let (reply, _) = s.ask(coap::PUT, "/3/0/14", &[], b"x");
    assert_eq!(reply.code, Code(4, 0));
    let (reply, _) = s.ask(coap::PUT, "/3/0/0", &[(12, &format(FORMAT_TEXT))], b"Someone else");
    assert_eq!(reply.code, Code(4, 5));
    let (reply, _) = s.ask(coap::PUT, "/3/0/13", &[(12, &format(FORMAT_TEXT))], b"1700000000");
    assert_eq!(reply.code, Code(2, 4));
}

#[test]
fn execute_and_the_ones_it_does_itself() {
    let mut s = Server::new();
    s.registered();
    let (reply, event) = s.ask(coap::POST, "/3/0/4", &[], b"");
    assert_eq!(reply.code, Code(2, 4));
    assert_eq!(event, Some(Event::Executed(Path::resource(3, 0, 4))));
    let (reply, _) = s.ask(coap::POST, "/3/0/0", &[], b"");
    assert_eq!(reply.code, Code(4, 5));
    // The Registration Update Trigger.
    let (_, event) = s.ask(coap::POST, "/1/0/8", &[], b"");
    assert_eq!(event, None);
    s.poll_at(1);
    assert_eq!(s.one().option(coap::OPTION_URI_PATH), ["rd", "Xy12"]);
    // Reset of the least and most measured.
    s.client.objects.temperature.as_mut().unwrap().measured(30.0);
    s.ask(coap::POST, "/3303/0/5605", &[], b"");
    let t = s.client.objects.temperature.unwrap();
    assert_eq!((t.min_measured, t.max_measured), (30.0, 30.0));
}

#[test]
fn discover_and_its_attributes() {
    let mut s = Server::new();
    s.registered();
    let (reply, _) = s.ask(coap::PUT, "/3303/0/5700", &[(15, b"pmin=2"), (15, b"pmax=20")], b"");
    assert_eq!(reply.code, Code(2, 4));
    let (reply, _) = s.ask(coap::GET, "/3303/0", &[(17, &format(FORMAT_LINK))], b"");
    assert_eq!(reply.uint(12), Some(u32::from(FORMAT_LINK)));
    let text = reply.text();
    assert!(text.starts_with("</3303/0>,</3303/0/5601>,"), "{text}");
    assert!(text.contains("</3303/0/5700>;pmin=2;pmax=20,"), "{text}");
    let (reply, _) = s.ask(coap::GET, "/0", &[(17, &format(FORMAT_LINK))], b"");
    assert_eq!(reply.code, Code(4, 1));
    let (reply, _) = s.ask(coap::PUT, "/3303/0/5700", &[(15, b"gt=3")], b"");
    assert_eq!(reply.code, Code(4, 0));
}

#[test]
fn observe_notifies_on_change_within_its_periods() {
    let mut s = Server::new();
    s.registered();
    s.ask(coap::PUT, "/3303/0/5700", &[(15, b"pmin=2"), (15, b"pmax=10")], b"");
    let (reply, event) = s.ask(coap::GET, "/3303/0/5700", &[(6, &[]), (17, &format(FORMAT_TEXT))], b"");
    assert_eq!(event, Some(Event::ObserveStarted(Path::resource(3303, 0, 5700))));
    assert_eq!(reply.uint(6), Some(1));
    assert_eq!(reply.text(), "21.5");
    let token = reply.token.clone();
    assert_eq!(s.client.observing(), 1);
    // A change sooner than pmin waits for it.
    s.client.objects.temperature.as_mut().unwrap().measured(22.0);
    s.client.changed(&Path::resource(3303, 0, 5700));
    s.poll_at(1999);
    assert!(s.take().is_empty());
    s.poll_at(2000);
    let notification = s.one();
    assert_eq!(
        (notification.kind, notification.code),
        (Kind::NonConfirmable, Code(2, 5))
    );
    assert_eq!(notification.token, token);
    assert_eq!(notification.uint(6), Some(2));
    assert_eq!(notification.text(), "22");
    // Unchanged, it still goes at pmax.
    s.poll_at(11_999);
    assert!(s.take().is_empty());
    s.poll_at(12_000);
    let again = s.one();
    assert_eq!(again.uint(6), Some(3));
    // A change to something else isn't this.
    s.client.changed(&Path::resource(3, 0, 13));
    s.poll_at(14_000);
    assert!(s.take().is_empty());
    // Reset by the server: no more.
    let mut rst = [0; 8];
    let length = Builder::new(&mut rst, Kind::Reset, coap::EMPTY, again.id, &[])
        .unwrap()
        .finish(&[])
        .unwrap();
    assert_eq!(
        s.give(&rst[..length]),
        Some(Event::ObserveCancelled(Path::resource(3303, 0, 5700)))
    );
    assert_eq!(s.client.observing(), 0);
}

#[test]
fn observe_cancelled_by_get_and_a_written_value_notifies() {
    let mut s = Server::new();
    s.registered();
    s.ask(coap::PUT, "/3303/0", &[(15, b"pmin=0")], b"");
    let (reply, _) = s.ask(coap::GET, "/3303/0", &[(6, &[]), (17, &format(FORMAT_SENML_JSON))], b"");
    assert_eq!(reply.code, Code(2, 5));
    let mut body = [0; 64];
    let length = tlv::write(tlv::Tag::Resource, 5750, b"lab", &mut body).unwrap();
    s.ask(coap::PUT, "/3303/0/5750", &[(12, &format(FORMAT_TLV))], &body[..length]);
    s.poll_at(1);
    let notification = s.one();
    assert!(
        notification.text().contains("\"vs\":\"lab\""),
        "{}",
        notification.text()
    );
    s.next_id += 1;
    let mut out = [0; 64];
    let mut b = Builder::new(&mut out, Kind::Confirmable, coap::GET, s.next_id, &reply.token).unwrap();
    b.option(6, &[1]).unwrap();
    b.path("/3303/0").unwrap();
    let length = b.finish(&[]).unwrap();
    assert_eq!(
        s.give(&out[..length]),
        Some(Event::ObserveCancelled(Path::instance(3303, 0)))
    );
    assert_eq!(s.client.observing(), 0);
}

#[test]
fn a_request_sent_twice_is_answered_twice_and_done_once() {
    let mut s = Server::new();
    s.registered();
    let mut out = [0; 64];
    let mut b = Builder::new(&mut out, Kind::Confirmable, coap::POST, 0x999, &[1]).unwrap();
    b.path("/3/0/4").unwrap();
    let length = b.finish(&[]).unwrap();
    let request = out[..length].to_vec();
    // Reboot executed once: the application hears of it the first time only.
    assert_eq!(s.give(&request), Some(Event::Executed(Path::resource(3, 0, 4))));
    let first = s.one();
    assert_eq!(s.give(&request), None);
    let second = s.one();
    assert_eq!(
        (first.id, first.code, first.token),
        (second.id, second.code, second.token)
    );
}

#[test]
fn a_separate_response_is_acked() {
    let mut s = Server::new();
    s.start();
    let register = s.one();
    let mut out = [0; 64];
    let length = Builder::new(&mut out, Kind::Acknowledgement, coap::EMPTY, register.id, &[])
        .unwrap()
        .finish(&[])
        .unwrap();
    s.give(&out[..length]);
    // Acked: nothing more is sent, however long.
    s.poll_at(100_000);
    assert!(s.take().is_empty());
    let mut b = Builder::new(&mut out, Kind::Confirmable, Code(2, 1), 0x4242, &register.token).unwrap();
    b.option(8, b"rd").unwrap();
    b.option(8, b"sep").unwrap();
    let length = b.finish(&[]).unwrap();
    assert_eq!(s.give(&out[..length]), Some(Event::Registered));
    let ack = s.one();
    assert_eq!(
        (ack.kind, ack.code, ack.id),
        (Kind::Acknowledgement, coap::EMPTY, 0x4242)
    );
    assert_eq!(s.client.location(), b"rd/sep");
}

#[test]
fn deregistration() {
    let mut s = Server::new();
    s.registered();
    let mut sent = Vec::new();
    s.client.deregister(5, &mut |b| sent.push(b.to_vec()));
    s.sent = sent;
    let delete = s.one();
    assert_eq!(delete.code, coap::DELETE);
    assert_eq!(delete.option(coap::OPTION_URI_PATH), ["rd", "Xy12"]);
    assert_eq!(s.answer(&delete, Code(2, 2), &[]), Some(Event::Deregistered));
    assert_eq!(s.client.state(), State::Deregistered);
    assert_eq!(s.client.next_deadline(), None);
}

#[test]
fn paths() {
    assert_eq!(Path::parse_text("/3303/0/5700"), Some(Path::resource(3303, 0, 5700)));
    assert_eq!(Path::parse_text("3/0"), Some(Path::instance(3, 0)));
    assert_eq!(Path::parse_text("/3/x"), None);
    assert_eq!(Path::parse_text("/1/2/3/4/5"), None);
    assert!(Path::instance(3, 0).contains(&Path::resource(3, 0, 1)));
    assert!(!Path::resource(3, 0, 1).contains(&Path::instance(3, 0)));
}
