//! PPP against packets written out here by hand, from the RFCs' layouts, as a network's end would send them.

use super::fsm::State;
use super::*;
use std::vec;
use std::vec::Vec;

type Sent = Vec<(u16, Vec<u8>)>;

fn frame(protocol: u16, payload: &[u8]) -> Vec<u8> {
    let mut out = vec![0xff, 0x03];
    out.extend_from_slice(&protocol.to_be_bytes());
    out.extend_from_slice(payload);
    out
}

fn pkt(code: u8, id: u8, data: &[u8]) -> Vec<u8> {
    let mut out = vec![code, id];
    out.extend_from_slice(&((data.len() + 4) as u16).to_be_bytes());
    out.extend_from_slice(data);
    out
}

struct Link<'a> {
    ppp: Ppp<'a>,
    now: u64,
    sent: Sent,
}

impl<'a> Link<'a> {
    fn new(config: Config<'a>) -> Self {
        let mut link = Self {
            ppp: Ppp::new(config),
            now: 0,
            sent: Vec::new(),
        };
        let mut sent = Vec::new();
        link.ppp.open(0, &mut |p, d| sent.push((p, d.to_vec())));
        link.sent = sent;
        link
    }

    fn take(&mut self) -> Sent {
        core::mem::take(&mut self.sent)
    }

    fn give(&mut self, protocol: u16, payload: &[u8]) -> Option<Vec<u8>> {
        let mut sent = Vec::new();
        let f = frame(protocol, payload);
        let ip = self
            .ppp
            .input(&f, self.now, &mut |p, d| sent.push((p, d.to_vec())))
            .map(<[u8]>::to_vec);
        self.sent.extend(sent);
        ip
    }

    fn poll_at(&mut self, now: u64) {
        self.now = now;
        let mut sent = Vec::new();
        self.ppp.poll(now, &mut |p, d| sent.push((p, d.to_vec())));
        self.sent.extend(sent);
    }

    /// The one packet of this protocol sent since last asked, as its code, id and data.
    fn sent_one(&mut self, protocol: u16) -> (u8, u8, Vec<u8>) {
        let sent = self.take();
        let mine: Vec<_> = sent.iter().filter(|(p, _)| *p == protocol).collect();
        assert_eq!(mine.len(), 1, "{protocol:04x} in {sent:02x?}");
        let d = &mine[0].1;
        assert_eq!(usize::from(u16::from_be_bytes([d[2], d[3]])), d.len());
        (d[0], d[1], d[4..].to_vec())
    }
}

const PEER_MAGIC: [u8; 4] = [0x11, 0x22, 0x33, 0x44];

fn peer_lcp_request(extra: &[u8]) -> Vec<u8> {
    let mut options = vec![LCP_ACCM, 6, 0, 0, 0, 0, LCP_MAGIC, 6];
    options.extend_from_slice(&PEER_MAGIC);
    options.extend_from_slice(&[LCP_PFC, 2, LCP_ACFC, 2]);
    options.extend_from_slice(extra);
    pkt(CONFIGURE_REQUEST, 0x40, &options)
}

/// LCP open both ways, with the other end asking for `extra` too.
fn lcp_open(link: &mut Link<'_>, extra: &[u8]) {
    let (code, id, options) = link.sent_one(PROTOCOL_LCP);
    assert_eq!(code, CONFIGURE_REQUEST);
    assert_eq!(
        &options[..6],
        &[LCP_ACCM, 6, 0, 0, 0, 0],
        "an ACCM of nothing asked for"
    );
    assert_eq!(options[6..8], [LCP_MAGIC, 6]);
    link.give(PROTOCOL_LCP, &peer_lcp_request(extra));
    let (code, ack_id, acked) = link.sent_one(PROTOCOL_LCP);
    assert_eq!((code, ack_id), (CONFIGURE_ACK, 0x40));
    assert_eq!(acked, peer_lcp_request(extra)[4..]);
    assert_eq!(link.ppp.lcp_state(), State::AckSent);
    link.give(PROTOCOL_LCP, &pkt(CONFIGURE_ACK, id, &options));
    assert_eq!(link.ppp.lcp_state(), State::Opened);
}

