//! Mesh against the Mesh Profile specification's sample data, section 8, and nodes on a simulated advertising
//! bearer: provisioning, configuration, relaying, segmentation, and each protection with what defeats it.
//! kernel/crypto's AES, AES-CMAC and P-256 are the cryptography.

use super::access::{model, op, status};
use super::crypto::*;
use super::prov::{self, ProvCrypto, ProvData};
use super::transport::{self, Key};
use super::*;
use std::vec::Vec;

const C: Crypto = Crypto {
    aes: hermes_crypto::aes::encrypt_block,
    cmac: hermes_crypto::cmac::aes_cmac,
};

std::thread_local! {
    static SEED: core::cell::Cell<u64> = const { core::cell::Cell::new(0x9e37_79b9_7f4a_7c15) };
}

fn random(out: &mut [u8]) {
    SEED.with(|s| {
        for b in out.iter_mut() {
            let mut x = s.get();
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            s.set(x);
            *b = (x >> 24) as u8;
        }
    });
}

const PC: ProvCrypto = ProvCrypto {
    mesh: C,
    public_key: hermes_crypto::p256::ecdh_public_key,
    dh: hermes_crypto::p256::ecdh,
    random,
};

fn hex(s: &str) -> Vec<u8> {
    let s: std::string::String = s.split_whitespace().collect();
    (0..s.len() / 2)
        .map(|i| u8::from_str_radix(&s[2 * i..2 * i + 2], 16).unwrap())
        .collect()
}

fn h16(s: &str) -> [u8; 16] {
    hex(s).try_into().unwrap()
}

// Section 8.1 and 8.2: the toolbox and the keys.

#[test]
fn s1_k1_k2_k3_and_k4_are_the_specifications() {
    // 8.1.1 to 8.1.6.
    assert_eq!(C.s1(b"test"), h16("b73cefbd641ef2ea598c2b6efb62f79c"));
    assert_eq!(
        C.k1(&hex("3216d1509884b533248541792b877f98"), &C.s1(b"salt"), &C.s1(b"info")),
        h16("f6ed15a8934afbe7d83e8dcb57fcf5d7")
    );
    let n = h16("f7a2a44f8e8a8029064f173ddc1e2b00");
    let (nid, enc, privacy) = C.k2(&n, &[0]);
    assert_eq!(nid, 0x7f);
    assert_eq!(enc, h16("9f589181a0f50de73c8070c7a6d27f46"));
    assert_eq!(privacy, h16("4c715bd4a64b938f99b453351653124f"));
    // The friendship credentials' P, which nothing here sends with, but k2 takes.
    let (nid, enc, privacy) = C.k2(&n, &hex("010203040506070809"));
    assert_eq!(nid, 0x73);
    assert_eq!(enc, h16("11efec0642774992510fb5929646df49"));
    assert_eq!(privacy, h16("d4d7cc0dfa772d836a8df9df5510d7a7"));
    assert_eq!(C.k3(&n).to_vec(), hex("ff046958233db014"));
    assert_eq!(C.k4(&h16("3216d1509884b533248541792b877f98")), 0x38);
}

#[test]
fn a_network_keys_material_is_the_specifications() {
    // 8.2.1 to 8.2.6.
    assert_eq!(C.k4(&h16("63964771734fbd76e3b40519d1d94a48")), 0x26);
    let net = h16("7dd7364cd842ad18c17c2b820c84c3d6");
    let k = NetKeys::derive(&C, &net);
    assert_eq!(k.nid, 0x68);
    assert_eq!(k.encryption, h16("0953fa93e7caac9638f58820220a398e"));
    assert_eq!(k.privacy, h16("8b84eedec100067d670971dd2aa700cf"));
    assert_eq!(k.network_id.to_vec(), hex("3ecaff672f673370"));
    assert_eq!(k.beacon, h16("5423d967da639a99cb02231a83f7d254"));
    assert_eq!(
        C.k1(&net, &C.s1(b"nkik"), b"id128\x01"),
        h16("84396c435ac48560b5965385253e210c")
    );
}

fn sample_keys() -> NetKeys {
    NetKeys::derive(&C, &h16("7dd7364cd842ad18c17c2b820c84c3d6"))
}

const SAMPLE_IV: u32 = 0x1234_5678;

fn pdu(ctl: bool, ttl: u8, seq: u32, src: u16, dst: u16, transport: &str) -> net::NetPdu {
    net::NetPdu {
        ctl,
        ttl,
        seq,
        src,
        dst,
        transport: Buf::from_slice(&hex(transport)).unwrap(),
    }
}

#[test]
fn network_pdus_are_the_specifications_both_ways() {
    let k = sample_keys();
    // 8.3.1, a control message with a 64-bit NetMIC; 8.3.6's two segments; 8.3.7, a Segment Acknowledgment relayed.
    let cases = [
        (
            pdu(true, 0, 0x000001, 0x1201, 0xfffd, "034b50057e400000010000"),
            "68eca487516765b5e5bfdacbaf6cb7fb6bff871f035444ce83a670df",
        ),
        (
            pdu(false, 4, 0x3129ab, 0x0003, 0x1201, "8026ac01ee9dddfd2169326d23f3afdf"),
            "68cab5c5348a230afba8c63d4e686364979deaf4fd40961145939cda0e",
        ),
        (
            pdu(false, 4, 0x3129ac, 0x0003, 0x1201, "8026ac21cfdc18c52fdef772e0e17308"),
            "681615b5dd4a846cae0c032bf0746f44f1b8cc8ce5edc57e55beed49c0",
        ),
        (
            pdu(true, 0x0b, 0x014835, 0x2345, 0x0003, "00a6ac00000002"),
            "68e476b5579c980d0d730f94d7f3509df987bb417eb7c05f",
        ),
    ];
    for (p, wire) in cases {
        let encoded = net::encode(&C, &k, SAMPLE_IV, &p).unwrap();
        assert_eq!(encoded.as_slice(), hex(wire).as_slice(), "{p:?}");
        let (decoded, iv) = net::decode(&C, &k, SAMPLE_IV, &hex(wire)).unwrap();
        assert_eq!((decoded, iv), (p, SAMPLE_IV));
    }
    // 8.3.7's acknowledgment, taken apart.
    assert_eq!(
        transport::Lower::parse(true, &hex("00a6ac00000002")),
        Some(transport::Lower::Ack {
            obo: true,
            seq_zero: 0x09ab,
            block: 2
        })
    );
}

#[test]
fn a_segmented_device_key_message_is_the_specifications() {
    // 8.3.6: Config AppKey Add under the device key, its two segments as above.
    let dev = Key::Device(h16("9d6dd0e96eb25dc19a40ed9914f8f03f"));
    let access = hex("0056341263964771734fbd76e3b40519d1d94a48");
    let upper = transport::seal(&C, &dev, 0x3129ab, 0x0003, 0x1201, SAMPLE_IV, &access).unwrap();
    assert_eq!(
        upper.as_slice(),
        hex("ee9dddfd2169326d23f3afdfcfdc18c52fdef772e0e17308").as_slice()
    );
    assert_eq!(
        transport::segment(false, 0, 0x09ab, 0, upper.as_slice()).as_slice(),
        hex("8026ac01ee9dddfd2169326d23f3afdf").as_slice()
    );
    assert_eq!(
        transport::segment(false, 0, 0x09ab, 1, upper.as_slice()).as_slice(),
        hex("8026ac21cfdc18c52fdef772e0e17308").as_slice()
    );
    let opened = transport::open(&C, &dev, false, 0x3129ab, 0x0003, 0x1201, SAMPLE_IV, upper.as_slice());
    assert_eq!(opened.unwrap().as_slice(), access.as_slice());
    // SeqAuth from the second segment's SEQ.
    assert_eq!(transport::seq_auth(0x3129ac, 0x09ab), 0x3129ab);
    // AppKey Add's indexes: 8.3.6's 0x456 and 0x123.
    assert_eq!(access::unpack_indexes(&access[1..4]), (0x456, 0x123));
    assert_eq!(access::pack_indexes(0x456, 0x123).to_vec(), access[1..4].to_vec());
}

#[test]
fn an_application_key_message_with_additional_data_is_the_specifications() {
    // 8.3.22: to a virtual address, its label UUID the CCM's additional data, under an application key, at the IV
    // index before. Virtual addresses aren't taken here, but the CCM's additional data is this.
    let key = h16("63964771734fbd76e3b40519d1d94a48");
    let nonce: [u8; 13] = hex("010007080b1234b52912345677").try_into().unwrap();
    assert_eq!(
        access_nonce(NONCE_APPLICATION, false, 0x07080b, 0x1234, 0xb529, 0x1234_5677),
        nonce
    );
    let label = hex("0073e7e4d8b9440faf8415df4c56c0e1");
    let mut data = hex("d50a0048656c6c6f");
    let mut mic = [0u8; 4];
    C.ccm_seal(&key, &nonce, &label, &mut data, &mut mic);
    assert_eq!(data, hex("3871b904d4315263"));
    assert_eq!(mic.to_vec(), hex("16ca48a0"));
    assert!(C.ccm_open(&key, &nonce, &label, &mut data, &mic));
    assert_eq!(data, hex("d50a0048656c6c6f"));
    let k = sample_keys();
    let p = pdu(false, 3, 0x07080b, 0x1234, 0xb529, "663871b904d431526316ca48a0");
    assert_eq!(
        net::encode(&C, &k, 0x1234_5677, &p).unwrap().as_slice(),
        hex("e8d85caecef1e3ed31f3fdcf88a411135fea55df730b6b28e255").as_slice()
    );
    // A node at 0x12345678 takes it by its IVI as the IV index before.
    let wire = hex("e8d85caecef1e3ed31f3fdcf88a411135fea55df730b6b28e255");
    assert_eq!(net::decode(&C, &k, 0x1234_5678, &wire).map(|d| d.1), Some(0x1234_5677));
}

