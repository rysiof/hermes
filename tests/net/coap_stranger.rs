//! `hermes::net::coap` against aiocoap: `tools/net_peer/coap_stranger.py`, on a tap device in a namespace of the run's
//! own.
#![no_std]
#![no_main]

extern crate alloc;

use hermes::net::coap::{Client, DELETE, GET, POST, PUT, RequestError};
use hermes_kcore::net::coap::Code;

include!("stranger_common.rs");

const CONTENT: Code = Code(2, 5);
const CHANGED: Code = Code(2, 4);
const DELETED: Code = Code(2, 2);

fn client(server: IpAddr) -> Client {
    Client::new(SocketAddr::new(server, 5683)).unwrap()
}

/// What a GET of `path` brings.
fn get<'o>(client: &mut Client, path: &str, out: &'o mut [u8]) -> &'o [u8] {
    let (code, length) = client.request(GET, path, &[], out, LONG).unwrap();
    assert_eq!(code, CONTENT, "{path}");
    &out[..length]
}

hermes::ktest! {
    fn a_resource_is_had_over_ipv4_and_ipv6() {
        start();
        for server in [PEER, PEER6] {
            assert_eq!(get(&mut client(server), "/hello", &mut [0; 64]), b"hello from aiocoap");
        }
        ended(7);
    }

    fn each_method_does_what_it_says() {
        start();
        let mut client = client(PEER);
        let mut out = [0; 1100];
        assert_eq!(client.request(PUT, "/kept", b"kept", &mut out, LONG), Ok((CHANGED, 0)));
        assert_eq!(get(&mut client, "/kept", &mut out), b"kept");
        assert_eq!(client.request(DELETE, "/kept", &[], &mut out, LONG), Ok((DELETED, 0)));
        assert_eq!(get(&mut client, "/kept", &mut out), b"");
        let sent: alloc::vec::Vec<u8> = (0..1000u32).map(|at| (at * 5 / 3) as u8).collect();
        assert_eq!(client.request(POST, "/echo", &sent, &mut out, LONG), Ok((CHANGED, 1000)));
        assert!(out[..1000].iter().eq(sent.iter().rev()));
        ended(7);
    }

    fn a_path_can_have_many_parts_or_a_long_one() {
        start();
        let mut client = client(PEER);
        assert_eq!(get(&mut client, "/a/b/c/d/e/f/g/h/i/j/k/l/m/n/o/p", &mut [0; 64]), b"deep");
        assert_eq!(get(&mut client, core::str::from_utf8(&[b'p'; 255]).unwrap(), &mut [0; 64]), b"long");
        ended(7);
    }

    fn what_the_server_will_not_do_is_told_apart() {
        start();
        let mut client = client(PEER);
        // Not found, and not a method it has.
        assert_eq!(client.request(GET, "/missing", &[], &mut [0; 64], LONG).unwrap().0, Code(4, 4));
        assert_eq!(client.request(POST, "/hello", b"?", &mut [0; 64], LONG).unwrap().0, Code(4, 5));
        ended(7);
    }

    // aiocoap acknowledges after a tenth of a second, and answers five seconds on, which is past when a request with
    // no acknowledgment is sent again.
    fn an_answer_that_comes_later_is_waited_for() {
        start();
        assert_eq!(get(&mut client(PEER), "/slow", &mut [0; 64]), b"at last");
        ended(7);
    }

    // A kilobyte is as much as there is in a block. Past that aiocoap sends the first one and says so.
    fn the_first_block_of_a_long_answer_is_not_the_answer() {
        start();
        let mut out = [0; 4096];
        assert_eq!(get(&mut client(PEER), "/most", &mut out), [b'm'; 1024]);
        for server in [PEER, PEER6] {
            let block = Err(RequestError::Option { number: 23, code: CONTENT });
            assert_eq!(client(server).request(GET, "/big", &[], &mut out, LONG), block);
        }
        ended(7);
    }

    // It says with which block of the request, and how long the server would have them, which is another option.
    fn a_request_too_long_for_the_server_is_told_from_an_answer_that_is() {
        start();
        let too_large = Err(RequestError::Option { number: 27, code: Code(4, 13) });
        assert_eq!(client(PEER).request(PUT, "/small", &[1; 1000], &mut [0; 64], LONG), too_large);
        ended(7);
    }
}

hermes::ktest_main!("net_coap_stranger");