/// IPCP open, given 10.64.0.2 and a DNS server by Nak, as a network's end does.
fn ipcp_open(link: &mut Link<'_>) {
    let (code, id, options) = link.sent_one(PROTOCOL_IPCP);
    assert_eq!(code, CONFIGURE_REQUEST);
    assert_eq!(options, [IPCP_ADDRESS, 6, 0, 0, 0, 0, IPCP_DNS, 6, 0, 0, 0, 0]);
    link.give(
        PROTOCOL_IPCP,
        &pkt(CONFIGURE_REQUEST, 7, &[IPCP_ADDRESS, 6, 10, 64, 0, 1]),
    );
    let (code, _, _) = link.sent_one(PROTOCOL_IPCP);
    assert_eq!(code, CONFIGURE_ACK);
    let nak = [IPCP_ADDRESS, 6, 10, 64, 0, 2, IPCP_DNS, 6, 10, 64, 0, 53];
    link.give(PROTOCOL_IPCP, &pkt(CONFIGURE_NAK, id, &nak));
    let (code, id, options) = link.sent_one(PROTOCOL_IPCP);
    assert_eq!(code, CONFIGURE_REQUEST);
    assert_eq!(options, nak);
    assert_eq!(link.ppp.ipv4(), None);
    link.give(PROTOCOL_IPCP, &pkt(CONFIGURE_ACK, id, &nak));
}

#[test]
fn up_without_authentication() {
    let mut link = Link::new(Config::default());
    assert_eq!(link.ppp.phase(), Phase::Establish);
    // Before LCP's open, frames go uncompressed with every control character escaped.
    assert_eq!(link.ppp.tx_config(), TxConfig::DEFAULT);
    lcp_open(&mut link, &[]);
    assert_eq!(link.ppp.phase(), Phase::Network);
    assert_eq!(
        link.ppp.tx_config(),
        TxConfig {
            accm: 0,
            acfc: true,
            pfc: true
        }
    );
    assert_eq!(link.ppp.rx_accm(), 0);
    assert_eq!(link.ppp.magic().1, 0x1122_3344);
    ipcp_open(&mut link);
    assert_eq!(
        link.ppp.ipv4(),
        Some(Ipv4Link {
            local: Ipv4Addr::new(10, 64, 0, 2),
            peer: Ipv4Addr::new(10, 64, 0, 1),
            dns: Some(Ipv4Addr::new(10, 64, 0, 53)),
        })
    );
    assert_eq!(link.give(PROTOCOL_IPV4, &[0x45, 0, 0, 20]), Some(vec![0x45, 0, 0, 20]));
    assert_eq!(link.ppp.stats.ip_in, 1);
}

#[test]
fn ip_before_ipcp_is_dropped() {
    let mut link = Link::new(Config::default());
    assert_eq!(link.give(PROTOCOL_IPV4, &[0x45, 0, 0, 20]), None);
    lcp_open(&mut link, &[]);
    link.take();
    assert_eq!(link.give(PROTOCOL_IPV4, &[0x45, 0, 0, 20]), None);
    assert!(link.take().is_empty());
}

#[test]
fn pap_and_its_refusal() {
    let config = Config {
        user: b"hermes",
        password: b"secret",
        ..Config::default()
    };
    let mut link = Link::new(config);
    lcp_open(&mut link, &[LCP_AUTH, 4, 0xc0, 0x23]);
    assert_eq!(link.ppp.phase(), Phase::Authenticate);
    let (code, id, data) = link.sent_one(PROTOCOL_PAP);
    assert_eq!(code, 1);
    assert_eq!(data, b"\x06hermes\x06secret");
    // Nothing of IPCP until it's authenticated.
    link.give(
        PROTOCOL_IPCP,
        &pkt(CONFIGURE_REQUEST, 7, &[IPCP_ADDRESS, 6, 10, 64, 0, 1]),
    );
    assert!(link.take().is_empty());
    // An answer to some other request isn't the answer.
    link.give(PROTOCOL_PAP, &pkt(2, id.wrapping_add(1), b"\x00"));
    assert_eq!(link.ppp.phase(), Phase::Authenticate);
    // It goes again until answered.
    link.poll_at(AUTH_RESTART_MS);
    let (_, id, _) = link.sent_one(PROTOCOL_PAP);
    link.give(PROTOCOL_PAP, &pkt(2, id, b"\x00"));
    assert_eq!(link.ppp.phase(), Phase::Network);
    ipcp_open(&mut link);
    assert!(link.ppp.ipv4().is_some());

    let mut refused = Link::new(config);
    lcp_open(&mut refused, &[LCP_AUTH, 4, 0xc0, 0x23]);
    let (_, id, _) = refused.sent_one(PROTOCOL_PAP);
    refused.give(PROTOCOL_PAP, &pkt(3, id, b"\x00"));
    assert_eq!(refused.ppp.failure(), Some(Failure::Authentication));
    let (code, _, _) = refused.sent_one(PROTOCOL_LCP);
    assert_eq!(code, TERMINATE_REQUEST);
    assert_eq!(refused.ppp.phase(), Phase::Terminate);
}