#[test]
fn the_secure_network_beacons_authentication_is_the_specifications() {
    // 8.4.3.
    let auth = beacon_auth(&C, &sample_keys(), 0, SAMPLE_IV);
    assert_eq!(auth.to_vec(), hex("8ea261582f364f6f"));
}

#[test]
fn cmac_over_a_given_aes_is_kernel_cryptos() {
    // RFC 4493's key, and messages of every length about its blocks.
    let key = h16("2b7e151628aed2a6abf7158809cf4f3c");
    assert_eq!(cmac_with(C.aes, &key, &[]), h16("bb1d6929e95937287fa37d129b756746"));
    let m: Vec<u8> = (0..70u8).map(|i| i.wrapping_mul(37)).collect();
    for len in 0..m.len() {
        assert_eq!(
            cmac_with(C.aes, &key, &m[..len]),
            hermes_crypto::cmac::aes_cmac(&key, &m[..len]),
            "{len}"
        );
    }
}

#[test]
fn the_fcs_is_ts_27_010s() {
    // TS 27.010's own example, 07.10's: address 0x03, control 0x3f, length 0x01.
    assert_eq!(fcs(&[0x03, 0x3f, 0x01]), 0x1c);
}

#[test]
fn a_bad_mic_a_bad_byte_or_another_nid_is_refused() {
    let k = sample_keys();
    let wire = hex("68eca487516765b5e5bfdacbaf6cb7fb6bff871f035444ce83a670df");
    assert!(net::decode(&C, &k, SAMPLE_IV, &wire).is_some());
    for i in 7..wire.len() {
        let mut w = wire.clone();
        w[i] ^= 0x10;
        assert!(net::decode(&C, &k, SAMPLE_IV, &w).is_none(), "byte {i}");
    }
    let mut w = wire.clone();
    w[0] ^= 0x01;
    assert!(net::decode(&C, &k, SAMPLE_IV, &w).is_none());
    // Another network's key.
    let other = NetKeys::derive(&C, &h16("f7a2a44f8e8a8029064f173ddc1e2b00"));
    assert!(net::decode(&C, &other, SAMPLE_IV, &wire).is_none());
}

#[test]
fn the_replay_list_takes_only_newer_and_the_cache_only_new() {
    let mut rpl: net::Rpl<2> = net::Rpl::new();
    // Checking takes nothing: only what's updated, once it's been taken, counts.
    assert!(rpl.check(1, 5, 10));
    assert!(rpl.check(1, 5, 10));
    rpl.update(1, 5, 10, None);
    assert!(!rpl.check(1, 5, 10));
    assert!(!rpl.check(1, 5, 9));
    assert!(rpl.check(1, 5, 11));
    assert!(!rpl.check(1, 4, 100));
    assert!(rpl.check(1, 6, 0));
    // A segmented message's SeqAuth, kept beside the SEQ, and forgotten at the next IV index.
    rpl.update(1, 5, 20, Some(12));
    assert_eq!(rpl.last_seg(1, 5), Some(12));
    rpl.update(1, 5, 30, None);
    assert_eq!(rpl.last_seg(1, 5), Some(12));
    rpl.update(1, 6, 1, None);
    assert_eq!(rpl.last_seg(1, 6), None);
    assert!(rpl.check(2, 0, 0));
    rpl.update(2, 0, 0, None);
    // Full: a third source isn't taken.
    assert!(!rpl.check(3, 0, 0));
    let mut cache: net::Cache<2> = net::Cache::new();
    assert!(!cache.check_and_add(1, 1));
    assert!(cache.check_and_add(1, 1));
    assert!(!cache.check_and_add(1, 2));
    assert!(!cache.check_and_add(1, 3));
    // Forgotten, in a cache of two.
    assert!(!cache.check_and_add(1, 1));
}

// Nodes on a simulated advertising bearer.

const NODE_MODELS: &[u16] = &[model::CFG_SRV, model::HEALTH_SRV, model::ONOFF_SRV, model::ONOFF_CLI];
const PROV_MODELS: &[u16] = &[model::CFG_SRV, model::CFG_CLI, model::HEALTH_SRV, model::ONOFF_CLI];

fn config(models: &'static [u16], static_oob: Option<[u8; 16]>) -> Config {
    Config {
        crypto: Some(PC),
        cid: 0x05f1,
        pid: 1,
        vid: 2,
        models,
        relay: true,
        static_oob,
    }
}

const NET_KEY: [u8; 16] = [0x11; 16];
const APP_KEY: [u8; 16] = [0x22; 16];

/// Nodes, each hearing those it's next to, in steps of virtual time, every advertisement lost with some odds.
struct Air {
    nodes: Vec<Mesh>,
    near: Vec<Vec<bool>>,
    now: u32,
    loss: u32,
    lost: u64,
    /// Each node's events, as they came.
    events: Vec<Vec<Event>>,
    /// What each node sent, every transmission, for a test to count or replay.
    sent: Vec<Vec<AdData>>,
}

impl Air {
    fn new(nodes: Vec<Mesh>) -> Self {
        let n = nodes.len();
        Self {
            nodes,
            near: (0..n).map(|i| (0..n).map(|j| i != j).collect()).collect(),
            now: 1000,
            loss: 0,
            lost: 0,
            events: (0..n).map(|_| Vec::new()).collect(),
            sent: (0..n).map(|_| Vec::new()).collect(),
        }
    }

    fn lose(&mut self) -> bool {
        if self.loss == 0 {
            return false;
        }
        let mut b = [0u8; 4];
        random(&mut b);
        u32::from_le_bytes(b) % 100 < self.loss
    }

    fn run(&mut self, ms: u32) {
        let end = self.now + ms;
        while self.now < end {
            self.now += 5;
            for i in 0..self.nodes.len() {
                self.nodes[i].tick(self.now);
                while let Some(adv) = self.nodes[i].take_adv() {
                    for _ in 0..adv.transmits {
                        self.sent[i].push(adv.data);
                        for j in 0..self.nodes.len() {
                            if !self.near[i][j] {
                                continue;
                            }
                            if self.lose() {
                                self.lost += 1;
                                continue;
                            }
                            self.nodes[j].received(adv.data.as_slice(), self.now);
                        }
                    }
                }
                while let Some(e) = self.nodes[i].take_event() {
                    self.events[i].push(e);
                }
            }
        }
    }

    fn run_until(&mut self, limit_ms: u32, mut done: impl FnMut(&Self) -> bool) -> bool {
        let end = self.now + limit_ms;
        while self.now < end {
            self.run(10);
            if done(self) {
                return true;
            }
        }
        false
    }

    fn saw(&self, i: usize, f: impl Fn(&Event) -> bool) -> bool {
        self.events[i].iter().any(f)
    }

    fn count(&self, i: usize, f: impl Fn(&Event) -> bool) -> usize {
        self.events[i].iter().filter(|e| f(e)).count()
    }
}

fn uuid(n: u8) -> [u8; 16] {
    [n; 16]
}

/// A provisioner at 0x0001, provisioned by itself, with an application key, and its OnOff Client bound to it.
fn provisioner() -> Mesh {
    let mut m = Mesh::new(config(PROV_MODELS, None));
    let data = ProvData {
        net_key: NET_KEY,
        key_index: 0,
        flags: 0,
        iv_index: 0x0102_0304,
        address: 1,
    };
    assert!(m.provision(data, [0x33; 16], 0));
    assert_eq!(m.app_key_add(0, 0, APP_KEY), status::SUCCESS);
    assert_eq!(m.bind(model::ONOFF_CLI, 0), status::SUCCESS);
    m
}

fn device(n: u8) -> Mesh {
    let mut m = Mesh::new(config(NODE_MODELS, None));
    m.prov_enable(uuid(n), 0);
    m
}

