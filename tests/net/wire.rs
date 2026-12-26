// A stream of the test's own under a client, which says what a peer would, and stops taking bytes where it's told to: what
// a network does only now and then, each time.

use alloc::vec::Vec;
use core::cell::RefCell;
use hermes::net::socket::SocketError;
use hermes::net::stream::ByteStream;
use hermes::time::Timeout;

const SOON: Timeout = Timeout::from_millis(50);

type Greeting = fn(&[u8]) -> Vec<u8>;

/// The other end.
#[derive(Default)]
struct Peer {
    /// What it's said that hasn't been read yet.
    says: Vec<u8>,
    /// What it's been sent.
    heard: Vec<u8>,
    /// How much more it takes, if there's an end to that.
    room: Option<usize>,
    /// What it says to the first thing it's sent, if that isn't known before.
    greets: Option<Greeting>,
    /// When, by `uptime_millis`, it starts taking all there is again, and what it says then.
    then: Option<(u64, Vec<u8>)>,
    /// What it says once it's been sent this many bytes.
    later: Option<(usize, Vec<u8>)>,
    /// It takes nothing while there's something it's said that hasn't been read.
    stubborn: bool,
    /// How much it takes in a millisecond, if there's an end to that, and what it's taken in which.
    pace: Option<usize>,
    taken: (u64, usize),
    /// It has nothing more to say, once this has all been read, and goes on taking what comes.
    ended: bool,
    /// It's gone, and nothing can be written to it.
    gone: bool,
}

impl Peer {
    fn go_on(&mut self) {
        if let Some((_, says)) = self.then.take_if(|(at, _)| hermes::time::uptime_millis() >= *at) {
            self.room = None;
            self.says.extend_from_slice(&says);
        }
    }

    /// How much it takes at the moment.
    fn takes(&mut self) -> usize {
        if self.stubborn && !self.says.is_empty() {
            return 0;
        }
        let pace = self.pace.map_or(usize::MAX, |pace| pace - self.taken_now());
        pace.min(self.room.unwrap_or(usize::MAX))
    }

    /// How much it's taken in this millisecond.
    fn taken_now(&mut self) -> usize {
        let now = hermes::time::uptime_millis();
        if self.taken.0 != now {
            self.taken = (now, 0);
        }
        self.taken.1
    }
}

struct Wire<'a>(&'a RefCell<Peer>);

impl ByteStream for Wire<'_> {
    type Error = SocketError;

    fn read(&mut self, out: &mut [u8], timeout: Timeout) -> Result<usize, SocketError> {
        let mut peer = self.0.borrow_mut();
        peer.go_on();
        if let Some(greets) = peer.greets.take() {
            peer.says = greets(&peer.heard);
        }
        let count = out.len().min(peer.says.len());
        if count == 0 && peer.ended {
            return Ok(0);
        }
        if count == 0 {
            return Err(ran_out(timeout));
        }
        out[..count].copy_from_slice(&peer.says[..count]);
        peer.says.drain(..count);
        Ok(count)
    }

    fn write(&mut self, data: &[u8], timeout: Timeout) -> Result<usize, SocketError> {
        let mut peer = self.0.borrow_mut();
        while timeout != Timeout::NoWait && peer.pace.is_some_and(|pace| peer.taken_now() == pace) {
            hermes::thread::sleep(1);
        }
        peer.go_on();
        if peer.gone {
            return Err(SocketError::Reset);
        }
        let count = data.len().min(peer.takes());
        if count == 0 {
            return Err(ran_out(timeout));
        }
        peer.heard.extend_from_slice(&data[..count]);
        peer.room = peer.room.map(|room| room - count);
        peer.taken.1 += count;
        let heard = peer.heard.len();
        if let Some((_, says)) = peer.later.take_if(|(after, _)| heard >= *after) {
            peer.says.extend_from_slice(&says);
        }
        Ok(count)
    }

    fn write_all(&mut self, mut data: &[u8], timeout: Timeout) -> Result<(), SocketError> {
        while !data.is_empty() {
            let count = self.write(data, timeout)?;
            data = &data[count..];
        }
        Ok(())
    }

    fn shutdown(&mut self, _timeout: Timeout) -> Result<(), SocketError> {
        Ok(())
    }

    fn is_would_block(error: SocketError) -> bool {
        error == SocketError::WouldBlock
    }

    fn is_timeout(error: SocketError) -> bool {
        matches!(error, SocketError::TimedOut | SocketError::WouldBlock)
    }
}

/// Time running out, once it all has.
fn ran_out(timeout: Timeout) -> SocketError {
    if timeout == Timeout::NoWait {
        return SocketError::WouldBlock;
    }
    let Timeout::Ticks(ticks) = timeout else {
        panic!("nothing more is coming, and this would wait for it for good");
    };
    let end = hermes::time::now() + ticks;
    while hermes::time::now() < end {
        hermes::thread::sleep(1);
    }
    SocketError::TimedOut
}