#[test]
fn chap_md5() {
    let config = Config {
        user: b"hermes",
        password: b"secret",
        ..Config::default()
    };
    let mut link = Link::new(config);
    lcp_open(&mut link, &[LCP_AUTH, 5, 0xc2, 0x23, CHAP_MD5]);
    assert_eq!(link.ppp.phase(), Phase::Authenticate);
    assert!(link.take().iter().all(|(p, _)| *p != PROTOCOL_CHAP));
    let challenge = [0xde, 0xad, 0xbe, 0xef, 1, 2, 3, 4];
    let mut data = vec![challenge.len() as u8];
    data.extend_from_slice(&challenge);
    data.extend_from_slice(b"network");
    link.give(PROTOCOL_CHAP, &pkt(1, 0x33, &data));
    let (code, id, response) = link.sent_one(PROTOCOL_CHAP);
    assert_eq!((code, id), (2, 0x33));
    assert_eq!(response[0], 16);
    // RFC 1994 §4.1: MD5 over the identifier, the secret and the challenge, here worked out a second way.
    let mut joined = vec![0x33];
    joined.extend_from_slice(b"secret");
    joined.extend_from_slice(&challenge);
    assert_eq!(response[1..17], md5::md5(&[&joined]));
    assert_eq!(&response[17..], b"hermes");
    // A Success for another identifier isn't for this.
    link.give(PROTOCOL_CHAP, &pkt(3, 0x34, b""));
    assert_eq!(link.ppp.phase(), Phase::Authenticate);
    link.give(PROTOCOL_CHAP, &pkt(3, 0x33, b""));
    assert_eq!(link.ppp.phase(), Phase::Network);
    // Challenged again later, it answers again.
    link.take();
    link.give(PROTOCOL_CHAP, &pkt(1, 0x35, &data));
    assert_eq!(link.sent_one(PROTOCOL_CHAP).0, 2);
    link.give(PROTOCOL_CHAP, &pkt(4, 0x35, b""));
    assert_eq!(link.ppp.failure(), Some(Failure::Authentication));
}

#[test]
fn authentication_it_cant_do_is_naked_or_rejected() {
    let mut link = Link::new(Config {
        allow_chap: false,
        ..Config::default()
    });
    link.take();
    link.give(PROTOCOL_LCP, &peer_lcp_request(&[LCP_AUTH, 5, 0xc2, 0x23, 0x81]));
    let (code, id, options) = link.sent_one(PROTOCOL_LCP);
    assert_eq!((code, id), (CONFIGURE_NAK, 0x40));
    assert_eq!(options, [LCP_AUTH, 4, 0xc0, 0x23]);
    let mut none = Link::new(Config {
        allow_chap: false,
        allow_pap: false,
        ..Config::default()
    });
    none.take();
    none.give(PROTOCOL_LCP, &peer_lcp_request(&[LCP_AUTH, 4, 0xc0, 0x23]));
    let (code, _, options) = none.sent_one(PROTOCOL_LCP);
    assert_eq!(code, CONFIGURE_REJECT);
    assert_eq!(options, [LCP_AUTH, 4, 0xc0, 0x23]);
    assert_eq!(none.ppp.lcp_state(), State::ReqSent);
}