/// Provisions node `i` from node 0 over PB-ADV.
fn provision(air: &mut Air, i: usize) -> u16 {
    let u = air.nodes[i].uuid();
    assert!(air.run_until(8000, |a| a.saw(0, |e| *e == Event::UnprovisionedBeacon { uuid: u })));
    let now = air.now;
    assert!(air.nodes[0].provision_adv(u, 0x1000 + i as u32, now));
    assert!(
        air.run_until(60_000, |a| a.saw(i, |e| matches!(e, Event::Provisioned { .. }))
            && a.saw(0, |e| matches!(e, Event::NodeAdded { .. }))),
        "{:?} {:?}",
        air.events[0],
        air.events[i]
    );
    let address = air.nodes[i].address();
    assert!(air.events[0].contains(&Event::NodeAdded { address, elements: 1 }));
    assert_eq!(air.nodes[0].node(address).unwrap().dev_key, air.nodes[i].dev_key);
    address
}

fn config_status(air: &mut Air, from: u16, opcode: u16) -> u8 {
    let mut got = None;
    air.run_until(20_000, |a| {
        got = a.events[0].iter().rev().find_map(|e| match *e {
            Event::ConfigStatus { src, opcode: o, status } if src == from && o == opcode => Some(status),
            _ => None,
        });
        got.is_some()
    });
    got.unwrap_or_else(|| panic!("no status {opcode:#06x} from {from:#06x}: {:?}", air.events[0]))
}

/// Gives node `addr` the application key and binds its OnOff Server to it, from node 0.
fn configure(air: &mut Air, addr: u16) {
    assert!(air.nodes[0].cfg_app_key_add(addr, 0, 0, &APP_KEY));
    assert_eq!(config_status(air, addr, op::APP_KEY_STATUS), status::SUCCESS);
    air.run(1000);
    assert!(air.nodes[0].cfg_mod_app_bind(addr, addr, 0, model::ONOFF_SRV));
    assert_eq!(config_status(air, addr, op::MOD_APP_STATUS), status::SUCCESS);
}

#[test]
fn a_provisioner_provisions_configures_and_switches_a_node() {
    let mut air = Air::new(std::vec![provisioner(), device(7)]);
    let addr = provision(&mut air, 1);
    assert_eq!(addr, 2);
    // AppKey Add is segmented, two segments, acknowledged; Composition Data Status comes back in three.
    configure(&mut air, addr);
    assert!(air.nodes[0].cfg_comp_data_get(addr));
    assert_eq!(config_status(&mut air, addr, op::COMP_DATA_STATUS), status::SUCCESS);
    let comp = air.nodes[0].composition().unwrap();
    assert_eq!(comp.0, addr);
    assert_eq!(comp.1, air.nodes[1].composition_data().as_slice());
    // Binding the Configuration Server is refused.
    assert!(air.nodes[0].cfg_mod_app_bind(addr, addr, 0, model::CFG_SRV));
    air.run(100);
    assert_eq!(config_status(&mut air, addr, op::MOD_APP_STATUS), status::CANNOT_BIND);
    // Generic OnOff Set, acknowledged, and its status.
    assert!(air.nodes[0].onoff_set(addr, true, 1, true));
    assert!(air.run_until(5000, |a| a.saw(0, |e| *e == Event::OnOffStatus { src: addr, on: true })));
    assert!(air.nodes[1].onoff());
    assert!(air.saw(1, |e| *e == Event::OnOffSet { src: 1, on: true }));
    // The same TID again within 6 s isn't done again, but is answered.
    air.nodes[1].onoff = false;
    assert!(air.nodes[0].onoff_set(addr, true, 1, true));
    air.run(2000);
    assert!(!air.nodes[1].onoff());
    assert_eq!(air.count(1, |e| matches!(e, Event::OnOffSet { .. })), 1);
    assert!(air.nodes[0].onoff_set(addr, false, 2, false));
    air.run(2000);
    assert_eq!(air.count(1, |e| matches!(e, Event::OnOffSet { .. })), 2);
}

#[test]
fn provisioning_and_configuration_get_through_a_lossy_air() {
    let mut air = Air::new(std::vec![provisioner(), device(9)]);
    air.loss = 30;
    let addr = provision(&mut air, 1);
    configure(&mut air, addr);
    assert!(air.nodes[0].cfg_comp_data_get(addr));
    assert_eq!(config_status(&mut air, addr, op::COMP_DATA_STATUS), status::SUCCESS);
    assert!(air.lost > 20, "{}", air.lost);
}

#[test]
fn a_wrong_static_oob_value_fails_the_confirmation() {
    let mut p = Mesh::new(config(PROV_MODELS, Some([1; 16])));
    let data = ProvData {
        net_key: NET_KEY,
        key_index: 0,
        flags: 0,
        iv_index: 0,
        address: 1,
    };
    assert!(p.provision(data, [0; 16], 0));
    let mut d = Mesh::new(config(NODE_MODELS, Some([2; 16])));
    d.prov_enable(uuid(3), 0);
    let mut air = Air::new(std::vec![p, d]);
    let now = air.now;
    assert!(air.nodes[0].provision_adv(uuid(3), 77, now));
    assert!(
        air.run_until(30_000, |a| a.saw(0, |e| matches!(e, Event::ProvisioningFailed { .. }))
            || a.saw(1, |e| matches!(e, Event::ProvisioningFailed { .. })))
    );
    air.run(3000);
    assert!(!air.nodes[1].is_provisioned());
    assert!(air.saw(1, |e| *e
        == Event::ProvisioningFailed {
            reason: prov::error::CONFIRMATION_FAILED
        }));
    // The same value both ends: it goes.
    let mut p = Mesh::new(config(PROV_MODELS, Some([1; 16])));
    assert!(p.provision(data, [0; 16], 0));
    let mut d = Mesh::new(config(NODE_MODELS, Some([1; 16])));
    d.prov_enable(uuid(3), 0);
    let mut air = Air::new(std::vec![p, d]);
    let now = air.now;
    assert!(air.nodes[0].provision_adv(uuid(3), 78, now));
    assert!(air.run_until(30_000, |a| a.nodes[1].is_provisioned()));
}

/// A device's session, driven by hand: what a provisioner that misbehaves gets.
fn device_session() -> prov::Session {
    let mut s = prov::Session::device(prov::capabilities(1, false), [0; 16]);
    assert_eq!(s.received(&PC, &[prov::pdu::INVITE, 0]), prov::Outcome::Continue);
    assert_eq!(s.take().unwrap().as_slice()[0], prov::pdu::CAPABILITIES);
    assert_eq!(
        s.received(&PC, &[prov::pdu::START, 0, 0, 0, 0, 0]),
        prov::Outcome::Continue
    );
    s
}

/// A provisioner's public key, from a secret of its own, as a Public Key PDU.
fn provisioner_key() -> [u8; 65] {
    let pk = hermes_crypto::p256::ecdh_public_key(&[5; 32]).unwrap();
    let mut msg = [prov::pdu::PUBLIC_KEY; 65];
    msg[1..].copy_from_slice(&pk);
    msg
}

#[test]
fn a_device_refuses_its_own_key_or_confirmation_reflected() {
    // A provisioner can't know the device's key or confirmation unless it reflects them; one made to, by running
    // the device's session twice from the same random numbers, is refused.
    let seed = 0x1234_5678_9abc_def0;
    SEED.with(|s| s.set(seed));
    let mut a = device_session();
    assert_eq!(a.received(&PC, &provisioner_key()), prov::Outcome::Continue);
    let device_key = a.take().unwrap();
    assert_eq!(a.received(&PC, &[prov::pdu::CONFIRMATION; 17]), prov::Outcome::Continue);
    let device_conf = a.take().unwrap();
    // Its own key back.
    SEED.with(|s| s.set(seed));
    let mut b = device_session();
    assert_eq!(
        b.received(&PC, device_key.as_slice()),
        prov::Outcome::Failed(prov::error::INVALID_FORMAT)
    );
    // Its own confirmation back.
    SEED.with(|s| s.set(seed));
    let mut c = device_session();
    assert_eq!(c.received(&PC, &provisioner_key()), prov::Outcome::Continue);
    let _ = c.take();
    assert_eq!(
        c.received(&PC, device_conf.as_slice()),
        prov::Outcome::Failed(prov::error::CONFIRMATION_FAILED)
    );
}

#[test]
fn a_device_refuses_a_random_that_isnt_what_was_confirmed() {
    let mut s = device_session();
    assert_eq!(s.received(&PC, &provisioner_key()), prov::Outcome::Continue);
    let _ = s.take();
    assert_eq!(s.received(&PC, &[prov::pdu::CONFIRMATION; 17]), prov::Outcome::Continue);
    let _ = s.take();
    assert_eq!(
        s.received(&PC, &[prov::pdu::RANDOM; 17]),
        prov::Outcome::Failed(prov::error::CONFIRMATION_FAILED)
    );
    assert_eq!(
        s.take().unwrap().as_slice(),
        &[prov::pdu::FAILED, prov::error::CONFIRMATION_FAILED]
    );
    // A PDU out of turn.
    let mut s = device_session();
    assert_eq!(
        s.received(&PC, &[prov::pdu::RANDOM; 17]),
        prov::Outcome::Failed(prov::error::UNEXPECTED_PDU)
    );
}

