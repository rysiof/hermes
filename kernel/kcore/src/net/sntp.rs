//! SNTP, after Zephyr's `net/lib/sntp`: RFC 4330's one question and one answer. A clock is only worth setting
//! from an answer to the question that was asked, so the origin time has to be what this end sent, and the
//! server has to be one that claims to know.

pub const PORT: u16 = 123;
pub const MESSAGE: usize = 48;
/// Seconds from 1900, which NTP counts from, to 1970, which everything else does.
const UNIX_OFFSET: u64 = 2_208_988_800;
const VERSION: u8 = 4;
const MODE_CLIENT: u8 = 3;
const MODE_SERVER: u8 = 4;
/// An unsynchronised clock says so with both of these bits.
const LEAP_UNSYNCHRONISED: u8 = 3;

/// A time from a server.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Time {
    /// Since 1970.
    pub seconds: u64,
    /// Of 2^32 parts of a second.
    pub fraction: u32,
}

/// What's wrong with an answer.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum SntpError {
    /// Too short, from the wrong kind of thing, or with nothing in it.
    Malformed,
    /// It isn't to what was asked.
    WrongOrigin,
    /// The server says not to believe it, and maybe why, which is what's in its reference ID.
    NotSynchronised,
}

/// Writes a request, with the number that has to come back in the answer. That's supposed to be the time
/// here, for working out how long things took, which this has no use for, and anything unguessable will do.
pub fn encode_request(out: &mut [u8; MESSAGE], origin: u64) {
    out.fill(0);
    out[0] = (VERSION << 3) | MODE_CLIENT;
    out[40..48].copy_from_slice(&origin.to_be_bytes());
}

/// Finds the time in an answer to the request with that number.
pub fn parse_response(message: &[u8], origin: u64) -> Result<Time, SntpError> {
    if message.len() < MESSAGE {
        return Err(SntpError::Malformed);
    }
    let first = message[0];
    if first & 7 != MODE_SERVER {
        return Err(SntpError::Malformed);
    }
    if !(3..=4).contains(&((first >> 3) & 7)) {
        return Err(SntpError::Malformed);
    }
    if message[24..32] != origin.to_be_bytes() {
        return Err(SntpError::WrongOrigin);
    }
    // A stratum of 0 is the "kiss of death": go away.
    if first >> 6 == LEAP_UNSYNCHRONISED || message[1] == 0 {
        return Err(SntpError::NotSynchronised);
    }
    let seconds = u32::from_be_bytes([message[40], message[41], message[42], message[43]]);
    let fraction = u32::from_be_bytes([message[44], message[45], message[46], message[47]]);
    if seconds == 0 && fraction == 0 {
        return Err(SntpError::Malformed);
    }
    // After 2036 its era will have rolled over: RFC 4330 has times below this as being from the next one.
    let seconds = if u64::from(seconds) < UNIX_OFFSET {
        u64::from(seconds) + (1u64 << 32)
    } else {
        u64::from(seconds)
    };
    Ok(Time {
        seconds: seconds - UNIX_OFFSET,
        fraction,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::Rng;

    const ORIGIN: u64 = 0x0123_4567_89ab_cdef;

    fn answer(seconds: u32) -> [u8; MESSAGE] {
        let mut out = [0; MESSAGE];
        out[0] = (4 << 3) | MODE_SERVER;
        out[1] = 2;
        out[24..32].copy_from_slice(&ORIGIN.to_be_bytes());
        out[40..44].copy_from_slice(&seconds.to_be_bytes());
        out[44..48].copy_from_slice(&0x8000_0000u32.to_be_bytes());
        out
    }

    #[test]
    fn a_request_says_what_it_should() {
        let mut out = [0xff; MESSAGE];
        encode_request(&mut out, ORIGIN);
        assert_eq!(out[0], 0x23);
        assert_eq!(out[1..40], [0; 39]);
        assert_eq!(out[40..48], ORIGIN.to_be_bytes());
    }

    #[test]
    fn a_time_comes_out_counted_from_1970() {
        // 2020-01-01T00:00:00Z.
        let time = parse_response(&answer((1_577_836_800 + UNIX_OFFSET) as u32), ORIGIN).unwrap();
        assert_eq!(time.seconds, 1_577_836_800);
        assert_eq!(time.fraction, 0x8000_0000);
    }

    #[test]
    fn past_2036_it_still_does() {
        // 0 seconds into the next era, plus 1000.
        let time = parse_response(&answer(1000), ORIGIN).unwrap();
        assert_eq!(time.seconds, (1u64 << 32) + 1000 - UNIX_OFFSET);
    }

    #[test]
    fn what_shouldnt_be_believed_isnt() {
        let good = answer(3_900_000_000);
        assert_eq!(parse_response(&good[..47], ORIGIN), Err(SntpError::Malformed));
        assert_eq!(parse_response(&good, ORIGIN + 1), Err(SntpError::WrongOrigin));
        let mut bad = good;
        bad[0] = (bad[0] & !7) | MODE_CLIENT;
        assert_eq!(parse_response(&bad, ORIGIN), Err(SntpError::Malformed));
        let mut bad = good;
        bad[0] = (7 << 3) | MODE_SERVER;
        assert_eq!(parse_response(&bad, ORIGIN), Err(SntpError::Malformed));
        let mut bad = good;
        bad[1] = 0;
        assert_eq!(parse_response(&bad, ORIGIN), Err(SntpError::NotSynchronised));
        let mut bad = good;
        bad[0] |= 0xc0;
        assert_eq!(parse_response(&bad, ORIGIN), Err(SntpError::NotSynchronised));
        let mut bad = good;
        bad[40..48].fill(0);
        assert_eq!(parse_response(&bad, ORIGIN), Err(SntpError::Malformed));
    }

    #[test]
    fn nothing_anyone_sends_panics_it() {
        let mut rng = Rng::new(9);
        for _ in 0..100_000 {
            let message: std::vec::Vec<u8> = (0..rng.below(64)).map(|_| rng.next() as u8).collect();
            let _ = parse_response(&message, rng.next());
        }
    }
}