#[test]
fn unknown_options_are_rejected_and_a_small_mru_naked() {
    let mut link = Link::new(Config::default());
    link.take();
    // Quality-Protocol, which isn't here.
    link.give(PROTOCOL_LCP, &peer_lcp_request(&[4, 6, 0xc0, 0x25, 0, 0]));
    let (code, _, options) = link.sent_one(PROTOCOL_LCP);
    assert_eq!(code, CONFIGURE_REJECT);
    assert_eq!(options, [4, 6, 0xc0, 0x25, 0, 0]);
    link.give(PROTOCOL_LCP, &peer_lcp_request(&[LCP_MRU, 4, 0, 64]));
    let (code, _, options) = link.sent_one(PROTOCOL_LCP);
    assert_eq!(code, CONFIGURE_NAK);
    assert_eq!(options, [LCP_MRU, 4, 0, 128]);
    link.give(PROTOCOL_LCP, &peer_lcp_request(&[LCP_MRU, 4, 0x02, 0x40]));
    assert_eq!(link.sent_one(PROTOCOL_LCP).0, CONFIGURE_ACK);
    assert_eq!(link.ppp.peer_mru(), 576);
}

#[test]
fn naks_and_rejects_of_this_ends_request() {
    let mut link = Link::new(Config {
        mru: 1000,
        ..Config::default()
    });
    let (_, id, options) = link.sent_one(PROTOCOL_LCP);
    assert_eq!(&options[..4], &[LCP_MRU, 4, 0x03, 0xe8]);
    // Its ACCM naked to more, and its magic number rejected.
    link.give(PROTOCOL_LCP, &pkt(CONFIGURE_NAK, id, &[LCP_ACCM, 6, 0, 0x0a, 0, 0]));
    let (_, id, options) = link.sent_one(PROTOCOL_LCP);
    assert_eq!(&options[4..10], &[LCP_ACCM, 6, 0, 0x0a, 0, 0]);
    link.give(PROTOCOL_LCP, &pkt(CONFIGURE_REJECT, id, &[LCP_MAGIC, 6, 0, 0, 0, 0]));
    let (_, id, options) = link.sent_one(PROTOCOL_LCP);
    assert_eq!(options, [LCP_MRU, 4, 0x03, 0xe8, LCP_ACCM, 6, 0, 0x0a, 0, 0]);
    // A Nak for a request that's been replaced is old news.
    link.give(
        PROTOCOL_LCP,
        &pkt(CONFIGURE_NAK, id.wrapping_sub(1), &[LCP_MRU, 4, 0, 200]),
    );
    assert!(link.take().is_empty());
    link.give(PROTOCOL_LCP, &pkt(CONFIGURE_ACK, id, &options));
    assert_eq!(link.ppp.lcp_state(), State::AckRcvd);
    link.give(PROTOCOL_LCP, &peer_lcp_request(&[]));
    assert_eq!(link.ppp.lcp_state(), State::Opened);
    assert_eq!(link.ppp.rx_accm(), 0x000a_0000);
}

#[test]
fn an_ack_must_be_of_exactly_what_was_asked() {
    let mut link = Link::new(Config::default());
    let (_, id, options) = link.sent_one(PROTOCOL_LCP);
    link.give(PROTOCOL_LCP, &peer_lcp_request(&[]));
    link.take();
    let mut changed = options.clone();
    changed[9] ^= 1;
    link.give(PROTOCOL_LCP, &pkt(CONFIGURE_ACK, id, &changed));
    link.give(PROTOCOL_LCP, &pkt(CONFIGURE_ACK, id.wrapping_add(1), &options));
    link.give(PROTOCOL_LCP, &pkt(CONFIGURE_ACK, id, &options[..6]));
    assert_eq!(link.ppp.lcp_state(), State::AckSent);
    link.give(PROTOCOL_LCP, &pkt(CONFIGURE_ACK, id, &options));
    assert_eq!(link.ppp.lcp_state(), State::Opened);
}