#[test]
fn a_random_never_committed_to_or_data_with_a_bad_mic_is_refused() {
    let data = ProvData {
        net_key: NET_KEY,
        key_index: 0,
        flags: 0,
        iv_index: 0,
        address: 5,
    };
    // Nothing corrupted; the device's Random; the provisioner's Data, its MIC.
    for corrupt in [None, Some(prov::pdu::RANDOM), Some(prov::pdu::DATA)] {
        let mut p = prov::Session::provisioner(data, 0, None);
        let mut d = prov::Session::device(prov::capabilities(1, false), [0; 16]);
        let mut outcome = (prov::Outcome::Continue, prov::Outcome::Continue);
        // Only the device's Random, and only the provisioner's Data.
        let spoil = |m: prov::Pdu, from_device: bool| {
            if Some(m.as_slice()[0]) != corrupt || from_device != (corrupt == Some(prov::pdu::RANDOM)) {
                return m;
            }
            let mut b = m.as_slice().to_vec();
            let last = b.len() - 1;
            b[last] ^= 1;
            Buf::from_slice(&b).unwrap()
        };
        // Each end's PDUs to the other's, until neither has any.
        for _ in 0..10 {
            while let Some(m) = p.take() {
                outcome.1 = d.received(&PC, spoil(m, false).as_slice());
            }
            while let Some(m) = d.take() {
                outcome.0 = p.received(&PC, spoil(m, true).as_slice());
            }
        }
        match corrupt {
            Some(prov::pdu::RANDOM) => {
                assert_eq!(outcome.0, prov::Outcome::Failed(prov::error::CONFIRMATION_FAILED))
            }
            Some(_) => assert_eq!(outcome.1, prov::Outcome::Failed(prov::error::DECRYPTION_FAILED)),
            None => {
                let prov::Outcome::Complete { dev_key, elements: 1 } = outcome.0 else {
                    panic!("{outcome:?}")
                };
                let prov::Outcome::Provisioned {
                    data: got,
                    dev_key: theirs,
                } = outcome.1
                else {
                    panic!("{outcome:?}")
                };
                assert_eq!((got, theirs), (data, dev_key));
            }
        }
    }
}

#[test]
fn a_relay_carries_a_message_down_a_line_and_ttl_runs_out() {
    // 0 provisions 1, 2 and 3, each next to the one before: 0 - 1 - 2 - 3.
    let nodes = std::vec![provisioner(), device(1), device(2), device(3)];
    let mut air = Air::new(nodes);
    let mut addrs = std::vec![1u16];
    for i in 1..4 {
        addrs.push(provision(&mut air, i));
        configure(&mut air, addrs[i]);
    }
    // Now only neighbours hear each other.
    for i in 0..4 {
        for j in 0..4 {
            air.near[i][j] = i.abs_diff(j) == 1;
        }
    }
    let far = addrs[3];
    assert!(air.nodes[0].onoff_set(far, true, 9, true));
    assert!(air.run_until(5000, |a| a.saw(0, |e| *e == Event::OnOffStatus { src: far, on: true })));
    // TTL 2 reaches 1, which relays it at TTL 1, so 2 takes it and relays it no further: 3 never sees it.
    let before = air.count(3, |e| matches!(e, Event::OnOffSet { .. }));
    let m = access::message(op::ONOFF_SET_UNACK, &[0, 10]);
    assert!(air.nodes[0].send_access(addrs[2], SendKey::App(0), Some(2), m.as_slice()));
    assert!(air.nodes[0].send_access(
        far,
        SendKey::App(0),
        Some(2),
        access::message(op::ONOFF_SET_UNACK, &[0, 11]).as_slice()
    ));
    air.run(2000);
    assert!(air.saw(2, |e| *e == Event::OnOffSet { src: 1, on: false }));
    assert_eq!(air.count(3, |e| matches!(e, Event::OnOffSet { .. })), before);
    assert!(air.nodes[3].onoff());
    // With TTL 3 it gets there.
    assert!(air.nodes[0].send_access(
        far,
        SendKey::App(0),
        Some(3),
        access::message(op::ONOFF_SET_UNACK, &[0, 12]).as_slice()
    ));
    air.run(2000);
    assert!(!air.nodes[3].onoff());
    // The relays off: nothing gets past 1.
    air.nodes[1].set_relay(false);
    assert!(air.nodes[0].onoff_set(far, true, 13, false));
    air.run(2000);
    assert!(!air.nodes[3].onoff());
}

#[test]
fn a_relay_relays_each_message_once_however_often_it_hears_it() {
    // 0 and two relays that all hear each other: each relay hears the message from 0, and from the other relay,
    // three times each, and relays it once.
    let mut air = Air::new(std::vec![provisioner(), device(1), device(2)]);
    let a1 = provision(&mut air, 1);
    let a2 = provision(&mut air, 2);
    configure(&mut air, a1);
    configure(&mut air, a2);
    air.run(15_000);
    let sent: Vec<usize> = (0..3).map(|i| air.sent[i].len()).collect();
    // To a group nobody's subscribed to, so that only relaying sends anything.
    let m = access::message(op::ONOFF_SET_UNACK, &[1, 50]);
    assert!(air.nodes[0].send_access(0xc123, SendKey::App(0), Some(5), m.as_slice()));
    air.run(3000);
    for (i, &before) in sent.iter().enumerate().skip(1) {
        let relayed = air.sent[i][before..]
            .iter()
            .filter(|d| d.as_slice()[1] == AD_MESSAGE)
            .count();
        assert_eq!(relayed, usize::from(RELAY_TRANSMITS), "node {i}");
    }
}

#[test]
fn an_old_message_replayed_is_dropped_by_the_replay_list() {
    let mut air = Air::new(std::vec![provisioner(), device(4)]);
    let addr = provision(&mut air, 1);
    configure(&mut air, addr);
    air.run(15_000);
    // An unacknowledged OnOff Set, captured off the air.
    let mark = air.sent[0].len();
    assert!(air.nodes[0].onoff_set(addr, true, 1, false));
    air.run(500);
    let captured = air.sent[0][mark];
    assert!(air.nodes[1].onoff());
    // More than the message cache holds, so it's forgotten there.
    for t in 0..(MSG_CACHE_SIZE as u8 + 4) {
        assert!(air.nodes[0].onoff_set(addr, t % 2 == 0, 100 + t, false));
        air.run(200);
    }
    air.nodes[1].onoff = false;
    // Long enough that its TID isn't what stops it.
    air.run(10_000);
    let n = air.count(1, |e| matches!(e, Event::OnOffSet { .. }));
    let now = air.now;
    air.nodes[1].received(captured.as_slice(), now);
    air.run(100);
    assert_eq!(air.count(1, |e| matches!(e, Event::OnOffSet { .. })), n);
    assert!(!air.nodes[1].onoff());
}

#[test]
fn a_model_takes_only_a_key_its_bound_to() {
    let mut air = Air::new(std::vec![provisioner(), device(5)]);
    let addr = provision(&mut air, 1);
    // The key added, but the OnOff Server not bound to it.
    assert!(air.nodes[0].cfg_app_key_add(addr, 0, 0, &APP_KEY));
    assert_eq!(config_status(&mut air, addr, op::APP_KEY_STATUS), status::SUCCESS);
    air.run(1000);
    assert!(air.nodes[0].onoff_set(addr, true, 1, true));
    air.run(3000);
    assert!(!air.nodes[1].onoff());
    assert!(!air.saw(0, |e| matches!(e, Event::OnOffStatus { .. })));
    // Bound, it does.
    assert!(air.nodes[0].cfg_mod_app_bind(addr, addr, 0, model::ONOFF_SRV));
    assert_eq!(config_status(&mut air, addr, op::MOD_APP_STATUS), status::SUCCESS);
    assert!(air.nodes[0].onoff_set(addr, true, 2, true));
    assert!(air.run_until(3000, |a| a.saw(0, |e| matches!(e, Event::OnOffStatus { on: true, .. }))));
    // Configuration under an application key isn't taken.
    let m = access::message(op::DEFAULT_TTL_GET, &[]);
    assert!(air.nodes[0].send_access(addr, SendKey::App(0), None, m.as_slice()));
    air.run(2000);
    assert!(!air.saw(0, |e| matches!(
        e,
        Event::ConfigStatus {
            opcode: op::DEFAULT_TTL_STATUS,
            ..
        }
    )));
}

#[test]
fn segments_unacknowledged_are_sent_again_and_given_up_on() {
    let mut air = Air::new(std::vec![provisioner(), device(6)]);
    let addr = provision(&mut air, 1);
    air.run(15_000);
    // The node gone: AppKey Add's segments go four times, then it's given up.
    air.near[0][1] = false;
    air.near[1][0] = false;
    let mark = air.sent[0].len();
    assert!(air.nodes[0].cfg_app_key_add(addr, 0, 0, &APP_KEY));
    assert!(air.nodes[0].sending());
    assert!(air.run_until(20_000, |a| a.saw(0, |e| *e == Event::Sent { dst: addr, ok: false })));
    assert!(!air.nodes[0].sending());
    let segments = air.sent[0][mark..]
        .iter()
        .filter(|d| d.as_slice()[1] == AD_MESSAGE)
        .count();
    assert_eq!(
        segments,
        2 * usize::from(UNICAST_RETRANSMITS) * usize::from(NET_TRANSMITS)
    );
    // Back, and acknowledged: done with on the first go.
    air.near[0][1] = true;
    air.near[1][0] = true;
    assert!(air.nodes[0].cfg_app_key_add(addr, 0, 0, &APP_KEY));
    assert!(air.run_until(5000, |a| a.saw(0, |e| *e == Event::Sent { dst: addr, ok: true })));
    assert_eq!(config_status(&mut air, addr, op::APP_KEY_STATUS), status::SUCCESS);
}

