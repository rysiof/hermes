//! `getaddrinfo`, `freeaddrinfo` and `gai_strerror`, after Zephyr's `zsock_getaddrinfo`: numeric addresses and
//! ports, the wildcard and loopback addresses for no host, and names by `hermes::net::dns` with
//! `DNS_RESOLVER`, `.local` by mDNS with `MDNS_RESOLVER` too. A port has to be a number: there's no services
//! database. IPv4's answers come before IPv6's, and each address is given once for each kind of socket asked
//! for, or for both TCP and UDP if none is.

use alloc::boxed::Box;
use alloc::vec::Vec;
use core::ffi::{CStr, c_char, c_int, c_void};
use core::net::{IpAddr, Ipv4Addr, Ipv6Addr};

const AF_UNSPEC: c_int = 0;
const AF_INET: c_int = 2;
const AF_INET6: c_int = 10;
const SOCK_STREAM: c_int = 1;
const SOCK_DGRAM: c_int = 2;
const IPPROTO_TCP: c_int = 6;
const IPPROTO_UDP: c_int = 17;

const AI_PASSIVE: c_int = 0x1;
const AI_CANONNAME: c_int = 0x2;
const AI_NUMERICHOST: c_int = 0x4;
const AI_V4MAPPED: c_int = 0x8;
const AI_ALL: c_int = 0x10;
const AI_ADDRCONFIG: c_int = 0x20;
const AI_NUMERICSERV: c_int = 0x400;

/// The errors, as glibc's and Zephyr's `DNS_EAI_*` number them.
const EAI_BADFLAGS: c_int = -1;
const EAI_NONAME: c_int = -2;
const EAI_AGAIN: c_int = -3;
const EAI_FAIL: c_int = -4;
const EAI_FAMILY: c_int = -6;
const EAI_SOCKTYPE: c_int = -7;
const EAI_SERVICE: c_int = -8;
const EAI_ADDRFAMILY: c_int = -9;
const EAI_MEMORY: c_int = -10;

/// How long a name is looked for, for each version of IP.
#[cfg(CONFIG_DNS_RESOLVER)]
const RESOLVE_MS: u64 = 5000;

/// C's `struct addrinfo`, in POSIX's order, which is Linux's.
#[repr(C)]
struct AddrInfo {
    flags: c_int,
    family: c_int,
    socktype: c_int,
    protocol: c_int,
    addrlen: u32,
    addr: *mut c_void,
    canonname: *mut c_char,
    next: *mut AddrInfo,
}

/// One answer, with its address and name behind what C sees, all freed together by `freeaddrinfo`.
#[repr(C)]
struct Entry {
    info: AddrInfo,
    address: Storage,
    name: Option<Box<[u8]>>,
}

#[repr(C, align(8))]
struct Storage([u8; 28]);

/// What `getaddrinfo` is asked, from C's hints.
struct Hints {
    flags: c_int,
    family: c_int,
    socktype: c_int,
    protocol: c_int,
}

fn sockaddr(address: IpAddr, port: u16) -> (Storage, u32) {
    let mut bytes = [0u8; 28];
    let length = match address {
        IpAddr::V4(ip) => {
            bytes[..2].copy_from_slice(&(AF_INET as u16).to_ne_bytes());
            bytes[2..4].copy_from_slice(&port.to_be_bytes());
            bytes[4..8].copy_from_slice(&ip.octets());
            16
        }
        IpAddr::V6(ip) => {
            bytes[..2].copy_from_slice(&(AF_INET6 as u16).to_ne_bytes());
            bytes[2..4].copy_from_slice(&port.to_be_bytes());
            bytes[8..24].copy_from_slice(&ip.octets());
            28
        }
    };
    (Storage(bytes), length)
}

fn port_of(service: Option<&str>, flags: c_int) -> Result<u16, c_int> {
    let Some(service) = service else {
        return Ok(0);
    };
    match service.parse::<u16>() {
        Ok(port) if !service.starts_with('+') => Ok(port),
        _ if flags & AI_NUMERICSERV != 0 => Err(EAI_NONAME),
        _ => Err(EAI_SERVICE),
    }
}

fn wants(family: c_int, address: &IpAddr) -> bool {
    match family {
        AF_INET => address.is_ipv4(),
        AF_INET6 => address.is_ipv6(),
        _ => true,
    }
}