#[test]
fn a_looped_back_magic_number_is_naked() {
    let mut link = Link::new(Config::default());
    let (_, _, options) = link.sent_one(PROTOCOL_LCP);
    let ours = options[8..12].to_vec();
    let mut looped = vec![LCP_MAGIC, 6];
    looped.extend_from_slice(&ours);
    link.give(PROTOCOL_LCP, &pkt(CONFIGURE_REQUEST, 9, &looped));
    let (code, _, nak) = link.sent_one(PROTOCOL_LCP);
    assert_eq!(code, CONFIGURE_NAK);
    assert_eq!(nak[..2], [LCP_MAGIC, 6]);
    assert_ne!(nak[2..], ours[..]);
    assert_ne!(
        link.ppp.magic().0.to_be_bytes()[..],
        ours[..],
        "this end picks another too"
    );
}

#[test]
fn malformed_packets_change_nothing() {
    let mut link = Link::new(Config::default());
    link.take();
    for bad in [
        vec![CONFIGURE_REQUEST, 1, 0, 8, LCP_MAGIC, 0, 1, 2],
        vec![CONFIGURE_REQUEST, 1, 0, 8, LCP_MAGIC, 9, 1, 2],
        vec![CONFIGURE_REQUEST, 1, 0, 40, 1, 2],
        vec![CONFIGURE_REQUEST, 1],
    ] {
        link.give(PROTOCOL_LCP, &bad);
        assert!(link.take().is_empty(), "{bad:02x?}");
        assert_eq!(link.ppp.lcp_state(), State::ReqSent);
    }
    // Padding after the length is ignored, though.
    let mut padded = peer_lcp_request(&[]);
    padded.extend_from_slice(&[0, 0, 0]);
    link.give(PROTOCOL_LCP, &padded);
    assert_eq!(link.sent_one(PROTOCOL_LCP).0, CONFIGURE_ACK);
}

#[test]
fn echoes_both_ways_and_a_dead_link() {
    let mut link = Link::new(Config {
        echo_interval_ms: 1000,
        echo_failures: 2,
        ..Config::default()
    });
    lcp_open(&mut link, &[]);
    link.take();
    link.give(
        PROTOCOL_LCP,
        &pkt(ECHO_REQUEST, 5, &[0x11, 0x22, 0x33, 0x44, b'h', b'i']),
    );
    let (code, id, data) = link.sent_one(PROTOCOL_LCP);
    assert_eq!((code, id), (ECHO_REPLY, 5));
    assert_eq!(data[..4], link.ppp.magic().0.to_be_bytes());
    assert_eq!(&data[4..], b"hi");
    link.poll_at(1000);
    let (code, id, _) = link.sent_one(PROTOCOL_LCP);
    assert_eq!(code, ECHO_REQUEST);
    link.give(PROTOCOL_LCP, &pkt(ECHO_REPLY, id, &PEER_MAGIC));
    assert_eq!(link.ppp.stats.echo_replies, 1);
    // An echo of this end's own magic number is a loop, not an answer.
    link.poll_at(2000);
    let (_, id, _) = link.sent_one(PROTOCOL_LCP);
    link.give(PROTOCOL_LCP, &pkt(ECHO_REPLY, id, &link.ppp.magic().0.to_be_bytes()));
    assert_eq!(link.ppp.stats.echo_replies, 1);
    link.poll_at(3000);
    link.take();
    link.poll_at(4000);
    assert_eq!(link.ppp.failure(), Some(Failure::Echo));
    assert_eq!(link.sent_one(PROTOCOL_LCP).0, TERMINATE_REQUEST);
}

#[test]
fn terminated_by_the_other_end() {
    let mut link = Link::new(Config::default());
    lcp_open(&mut link, &[]);
    ipcp_open(&mut link);
    link.take();
    link.give(PROTOCOL_LCP, &pkt(TERMINATE_REQUEST, 0x77, b""));
    let (code, id, _) = link.sent_one(PROTOCOL_LCP);
    assert_eq!((code, id), (TERMINATE_ACK, 0x77));
    assert_eq!(link.ppp.ipv4(), None);
    assert_eq!(link.ppp.phase(), Phase::Terminate);
    assert_eq!(link.ppp.failure(), Some(Failure::Terminated));
    assert_eq!(link.give(PROTOCOL_IPV4, &[0x45]), None);
    let at = link.ppp.next_deadline().unwrap();
    link.poll_at(at);
    assert_eq!(link.ppp.phase(), Phase::Dead);
    assert_eq!(link.ppp.lcp_state(), State::Stopped);
}