/// A node with the sample data's keys and address, 0x1201, for its messages to be put to it.
fn sample_node() -> Mesh {
    let mut m = Mesh::new(config(NODE_MODELS, None));
    let data = ProvData {
        net_key: h16("7dd7364cd842ad18c17c2b820c84c3d6"),
        key_index: 0,
        flags: 0,
        iv_index: SAMPLE_IV,
        address: 0x1201,
    };
    assert!(m.provision(data, h16("9d6dd0e96eb25dc19a40ed9914f8f03f"), 0));
    m
}

fn ad_of(w: &[u8]) -> AdData {
    let mut a = AdData::new();
    a.push(1 + w.len() as u8);
    a.push(AD_MESSAGE);
    a.extend(w);
    a
}

/// 8.3.6's two segments, as they go on air.
const SEG0: &str = "68cab5c5348a230afba8c63d4e686364979deaf4fd40961145939cda0e";
const SEG1: &str = "681615b5dd4a846cae0c032bf0746f44f1b8cc8ce5edc57e55beed49c0";

/// What a sample node's sent since: the BlockAcks of its acknowledgments, and how many access messages, each
/// AppKey Status of Invalid NetKey Index for 8.3.6's AppKey Add.
fn sample_out(m: &mut Mesh) -> (Vec<u32>, usize) {
    let k = sample_keys();
    let mut acks = Vec::new();
    let mut answers = 0;
    while let Some(adv) = m.take_adv() {
        let d = adv.data.as_slice();
        if d[1] != AD_MESSAGE {
            continue;
        }
        let (p, _) = net::decode(&C, &k, SAMPLE_IV, &d[2..]).unwrap();
        assert_eq!(p.dst, 0x0003);
        match transport::Lower::parse(p.ctl, p.transport.as_slice()) {
            Some(transport::Lower::Ack { seq_zero, block, .. }) => {
                assert_eq!(seq_zero, 0x09ab);
                acks.push(block);
            }
            Some(transport::Lower::Access { akf: false, upper, .. }) => {
                let dev = Key::Device(h16("9d6dd0e96eb25dc19a40ed9914f8f03f"));
                let a = transport::open(&C, &dev, false, p.seq, 0x1201, 0x0003, SAMPLE_IV, upper).unwrap();
                assert_eq!(
                    a.as_slice(),
                    &[0x80, 0x03, status::INVALID_NETKEY_INDEX, 0x56, 0x34, 0x12]
                );
                answers += 1;
            }
            other => panic!("{other:?}"),
        }
    }
    (acks, answers)
}

#[test]
fn a_reassembly_takes_segments_in_any_order_and_a_message_only_once() {
    // The second segment first: its SEQ is newer, but the replay list only moves on once the message is whole and
    // taken, as Zephyr's does, so the first is taken after it.
    let mut m = sample_node();
    m.received(ad_of(&hex(SEG1)).as_slice(), 10);
    assert_eq!(sample_out(&mut m), (std::vec![], 0));
    m.received(ad_of(&hex(SEG0)).as_slice(), 20);
    // AppKey Add of 0x123 to net key 0x456, which this node hasn't: both segments acknowledged at once, answered.
    assert_eq!(sample_out(&mut m), (std::vec![0b11], 1));
    // The same PDUs again: replays, dropped with no word.
    for (t, seg) in [(30_000, SEG0), (30_010, SEG1)] {
        m.tick(t);
        m.received(ad_of(&hex(seg)).as_slice(), t);
    }
    assert_eq!(sample_out(&mut m), (std::vec![], 0));
    // Its segments again with new SEQs, as a sender whose acknowledgment was lost sends them: acknowledged again,
    // by the SeqAuth the replay list keeps for the source, and not taken again.
    let k = sample_keys();
    for (seq, t) in [
        (0x3129b0, "8026ac01ee9dddfd2169326d23f3afdf"),
        (0x3129b1, "8026ac21cfdc18c52fdef772e0e17308"),
    ] {
        let raw = net::encode(&C, &k, SAMPLE_IV, &pdu(false, 4, seq, 0x0003, 0x1201, t)).unwrap();
        m.received(ad_of(raw.as_slice()).as_slice(), 40_000);
    }
    let (acks, answers) = sample_out(&mut m);
    assert_eq!(answers, 0);
    assert!(!acks.is_empty() && acks.iter().all(|&b| b == 0b11), "{acks:?}");
}

#[test]
fn a_segment_past_its_last_isnt_taken() {
    // Between 8.3.6's two segments, a third claiming SegO 2 of SegN 1: refused, so the message is whole without it.
    let mut m = sample_node();
    m.received(ad_of(&hex(SEG0)).as_slice(), 10);
    let k = sample_keys();
    let h = 0x09abu32 << 10 | 2 << 5 | 1;
    let mut t = std::vec![0x80];
    t.extend_from_slice(&h.to_be_bytes()[1..]);
    t.extend_from_slice(&[0xaa; 12]);
    let bogus = net::encode(
        &C,
        &k,
        SAMPLE_IV,
        &pdu(false, 4, 0x3129ad, 0x0003, 0x1201, &{
            let mut x = std::string::String::new();
            for b in &t {
                x.push_str(&std::format!("{b:02x}"));
            }
            x
        }),
    )
    .unwrap();
    m.received(ad_of(bogus.as_slice()).as_slice(), 15);
    m.received(ad_of(&hex(SEG1)).as_slice(), 20);
    assert_eq!(sample_out(&mut m), (std::vec![0b11], 1));
}

/// A PB-ADV PDU, as a provisioner sends it on link `id`: transaction `num` and the Generic Provisioning PDU.
fn pb_adv(id: u32, num: u8, gp: &[u8]) -> Vec<u8> {
    let mut p = id.to_be_bytes().to_vec();
    p.push(num);
    p.extend_from_slice(gp);
    p
}

#[test]
fn a_transaction_is_taken_only_whole_and_with_its_fcs_right() {
    use super::pb_adv::{Link, LinkEvent};
    let uuid = uuid(1);
    let mut link = Link::IDLE;
    // Link Open, to this UUID.
    let mut open = std::vec![0x03];
    open.extend_from_slice(&uuid);
    link.received(&pb_adv(7, 0, &open), Some(&uuid), 0);
    assert_eq!(link.take_event(), Some(LinkEvent::Opened));
    assert!(link.take().is_some(), "Link ACK");
    // Invite, in one Transaction Start: SegN 0, length 2, its FCS, and the PDU.
    let invite = [prov::pdu::INVITE, 5];
    let good = fcs(&invite);
    let start = |f: u8| std::vec![0x00, 0x00, 0x02, f, invite[0], invite[1]];
    link.received(&pb_adv(7, 0, &start(good ^ 0x01)), None, 10);
    assert_eq!(link.take_event(), None, "a wrong FCS");
    assert!(link.take().is_none(), "nor acknowledged");
    link.received(&pb_adv(7, 0, &start(good)), None, 20);
    let Some(LinkEvent::Pdu(p)) = link.take_event() else {
        panic!("not taken")
    };
    assert_eq!(p.as_slice(), &invite);
    // Acknowledged: its Transaction Ack, on this link, with its number.
    let ack = link.take().unwrap();
    assert_eq!(&ack.as_slice()[1..], &[AD_PB_ADV, 0, 0, 0, 7, 0, 0x01]);
    // Again, as if the acknowledgment were lost: acknowledged again, not taken again.
    link.received(&pb_adv(7, 0, &start(good)), None, 30);
    assert_eq!(link.take_event(), None);
    assert!(link.take().is_some());
    // Another link's, or the Start's length not what's there.
    link.received(&pb_adv(8, 1, &start(good)), None, 40);
    let short = std::vec![0x00, 0x00, 0x03, good, invite[0], invite[1]];
    link.received(&pb_adv(7, 1, &short), None, 50);
    assert_eq!(link.take_event(), None);
    // A Public Key in three segments, the continuations first.
    let mut pk = std::vec![prov::pdu::PUBLIC_KEY];
    pk.extend((0..64u8).map(|i| i.wrapping_mul(7)));
    let mut seg1 = std::vec![1 << 2 | 0x02];
    seg1.extend_from_slice(&pk[20..43]);
    let mut seg2 = std::vec![2 << 2 | 0x02];
    seg2.extend_from_slice(&pk[43..]);
    let mut first = std::vec![2 << 2, 0, 65, fcs(&pk)];
    first.extend_from_slice(&pk[..20]);
    link.received(&pb_adv(7, 2, &seg2), None, 60);
    link.received(&pb_adv(7, 2, &seg1), None, 61);
    assert_eq!(link.take_event(), None);
    link.received(&pb_adv(7, 2, &first), None, 62);
    let Some(LinkEvent::Pdu(p)) = link.take_event() else {
        panic!("not put together")
    };
    assert_eq!(p.as_slice(), pk.as_slice());
}