/// The addresses for `node`, of the families asked for.
fn addresses(node: Option<&str>, hints: &Hints) -> Result<Vec<IpAddr>, c_int> {
    let v4 = hints.family != AF_INET6;
    let v6 = hints.family != AF_INET;
    let Some(node) = node else {
        let (four, six) = if hints.flags & AI_PASSIVE != 0 {
            (Ipv4Addr::UNSPECIFIED, Ipv6Addr::UNSPECIFIED)
        } else {
            (Ipv4Addr::LOCALHOST, Ipv6Addr::LOCALHOST)
        };
        let all = [(v4, IpAddr::V4(four)), (v6, IpAddr::V6(six))];
        return Ok(all
            .into_iter()
            .filter(|(wanted, _)| *wanted)
            .map(|(_, address)| address)
            .collect());
    };
    if let Ok(address) = node.parse::<IpAddr>() {
        return if wants(hints.family, &address) {
            Ok(alloc::vec![address])
        } else {
            Err(EAI_ADDRFAMILY)
        };
    }
    if hints.flags & AI_NUMERICHOST != 0 {
        return Err(EAI_NONAME);
    }
    resolve(node, v4, v6)
}

#[cfg(CONFIG_DNS_RESOLVER)]
fn resolve(name: &str, v4: bool, v6: bool) -> Result<Vec<IpAddr>, c_int> {
    use hermes::net::dns::{Family, ResolveError, resolve};
    use hermes::time::Timeout;
    let mut found = Vec::new();
    let mut worst = EAI_NONAME;
    for (asked, family) in [(v4, Family::V4), (v6, Family::V6)] {
        if !asked {
            continue;
        }
        match resolve(name, family, Timeout::from_millis(RESOLVE_MS)) {
            Ok(address) => found.push(address),
            // Of all that went wrong, what says most: a name that isn't there says least.
            Err(ResolveError::Dns(
                hermes_kcore::net::dns::DnsError::NotFound | hermes_kcore::net::dns::DnsError::NoAddress,
            )) => {}
            Err(ResolveError::TimedOut | ResolveError::NoServer) => worst = EAI_AGAIN,
            Err(_) => worst = EAI_FAIL,
        }
    }
    if found.is_empty() { Err(worst) } else { Ok(found) }
}

#[cfg(not(CONFIG_DNS_RESOLVER))]
fn resolve(_name: &str, _v4: bool, _v6: bool) -> Result<Vec<IpAddr>, c_int> {
    Err(EAI_FAIL)
}

fn lookup(node: Option<&str>, service: Option<&str>, hints: &Hints) -> Result<*mut AddrInfo, c_int> {
    let known = AI_PASSIVE | AI_CANONNAME | AI_NUMERICHOST | AI_V4MAPPED | AI_ALL | AI_ADDRCONFIG | AI_NUMERICSERV;
    if hints.flags & !known != 0 || (hints.flags & AI_CANONNAME != 0 && node.is_none()) {
        return Err(EAI_BADFLAGS);
    }
    if node.is_none() && service.is_none() {
        return Err(EAI_NONAME);
    }
    if !matches!(hints.family, AF_UNSPEC | AF_INET | AF_INET6) {
        return Err(EAI_FAMILY);
    }
    let kinds: &[(c_int, c_int)] = match (hints.socktype, hints.protocol) {
        (0, 0) => &[(SOCK_STREAM, IPPROTO_TCP), (SOCK_DGRAM, IPPROTO_UDP)],
        (0 | SOCK_STREAM, IPPROTO_TCP) | (SOCK_STREAM, 0) => &[(SOCK_STREAM, IPPROTO_TCP)],
        (0 | SOCK_DGRAM, IPPROTO_UDP) | (SOCK_DGRAM, 0) => &[(SOCK_DGRAM, IPPROTO_UDP)],
        _ => return Err(EAI_SOCKTYPE),
    };
    let port = port_of(service, hints.flags)?;
    let found = addresses(node, hints)?;
    let mut head: *mut AddrInfo = core::ptr::null_mut();
    // Built from the end, so that each points at the one after.
    for address in found.iter().rev() {
        for &(socktype, protocol) in kinds.iter().rev() {
            let (storage, addrlen) = sockaddr(*address, port);
            let entry = Box::new(Entry {
                info: AddrInfo {
                    flags: hints.flags,
                    family: if address.is_ipv4() { AF_INET } else { AF_INET6 },
                    socktype,
                    protocol,
                    addrlen,
                    addr: core::ptr::null_mut(),
                    canonname: core::ptr::null_mut(),
                    next: head,
                },
                address: storage,
                name: None,
            });
            let entry = Box::into_raw(entry);
            // SAFETY: just made, and only this has it.
            unsafe {
                (*entry).info.addr = (&raw mut (*entry).address).cast();
            }
            head = entry.cast();
        }
    }
    // POSIX: the canonical name, in the first answer. With no CNAMEs followed back, it's the name asked.
    if hints.flags & AI_CANONNAME != 0
        && let Some(node) = node
        && !head.is_null()
    {
        let mut name = Vec::with_capacity(node.len() + 1);
        name.extend_from_slice(node.as_bytes());
        name.push(0);
        let mut name = name.into_boxed_slice();
        let pointer = name.as_mut_ptr().cast::<c_char>();
        let entry = head.cast::<Entry>();
        // SAFETY: the first entry, just made; the name's on the heap, so it stays where it is when moved.
        unsafe {
            (*entry).name = Some(name);
            (*entry).info.canonname = pointer;
        }
    }
    if head.is_null() { Err(EAI_MEMORY) } else { Ok(head) }
}