#[test]
fn closing_from_this_end() {
    let mut link = Link::new(Config::default());
    lcp_open(&mut link, &[]);
    ipcp_open(&mut link);
    link.take();
    let mut sent = Vec::new();
    link.ppp.close(0, &mut |p, d| sent.push((p, d.to_vec())));
    link.sent = sent;
    assert_eq!(link.ppp.ipv4(), None);
    let (code, id, _) = link.sent_one(PROTOCOL_LCP);
    assert_eq!(code, TERMINATE_REQUEST);
    link.give(PROTOCOL_LCP, &pkt(TERMINATE_ACK, id, b""));
    assert_eq!(link.ppp.phase(), Phase::Dead);
    assert_eq!(link.ppp.failure(), None);
}

#[test]
fn protocols_it_hasnt_got_are_rejected_once_open() {
    let mut link = Link::new(Config::default());
    let request = link.take();
    link.give(0x0057, &[0x60, 0, 0, 0]);
    assert!(link.take().is_empty(), "nothing before LCP's open");
    link.sent = request;
    lcp_open(&mut link, &[]);
    link.take();
    link.give(0x0057, &[0x60, 0, 0, 0]);
    let (code, _, data) = link.sent_one(PROTOCOL_LCP);
    assert_eq!(code, PROTOCOL_REJECT);
    assert_eq!(data, [0x00, 0x57, 0x60, 0, 0, 0]);
    // An LCP code it doesn't know is a Code-Reject.
    link.give(PROTOCOL_LCP, &pkt(0x42, 3, b"x"));
    let (code, _, data) = link.sent_one(PROTOCOL_LCP);
    assert_eq!(code, CODE_REJECT);
    assert_eq!(data, [0x42, 3, 0, 5, b'x']);
}

#[test]
fn ipcp_rejected_by_the_other_end() {
    let mut link = Link::new(Config::default());
    lcp_open(&mut link, &[]);
    link.take();
    link.give(PROTOCOL_LCP, &pkt(PROTOCOL_REJECT, 1, &[0x80, 0x21, 1, 1, 0, 4]));
    assert_eq!(link.ppp.ipcp_state(), State::Stopped);
    assert_eq!(link.ppp.lcp_state(), State::Opened);
}

#[test]
fn no_answer_at_all_gives_up() {
    let mut link = Link::new(Config::default());
    let mut requests = 1;
    link.take();
    while let Some(at) = link.ppp.next_deadline() {
        link.poll_at(at);
        requests += link.take().len();
    }
    // The first and nine more, and then the tenth expiry finishes it.
    assert_eq!(requests, usize::from(fsm::MAX_CONFIGURE));
    assert_eq!(link.ppp.failure(), Some(Failure::Negotiation));
    assert_eq!(link.ppp.phase(), Phase::Dead);
}

#[test]
fn a_dns_server_refused_is_no_dns_server() {
    let mut link = Link::new(Config::default());
    lcp_open(&mut link, &[]);
    let (_, id, _) = link.sent_one(PROTOCOL_IPCP);
    link.give(
        PROTOCOL_IPCP,
        &pkt(CONFIGURE_REQUEST, 7, &[IPCP_ADDRESS, 6, 10, 64, 0, 1]),
    );
    link.give(PROTOCOL_IPCP, &pkt(CONFIGURE_REJECT, id, &[IPCP_DNS, 6, 0, 0, 0, 0]));
    let sent = link.take();
    let (_, request) = sent
        .iter()
        .rfind(|(p, d)| *p == PROTOCOL_IPCP && d[0] == CONFIGURE_REQUEST)
        .unwrap();
    assert_eq!(request[4..], [IPCP_ADDRESS, 6, 0, 0, 0, 0]);
    link.give(
        PROTOCOL_IPCP,
        &pkt(CONFIGURE_NAK, request[1], &[IPCP_ADDRESS, 6, 10, 64, 0, 9]),
    );
    let (_, id, options) = link.sent_one(PROTOCOL_IPCP);
    link.give(PROTOCOL_IPCP, &pkt(CONFIGURE_ACK, id, &options));
    assert_eq!(link.ppp.ipv4().unwrap().dns, None);
    assert_eq!(link.ppp.ipv4().unwrap().local, Ipv4Addr::new(10, 64, 0, 9));
}