#[test]
fn a_segment_short_of_twelve_bytes_but_the_last_isnt_taken() {
    // 8.3.6's message, its first segment a byte short: not taken, so the second alone is acknowledged, later.
    let mut m = Mesh::new(config(NODE_MODELS, None));
    let data = ProvData {
        net_key: h16("7dd7364cd842ad18c17c2b820c84c3d6"),
        key_index: 0,
        flags: 0,
        iv_index: SAMPLE_IV,
        address: 0x1201,
    };
    assert!(m.provision(data, h16("9d6dd0e96eb25dc19a40ed9914f8f03f"), 0));
    let k = sample_keys();
    let short = pdu(false, 4, 0x3129ab, 0x0003, 0x1201, "8026ac01ee9dddfd2169326d23f3af");
    let raw = net::encode(&C, &k, SAMPLE_IV, &short).unwrap();
    let ad = |w: &[u8]| {
        let mut a = AdData::new();
        a.push(1 + w.len() as u8);
        a.push(AD_MESSAGE);
        a.extend(w);
        a
    };
    m.received(ad(raw.as_slice()).as_slice(), 10);
    m.received(
        ad(&hex("681615b5dd4a846cae0c032bf0746f44f1b8cc8ce5edc57e55beed49c0")).as_slice(),
        20,
    );
    let mut blocks = Vec::new();
    for t in [20, 2000] {
        m.tick(t);
        while let Some(adv) = m.take_adv() {
            let d = adv.data.as_slice();
            if d[1] != AD_MESSAGE {
                continue;
            }
            let (p, _) = net::decode(&C, &k, SAMPLE_IV, &d[2..]).unwrap();
            if let Some(transport::Lower::Ack { block, .. }) = transport::Lower::parse(p.ctl, p.transport.as_slice()) {
                blocks.push(block);
            }
        }
    }
    assert!(!blocks.is_empty());
    assert!(blocks.iter().all(|&b| b == 0b10), "{blocks:?}");
}

#[test]
fn the_rest_of_configuration_health_and_beacons() {
    let mut air = Air::new(std::vec![provisioner(), device(8)]);
    let addr = provision(&mut air, 1);
    configure(&mut air, addr);
    // A subscription: a group the OnOff Server's in is its, one it isn't in isn't.
    assert!(air.nodes[0].cfg_mod_sub_add(addr, addr, 0xc001, model::ONOFF_SRV));
    assert_eq!(config_status(&mut air, addr, op::MOD_SUB_STATUS), status::SUCCESS);
    air.run(500);
    assert!(air.nodes[0].onoff_set(0xc002, true, 1, false));
    air.run(1000);
    assert!(!air.nodes[1].onoff());
    assert!(air.nodes[0].onoff_set(0xc001, true, 2, false));
    air.run(1000);
    assert!(air.nodes[1].onoff());
    // A group only the Health Server's in reaches the node, but not its OnOff Server.
    assert!(air.nodes[0].cfg_mod_sub_add(addr, addr, 0xc003, model::HEALTH_SRV));
    assert_eq!(config_status(&mut air, addr, op::MOD_SUB_STATUS), status::SUCCESS);
    air.run(500);
    assert!(air.nodes[0].onoff_set(0xc003, false, 3, false));
    air.run(1000);
    assert!(air.nodes[1].onoff());
    // Relay off by Config Relay Set, and its status says so.
    assert!(air.nodes[0].cfg_relay_set(addr, false));
    assert_eq!(config_status(&mut air, addr, op::RELAY_STATUS), 0);
    assert!(!air.nodes[1].relay_enabled());
    // Default TTL, set and got; 1 is prohibited, and not answered.
    let dev = SendKey::NodeDevice(addr);
    let send = |air: &mut Air, opcode: u16, p: &[u8]| {
        air.run(300);
        let m = access::message(opcode, p);
        assert!(air.nodes[0].send_access(addr, dev, None, m.as_slice()));
    };
    send(&mut air, op::DEFAULT_TTL_SET, &[1]);
    air.run(1500);
    assert!(!air.saw(0, |e| matches!(
        e,
        Event::ConfigStatus {
            opcode: op::DEFAULT_TTL_STATUS,
            ..
        }
    )));
    send(&mut air, op::DEFAULT_TTL_SET, &[9]);
    assert_eq!(config_status(&mut air, addr, op::DEFAULT_TTL_STATUS), 9);
    // Health: attention set, under the application key once the Health Server's bound.
    assert!(air.nodes[0].cfg_mod_app_bind(addr, addr, 0, model::HEALTH_SRV));
    assert_eq!(config_status(&mut air, addr, op::MOD_APP_STATUS), status::SUCCESS);
    air.run(300);
    let m = access::message(op::ATTENTION_SET_UNACK, &[5]);
    assert!(air.nodes[0].send_access(addr, SendKey::App(0), None, m.as_slice()));
    air.run(1000);
    assert!(air.saw(1, |e| *e == Event::Attention { seconds: 5 }));
    // A secure network beacon, every 10 s, authenticated by the network's beacon key.
    let mark = air.sent[1].len();
    air.run(11_000);
    let beacons: Vec<_> = air.sent[1][mark..]
        .iter()
        .filter(|d| d.as_slice()[1] == AD_BEACON && d.as_slice()[2] == 0x01)
        .collect();
    assert!(!beacons.is_empty());
    let b = beacons[0].as_slice();
    let keys = NetKeys::derive(&C, &NET_KEY);
    assert_eq!(&b[4..12], &keys.network_id);
    assert_eq!(u32::from_be_bytes([b[12], b[13], b[14], b[15]]), 0x0102_0304);
    assert_eq!(&b[16..24], &beacon_auth(&C, &keys, 0, 0x0102_0304));
    // Node Reset: answered, and it's a device again.
    let mark = air.sent[1].len();
    send(&mut air, op::NODE_RESET, &[]);
    assert_eq!(config_status(&mut air, addr, op::NODE_RESET_STATUS), 0);
    assert!(!air.nodes[1].is_provisioned());
    assert!(air.saw(1, |e| *e == Event::Reset));
    // Its keys forgotten, and the Node Reset, which had TTL to spare, not relayed by a node with no network left:
    // whatever it sent since is under the network's key.
    assert_eq!(air.nodes[1].app_key(0), None);
    assert_eq!(air.nodes[1].dev_key, [0; 16]);
    assert_eq!(air.nodes[1].address(), UNASSIGNED);
    for d in &air.sent[1][mark..] {
        if d.as_slice()[1] == AD_MESSAGE {
            assert!(
                net::decode(&C, &keys, 0x0102_0304, &d.as_slice()[2..]).is_some(),
                "{d:?}"
            );
        }
    }
}

/// The unsegmented access messages node `i` sent under the application key since `mark`, each once: where to, with
/// what TTL, and what.
fn app_messages(air: &Air, i: usize, mark: usize) -> Vec<(u16, u8, Vec<u8>)> {
    let keys = NetKeys::derive(&C, &NET_KEY);
    let key = Key::App {
        key: APP_KEY,
        aid: C.k4(&APP_KEY),
    };
    let address = air.nodes[i].address();
    let mut seqs = Vec::new();
    let mut out = Vec::new();
    for ad in &air.sent[i][mark..] {
        let data = ad.as_slice();
        if data[1] != AD_MESSAGE {
            continue;
        }
        let (p, iv) = net::decode(&C, &keys, 0x0102_0304, &data[2..]).unwrap();
        if p.src != address || seqs.contains(&p.seq) {
            continue;
        }
        seqs.push(p.seq);
        if let Some(transport::Lower::Access { akf: true, upper, .. }) =
            transport::Lower::parse(p.ctl, p.transport.as_slice())
        {
            let m = transport::open(&C, &key, false, p.seq, p.src, p.dst, iv, upper).unwrap();
            out.push((p.dst, p.ttl, m.as_slice().to_vec()));
        }
    }
    out
}

/// A provisioner that has provisioned a node and bound its OnOff Server, and the node's address.
fn configured() -> (Air, u16) {
    let mut air = Air::new(std::vec![provisioner(), device(9)]);
    let addr = provision(&mut air, 1);
    configure(&mut air, addr);
    air.run(500);
    (air, addr)
}

/// Sends a configuration message from node 0 and gives its status, forgetting any before.
fn configure_with(air: &mut Air, addr: u16, opcode: u16, p: &[u8], status_opcode: u16) -> u8 {
    air.run(500);
    air.events[0].clear();
    let m = access::message(opcode, p);
    assert!(air.nodes[0].send_access(addr, SendKey::NodeDevice(addr), None, m.as_slice()));
    config_status(air, addr, status_opcode)
}