/// # Safety
/// `text` is null or a C string.
unsafe fn text<'a>(text: *const c_char) -> Result<Option<&'a str>, c_int> {
    if text.is_null() {
        return Ok(None);
    }
    // SAFETY: as the caller says.
    let text = unsafe { CStr::from_ptr(text) };
    text.to_str().map(Some).map_err(|_| EAI_NONAME)
}

/// # Safety
/// `node` and `service` are null or C strings, `hints` null or an `addrinfo` C can read, and `result` somewhere
/// it can write a pointer.
#[unsafe(no_mangle)]
unsafe extern "C" fn getaddrinfo(
    node: *const c_char,
    service: *const c_char,
    hints: *const AddrInfo,
    result: *mut *mut AddrInfo,
) -> c_int {
    if result.is_null() {
        return EAI_FAIL;
    }
    let hints = if hints.is_null() {
        Hints {
            flags: AI_V4MAPPED | AI_ADDRCONFIG,
            family: AF_UNSPEC,
            socktype: 0,
            protocol: 0,
        }
    } else {
        // SAFETY: as the caller says.
        let hints = unsafe { &*hints };
        Hints {
            flags: hints.flags,
            family: hints.family,
            socktype: hints.socktype,
            protocol: hints.protocol,
        }
    };
    // SAFETY: as the caller says.
    let found = unsafe { text(node) }
        .and_then(|node| Ok((node, unsafe { text(service) }?)))
        .and_then(|(node, service)| lookup(node, service, &hints));
    match found {
        Ok(head) => {
            // SAFETY: as the caller says.
            unsafe { result.write(head) };
            0
        }
        Err(code) => code,
    }
}

/// # Safety
/// `list` is null or what `getaddrinfo` gave, not yet freed.
#[unsafe(no_mangle)]
unsafe extern "C" fn freeaddrinfo(mut list: *mut AddrInfo) {
    while !list.is_null() {
        // SAFETY: each is an `Entry` from `Box::into_raw` in `lookup`, whose first field it is.
        let entry = unsafe { Box::from_raw(list.cast::<Entry>()) };
        list = entry.info.next;
    }
}

#[unsafe(no_mangle)]
extern "C" fn gai_strerror(code: c_int) -> *const c_char {
    let text: &'static CStr = match code {
        0 => c"Success",
        EAI_BADFLAGS => c"Invalid flags",
        EAI_NONAME => c"Name or service not known",
        EAI_AGAIN => c"Temporary failure in name resolution",
        EAI_FAIL => c"Non-recoverable failure in name resolution",
        EAI_FAMILY => c"Address family not supported",
        EAI_SOCKTYPE => c"Socket type not supported",
        EAI_SERVICE => c"Service not supported for socket type",
        EAI_ADDRFAMILY => c"Address family for hostname not supported",
        EAI_MEMORY => c"Memory allocation failure",
        _ => c"Unknown error",
    };
    text.as_ptr()
}