#[test]
fn a_server_told_where_to_publish_sends_each_change_there_until_told_not_to() {
    let (mut air, addr) = configured();
    assert_eq!(air.nodes[0].subscribe(model::ONOFF_CLI, 0xc010), status::SUCCESS);
    // Element, address, key index, TTL, period, retransmit and model, 4.3.2.16.
    let set = |element: u16, address: u16, index: u16, ttl: u8, model_id: u16| {
        let mut p = [0u8; 11];
        p[..2].copy_from_slice(&element.to_le_bytes());
        p[2..4].copy_from_slice(&address.to_le_bytes());
        p[4..6].copy_from_slice(&index.to_le_bytes());
        p[6] = ttl;
        p[9..].copy_from_slice(&model_id.to_le_bytes());
        p
    };
    let publish = |air: &mut Air, p: [u8; 11]| configure_with(air, addr, op::MOD_PUB_SET, &p, op::MOD_PUB_STATUS);
    // Nothing's published before it's asked for.
    let mark = air.sent[1].len();
    assert!(air.nodes[0].onoff_set(addr, true, 1, false));
    air.run(1000);
    assert!(air.nodes[1].onoff());
    assert_eq!(app_messages(&air, 1, mark), []);

    assert_eq!(
        publish(&mut air, set(addr, 0xc010, 0, 4, model::ONOFF_SRV)),
        status::SUCCESS
    );
    let mark = air.sent[1].len();
    assert!(air.nodes[0].onoff_set(addr, false, 2, false));
    air.run(1000);
    // Set to what it is already is no change.
    assert!(air.nodes[0].onoff_set(addr, false, 3, false));
    air.run(1000);
    assert_eq!(
        app_messages(&air, 1, mark),
        [(0xc010, 4, access::message(op::ONOFF_STATUS, &[0]).as_slice().to_vec())]
    );
    assert_eq!(
        air.count(0, |e| *e == Event::OnOffStatus { src: addr, on: false }),
        1,
        "{:?}",
        air.events[0]
    );
    // What can't be: another element, a key it hasn't got, a model it hasn't got. None changes where it publishes.
    for (p, wanted) in [
        (set(addr + 1, 0xc011, 0, 4, model::ONOFF_SRV), status::INVALID_ADDRESS),
        (set(addr, 0xc011, 5, 4, model::ONOFF_SRV), status::INVALID_APPKEY_INDEX),
        (set(addr, 0xc011, 0, 4, 0x1300), status::INVALID_MODEL),
        // It has the key, and hasn't had it bound to this model.
        (set(addr, 0xc011, 0, 4, model::HEALTH_SRV), status::INVALID_APPKEY_INDEX),
    ] {
        assert_eq!(publish(&mut air, p), wanted);
    }
    let mark = air.sent[1].len();
    assert!(air.nodes[0].onoff_set(addr, true, 4, false));
    air.run(1000);
    assert_eq!(app_messages(&air, 1, mark).len(), 1);
    assert_eq!(app_messages(&air, 1, mark)[0].0, 0xc010);
    // The unassigned address ends it, and no key's needed to say so.
    assert_eq!(
        publish(&mut air, set(addr, UNASSIGNED, 5, 0, model::ONOFF_SRV)),
        status::SUCCESS
    );
    let mark = air.sent[1].len();
    assert!(air.nodes[0].onoff_set(addr, false, 5, false));
    air.run(1000);
    assert!(!air.nodes[1].onoff());
    assert_eq!(app_messages(&air, 1, mark), []);
}

/// By what Zephyr's `cfg_srv.c` answers, its `_mod_pub_set` and `send_mod_pub_status`.
#[test]
fn a_publication_status_says_what_is_and_zeros_where_nothing_is() {
    let (mut air, addr) = configured();
    let [low, high] = addr.to_le_bytes();
    let node = &mut air.nodes[1];
    let mut set = |p: &[u8]| node.publication_set(p).map(|status| status.as_slice().to_vec());
    let onoff = [0x00, 0x10];
    // To 0xc010 under key 0, TTL 4, sent again twice.
    let to_group = [low, high, 0x10, 0xc0, 0, 0, 4, 0, 0x02, onoff[0], onoff[1]];
    let mut answer = std::vec![status::SUCCESS];
    answer.extend(to_group);
    assert_eq!(set(&to_group), Some(answer));
    // Each of these with something wrong, whose status names the element and the model and has nothing between.
    let vendor = [low, high, 0x10, 0xc0, 0, 0, 4, 0, 2, 0x59, 0, 1, 0];
    let with = |at: usize, byte: u8| {
        let mut p = to_group;
        p[at] = byte;
        p.to_vec()
    };
    for (p, why) in [
        (with(0, low + 1), status::INVALID_ADDRESS),
        (with(4, 5), status::INVALID_APPKEY_INDEX),
        (with(5, 0x10), status::FEATURE_NOT_SUPPORTED),
        (with(7, 0x41), status::INVALID_PUBLICATION_PARAMETERS),
        (with(9, 0x05), status::INVALID_MODEL),
        // The Configuration Server, with a key it couldn't be bound to if there were one.
        (with(10, 0x00), status::INVALID_PUBLICATION_PARAMETERS),
        (vendor.to_vec(), status::INVALID_MODEL),
    ] {
        let mut answer = std::vec![why, p[0], p[1], 0, 0, 0, 0, 0, 0, 0];
        answer.extend(&p[9..]);
        assert_eq!(set(&p), Some(answer));
    }
    // What isn't answered at all: a group for an element, a TTL there isn't, and what's too short.
    assert_eq!(set(&with(1, 0xc0)), None);
    assert_eq!(set(&with(6, 0x80)), None);
    assert_eq!(set(&with(6, 0xfe)), None);
    assert_eq!(set(&to_group[..10]), None);
    assert!(set(&with(6, 0xff)).is_some_and(|status| status[7] == 0xff));
    // Ended, and what it was told with that isn't what it has: a key, a TTL and a retransmission.
    let ended = [low, high, 0, 0, 5, 0, 4, 0, 2, onoff[0], onoff[1]];
    let mut answer = std::vec![status::SUCCESS, low, high, 0, 0, 0, 0, 0, 0, 0];
    answer.extend(onoff);
    assert_eq!(set(&ended), Some(answer));
    assert_eq!(node.model(model::ONOFF_SRV).unwrap().publish, None);
}

#[test]
fn network_beacons_stop_when_told_and_start_again() {
    let (mut air, addr) = configured();
    let beacons = |air: &Air, mark: usize| {
        air.sent[1][mark..]
            .iter()
            .filter(|d| d.as_slice()[1] == AD_BEACON && d.as_slice()[2] == 0x01)
            .count()
    };
    let mark = air.sent[1].len();
    air.run(21_000);
    assert!(beacons(&air, mark) >= 2);
    assert_eq!(
        configure_with(&mut air, addr, op::BEACON_SET, &[0], op::BEACON_STATUS),
        0
    );
    let mark = air.sent[1].len();
    air.run(31_000);
    assert_eq!(beacons(&air, mark), 0);
    assert_eq!(
        configure_with(&mut air, addr, op::BEACON_GET, &[], op::BEACON_STATUS),
        0
    );
    assert_eq!(
        configure_with(&mut air, addr, op::BEACON_SET, &[1], op::BEACON_STATUS),
        1
    );
    let mark = air.sent[1].len();
    air.run(21_000);
    assert!(beacons(&air, mark) >= 2);
}

#[test]
fn a_health_server_says_it_has_no_faults_and_keeps_its_period() {
    let (mut air, addr) = configured();
    assert_eq!(air.nodes[1].bind(model::HEALTH_SRV, 0), status::SUCCESS);
    let ask = |air: &mut Air, opcode: u16, p: &[u8]| -> Vec<Vec<u8>> {
        air.run(300);
        let mark = air.sent[1].len();
        let m = access::message(opcode, p);
        assert!(air.nodes[0].send_access(addr, SendKey::App(0), None, m.as_slice()));
        air.run(1000);
        app_messages(air, 1, mark).into_iter().map(|(_, _, m)| m).collect()
    };
    // Test 0, the company asked about, and nothing after it: no faults.
    for opcode in [op::HEALTH_FAULT_GET, op::HEALTH_FAULT_CLEAR] {
        assert_eq!(ask(&mut air, opcode, &[0xf1, 0x05]), [[0x05, 0, 0xf1, 0x05]]);
    }
    assert_eq!(
        ask(&mut air, op::HEALTH_FAULT_TEST, &[3, 0xf1, 0x05]),
        [[0x05, 3, 0xf1, 0x05]]
    );
    for opcode in [op::HEALTH_FAULT_CLEAR_UNACK, op::HEALTH_FAULT_TEST_UNACK] {
        assert!(ask(&mut air, opcode, &[0xf1, 0x05]).is_empty());
    }
    // The fast period's divisor, up to 15: past that it's prohibited, and not answered.
    assert_eq!(ask(&mut air, op::HEALTH_PERIOD_SET, &[15]), [[0x80, 0x37, 15]]);
    assert!(ask(&mut air, op::HEALTH_PERIOD_SET, &[16]).is_empty());
    assert!(ask(&mut air, op::HEALTH_PERIOD_SET_UNACK, &[7]).is_empty());
    assert_eq!(ask(&mut air, op::HEALTH_PERIOD_GET, &[]), [[0x80, 0x37, 7]]);
}

/// A node provisioned by its own hand at `address` and `iv_index`, with the application key, its OnOff Server and
/// Client bound to it.
fn self_provisioned(address: u16, iv_index: u32) -> Mesh {
    let mut m = Mesh::new(config(NODE_MODELS, None));
    let data = ProvData {
        net_key: NET_KEY,
        key_index: 0,
        flags: 0,
        iv_index,
        address,
    };
    assert!(m.provision(data, [address as u8; 16], 0));
    assert_eq!(m.app_key_add(0, 0, APP_KEY), status::SUCCESS);
    for id in [model::ONOFF_SRV, model::ONOFF_CLI] {
        assert_eq!(m.bind(id, 0), status::SUCCESS);
    }
    m
}

/// A network PDU as anyone with the network key could make it: Generic OnOff Set Unacknowledged from `src` to
/// `dst` at `seq`, under `app_key` but with the real key's AID, at `iv_index`.
fn forged_set(src: u16, dst: u16, seq: u32, iv_index: u32, app_key: [u8; 16], on: bool) -> AdData {
    let key = Key::App {
        key: app_key,
        aid: C.k4(&APP_KEY),
    };
    let m = access::message(op::ONOFF_SET_UNACK, &[u8::from(on), seq as u8]);
    let upper = transport::seal(&C, &key, seq, src, dst, iv_index, m.as_slice()).unwrap();
    let lower = transport::unsegmented(true, key.aid(), upper.as_slice()).unwrap();
    let p = net::NetPdu {
        ctl: false,
        ttl: 3,
        seq,
        src,
        dst,
        transport: lower,
    };
    ad_of(
        net::encode(&C, &NetKeys::derive(&C, &NET_KEY), iv_index, &p)
            .unwrap()
            .as_slice(),
    )
}

fn sets(m: &mut Mesh) -> Vec<(u16, bool)> {
    let mut out = Vec::new();
    while let Some(e) = m.take_event() {
        if let Event::OnOffSet { src, on } = e {
            out.push((src, on));
        }
    }
    out
}

#[test]
fn what_fails_its_transmic_moves_no_source_on_the_replay_list() {
    // Anyone with the network key, not the application key, sends as 0x0001 at the highest SEQ, and as 30 other
    // sources: none of it's taken, so 0x0001 isn't locked out, nor is the list filled against a new source.
    let mut m = self_provisioned(2, 0x0102_0304);
    m.received(
        forged_set(1, 2, 0xff_fff0, 0x0102_0304, [0x99; 16], true).as_slice(),
        10,
    );
    for src in 10..40 {
        m.received(
            forged_set(src, 2, 0xff_fff0, 0x0102_0304, [0x99; 16], true).as_slice(),
            11,
        );
    }
    assert_eq!(sets(&mut m), std::vec![]);
    // A Segment Acknowledgment, which has no TransMIC, of nothing this node's sending, at the highest SEQ.
    let ack = net::NetPdu {
        ctl: true,
        ttl: 3,
        seq: 0xff_ffff,
        src: 1,
        dst: 2,
        transport: transport::ack(0x123, 1),
    };
    let raw = net::encode(&C, &NetKeys::derive(&C, &NET_KEY), 0x0102_0304, &ack).unwrap();
    m.received(ad_of(raw.as_slice()).as_slice(), 12);
    m.received(forged_set(1, 2, 5, 0x0102_0304, APP_KEY, true).as_slice(), 20);
    m.received(forged_set(60, 2, 5, 0x0102_0304, APP_KEY, false).as_slice(), 21);
    assert_eq!(sets(&mut m), std::vec![(1, true), (60, false)]);
    // And the same again is a replay.
    m.received(forged_set(1, 2, 5, 0x0102_0304, APP_KEY, true).as_slice(), 22);
    assert_eq!(sets(&mut m), std::vec![]);
}

#[test]
fn at_iv_index_0_a_pdu_saying_the_one_before_isnt_taken() {
    // At IV index 0 there's no IV index before: IVI 1 isn't 0xffffffff, which would move the source on past
    // anything it could ever send.
    let mut m = self_provisioned(2, 0);
    m.received(forged_set(1, 2, 100, 0xffff_ffff, APP_KEY, true).as_slice(), 10);
    assert_eq!(sets(&mut m), std::vec![]);
    m.received(forged_set(1, 2, 5, 0, APP_KEY, false).as_slice(), 20);
    assert_eq!(sets(&mut m), std::vec![(1, false)]);
}

#[test]
fn a_node_drops_its_own_messages_heard_again_and_relays_nothing_for_itself() {
    let mut a = self_provisioned(1, 0);
    let mut b = self_provisioned(2, 0);
    // Its own OnOff Set to all nodes, heard back after the message cache has forgotten it: not taken.
    assert!(a.onoff_set(ALL_NODES, true, 1, false));
    let own = a.take_adv().unwrap();
    for i in 0..(MSG_CACHE_SIZE as u32 + 4) {
        a.received(forged_set(3, 0xc0ff, 10 + i, 0, APP_KEY, true).as_slice(), 10);
    }
    while a.take_adv().is_some() {}
    let _ = sets(&mut a);
    a.received(own.data.as_slice(), 20);
    assert_eq!(sets(&mut a), std::vec![]);
    assert!(!a.onoff());
    assert!(a.take_adv().is_none(), "relayed its own");
    // A message to a relay's own address, with TTL to spare: taken, and not relayed.
    b.received(forged_set(1, 2, 7, 0, APP_KEY, true).as_slice(), 30);
    assert_eq!(sets(&mut b), std::vec![(1, true)]);
    assert!(b.take_adv().is_none(), "relayed what was for it alone");
    // One to another node is relayed.
    b.received(forged_set(1, 9, 8, 0, APP_KEY, true).as_slice(), 31);
    assert!(b.take_adv().is_some());
}

#[test]
fn a_provisioner_gives_up_on_a_device_that_never_answers_its_link_open() {
    let mut air = Air::new(std::vec![provisioner()]);
    let now = air.now;
    assert!(air.nodes[0].provision_adv(uuid(9), 5, now));
    air.run(55_000);
    assert!(!air.saw(0, |e| matches!(e, Event::ProvisioningFailed { .. })));
    air.run(10_000);
    assert!(air.saw(0, |e| *e
        == Event::ProvisioningFailed {
            reason: pb_adv::close::TIMEOUT
        }));
    // And another can be begun.
    let now = air.now;
    assert!(air.nodes[0].provision_adv(uuid(9), 6, now));
}

#[test]
fn a_provisioner_cant_give_addresses_past_0x7fff() {
    for (address, elements, ok) in [(0x7fff, 1, true), (0x7fff, 2, false), (0x7ffe, 2, true)] {
        let data = ProvData {
            net_key: NET_KEY,
            key_index: 0,
            flags: 0,
            iv_index: 0,
            address,
        };
        let mut p = prov::Session::provisioner(data, 0, None);
        let _ = p.take();
        let mut caps = std::vec![prov::pdu::CAPABILITIES];
        caps.extend_from_slice(&prov::capabilities(elements, false));
        let outcome = p.received(&PC, &caps);
        if ok {
            assert_eq!(outcome, prov::Outcome::Continue, "{address:#06x} + {elements}");
        } else {
            assert_eq!(outcome, prov::Outcome::Failed(prov::error::CANNOT_ASSIGN_ADDRESSES));
        }
    }
}

#[test]
fn a_segment_of_an_older_message_doesnt_take_a_newer_ones_place() {
    // 8.3.6's first segment; then one of an older message from the same source, its SEQ newer but its SeqAuth
    // older; then 8.3.6's second, which finishes it.
    let mut m = sample_node();
    m.received(ad_of(&hex(SEG0)).as_slice(), 10);
    let k = sample_keys();
    let h = 0x09a0u32 << 10 | 1;
    let mut t = std::string::String::from("80");
    for b in &h.to_be_bytes()[1..] {
        t.push_str(&std::format!("{b:02x}"));
    }
    t.push_str("aaaaaaaaaaaaaaaaaaaaaaaa");
    let older = net::encode(&C, &k, SAMPLE_IV, &pdu(false, 4, 0x3129ad, 0x0003, 0x1201, &t)).unwrap();
    m.received(ad_of(older.as_slice()).as_slice(), 15);
    m.received(ad_of(&hex(SEG1)).as_slice(), 20);
    let (acks, answers) = sample_out(&mut m);
    assert_eq!(answers, 1, "{acks:?}");
    assert!(acks.contains(&0b11));
}
