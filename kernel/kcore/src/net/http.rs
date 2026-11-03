//! HTTP/1.1's framing, after Zephyr's `net/lib/http`: reading requests' and responses' heads, and a chunked
//! body, from what's come in so far. Nothing here assumes a head will ever end or a number will ever fit:
//! there's no end to what a far end can send, and it's the caller's buffer that says how much is enough.

/// What's wrong with a message.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum HttpError {
    /// It isn't HTTP.
    Malformed,
    /// It's more than the buffer it was to fit in.
    TooLong,
}

/// One of a message's headers.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Header<'a> {
    pub name: &'a str,
    pub value: &'a str,
}

/// A message's headers, in the order that they came.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Headers<'a>(&'a str);

impl<'a> Headers<'a> {
    pub fn iter(&self) -> impl Iterator<Item = Header<'a>> + use<'a> {
        self.0
            .split("\r\n")
            .filter_map(|line| line.split_once(':'))
            .map(|(name, value)| Header {
                name,
                value: value.trim_matches([' ', '\t']),
            })
    }

    /// The first with this name, which has no case.
    pub fn get(&self, name: &str) -> Option<&'a str> {
        self.iter()
            .find(|header| header.name.eq_ignore_ascii_case(name))
            .map(|header| header.value)
    }

    /// Says how long a body is by `Content-Length`, if it does. Saying so twice differently, or something
    /// that isn't a number, is how requests get smuggled past a proxy, so that's not believed.
    pub fn content_length(&self) -> Result<Option<usize>, HttpError> {
        let mut found = None;
        for header in self.iter() {
            if header.name.eq_ignore_ascii_case("content-length") {
                if header.value.is_empty() || !header.value.bytes().all(|byte| byte.is_ascii_digit()) {
                    return Err(HttpError::Malformed);
                }
                let value = header.value.parse::<usize>().map_err(|_| HttpError::Malformed)?;
                if found.is_some_and(|earlier| earlier != value) {
                    return Err(HttpError::Malformed);
                }
                found = Some(value);
            }
        }
        Ok(found)
    }

    /// Whether the last of what `Transfer-Encoding` says is `chunked`, which is all it's any use for here.
    pub fn is_chunked(&self) -> bool {
        self.get("transfer-encoding")
            .and_then(|value| value.rsplit(',').next())
            .is_some_and(|last| last.trim().eq_ignore_ascii_case("chunked"))
    }
}

/// What a head has in common.
fn split_head(data: &[u8]) -> Result<Option<(&str, &str, usize)>, HttpError> {
    let Some(end) = data.windows(4).position(|window| window == b"\r\n\r\n") else {
        return Ok(None);
    };
    let head = core::str::from_utf8(&data[..end]).map_err(|_| HttpError::Malformed)?;
    let (first, rest) = head.split_once("\r\n").unwrap_or((head, ""));
    // A line with no colon in it, or starting with white space as an old-fashioned continuation does.
    for line in rest.split("\r\n").filter(|line| !line.is_empty()) {
        match line.split_once(':') {
            Some((name, _)) if !name.is_empty() && !name.starts_with([' ', '\t']) && !name.ends_with([' ', '\t']) => {}
            _ => return Err(HttpError::Malformed),
        }
    }
    Ok(Some((first, rest, end + 4)))
}

/// A response's head.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ResponseHead<'a> {
    pub status: u16,
    pub reason: &'a str,
    pub headers: Headers<'a>,
    /// How long it was, with the blank line.
    pub length: usize,
}

impl<'a> ResponseHead<'a> {
    /// Reads a response's head from what's come in so far, or says there's more to come.
    pub fn parse(data: &'a [u8]) -> Result<Option<Self>, HttpError> {
        let Some((first, rest, length)) = split_head(data)? else {
            return Ok(None);
        };
        let (version, after) = first.split_once(' ').ok_or(HttpError::Malformed)?;
        if !version.starts_with("HTTP/1.") {
            return Err(HttpError::Malformed);
        }
        let (status, reason) = after.split_once(' ').unwrap_or((after, ""));
        if status.len() != 3 || !status.bytes().all(|byte| byte.is_ascii_digit()) {
            return Err(HttpError::Malformed);
        }
        Ok(Some(Self {
            status: status.parse().map_err(|_| HttpError::Malformed)?,
            reason,
            headers: Headers(rest),
            length,
        }))
    }
}

/// A request's head.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RequestHead<'a> {
    pub method: &'a str,
    pub target: &'a str,
    pub headers: Headers<'a>,
    /// How long it was, with the blank line.
    pub length: usize,
}

impl<'a> RequestHead<'a> {
    /// Reads a request's head from what's come in so far, or says there's more to come.
    pub fn parse(data: &'a [u8]) -> Result<Option<Self>, HttpError> {
        let Some((first, rest, length)) = split_head(data)? else {
            return Ok(None);
        };
        let mut parts = first.split(' ');
        let (Some(method), Some(target), Some(version), None) =
            (parts.next(), parts.next(), parts.next(), parts.next())
        else {
            return Err(HttpError::Malformed);
        };
        if method.is_empty() || !method.bytes().all(|byte| byte.is_ascii_uppercase()) {
            return Err(HttpError::Malformed);
        }
        if !version.starts_with("HTTP/1.") || !target.starts_with('/') {
            return Err(HttpError::Malformed);
        }
        Ok(Some(Self {
            method,
            target,
            headers: Headers(rest),
            length,
        }))
    }
}

/// A chunked body's framing. Takes in what's arrived, says what of it is data, and knows when it's over.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ChunkedDecoder {
    state: ChunkState,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ChunkState {
    Size { value: usize, any: bool },
    Extension { value: usize },
    SizeEnd { value: usize },
    Data { left: usize },
    DataEnd,
    DataEndLf,
    Trailer { at_start: bool },
    TrailerEnd { blank: bool },
    Done,
}

/// How far a [`ChunkedDecoder::feed`] got.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Decoded {
    /// How much of what was given has been looked at, up to the end of the data found.
    pub consumed: usize,
    /// Where that data is in what was given, if any was found.
    pub data: (usize, usize),
}

impl ChunkedDecoder {
    pub const fn new() -> Self {
        Self {
            state: ChunkState::Size { value: 0, any: false },
        }
    }

    pub fn is_done(&self) -> bool {
        self.state == ChunkState::Done
    }

    /// Goes through what's given, as far as the next piece of data or the end. Call it again with the rest.
    pub fn feed(&mut self, input: &[u8]) -> Result<Decoded, HttpError> {
        let mut at = 0;
        while at < input.len() {
            let byte = input[at];
            match self.state {
                ChunkState::Size { value, any } => match (byte as char).to_digit(16) {
                    Some(digit) => {
                        let value = value
                            .checked_mul(16)
                            .and_then(|v| v.checked_add(digit as usize))
                            .ok_or(HttpError::Malformed)?;
                        self.state = ChunkState::Size { value, any: true };
                    }
                    None if any && byte == b';' => self.state = ChunkState::Extension { value },
                    None if any && byte == b'\r' => self.state = ChunkState::SizeEnd { value },
                    None => return Err(HttpError::Malformed),
                },
                ChunkState::Extension { value } => {
                    if byte == b'\r' {
                        self.state = ChunkState::SizeEnd { value };
                    }
                }
                ChunkState::SizeEnd { value } => {
                    if byte != b'\n' {
                        return Err(HttpError::Malformed);
                    }
                    self.state = if value == 0 {
                        ChunkState::Trailer { at_start: true }
                    } else {
                        ChunkState::Data { left: value }
                    };
                }
                ChunkState::Data { left } => {
                    let count = left.min(input.len() - at);
                    let start = at;
                    at += count;
                    self.state = if count == left {
                        ChunkState::DataEnd
                    } else {
                        ChunkState::Data { left: left - count }
                    };
                    return Ok(Decoded {
                        consumed: at,
                        data: (start, at),
                    });
                }
                ChunkState::DataEnd => {
                    if byte != b'\r' {
                        return Err(HttpError::Malformed);
                    }
                    self.state = ChunkState::DataEndLf;
                }
                ChunkState::DataEndLf => {
                    if byte != b'\n' {
                        return Err(HttpError::Malformed);
                    }
                    self.state = ChunkState::Size { value: 0, any: false };
                }
                ChunkState::Trailer { at_start } => {
                    if byte == b'\r' {
                        self.state = ChunkState::TrailerEnd { blank: at_start };
                    } else {
                        self.state = ChunkState::Trailer { at_start: false };
                    }
                }
                ChunkState::TrailerEnd { blank } => {
                    if byte != b'\n' {
                        return Err(HttpError::Malformed);
                    }
                    if blank {
                        self.state = ChunkState::Done;
                        return Ok(Decoded {
                            consumed: at + 1,
                            data: (0, 0),
                        });
                    }
                    self.state = ChunkState::Trailer { at_start: true };
                }
                ChunkState::Done => {
                    return Ok(Decoded {
                        consumed: at,
                        data: (0, 0),
                    });
                }
            }
            at += 1;
        }
        Ok(Decoded {
            consumed: at,
            data: (0, 0),
        })
    }
}

impl Default for ChunkedDecoder {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::Rng;
    use std::vec::Vec;

    #[test]
    fn a_response_head_is_read() {
        let text = b"HTTP/1.1 404 Not Found\r\nContent-Length: 5\r\nX-Thing:  spaced \r\n\r\nhello";
        let head = ResponseHead::parse(text).unwrap().unwrap();
        assert_eq!(head.status, 404);
        assert_eq!(head.reason, "Not Found");
        assert_eq!(head.headers.get("content-length"), Some("5"));
        assert_eq!(head.headers.get("X-THING"), Some("spaced"));
        assert_eq!(head.headers.get("missing"), None);
        assert_eq!(head.headers.content_length(), Ok(Some(5)));
        assert_eq!(&text[head.length..], b"hello");
    }

    #[test]
    fn a_response_with_no_reason_is_fine() {
        let head = ResponseHead::parse(b"HTTP/1.1 204\r\n\r\n").unwrap().unwrap();
        assert_eq!(head.status, 204);
        assert_eq!(head.reason, "");
        assert_eq!(head.headers.content_length(), Ok(None));
    }

    #[test]
    fn a_partial_head_needs_more() {
        let whole = b"HTTP/1.1 200 OK\r\nA: b\r\n\r\n";
        for length in 0..whole.len() {
            assert_eq!(ResponseHead::parse(&whole[..length]), Ok(None), "{length}");
        }
        assert!(ResponseHead::parse(whole).unwrap().is_some());
    }

    #[test]
    fn bad_responses_are_refused() {
        for bad in [
            &b"HTTP/2 200 OK\r\n\r\n"[..],
            b"HTTP/1.1 20 OK\r\n\r\n",
            b"HTTP/1.1 abc OK\r\n\r\n",
            b"NONSENSE\r\n\r\n",
            b"HTTP/1.1 200 OK\r\nno colon\r\n\r\n",
            b"HTTP/1.1 200 OK\r\n: no name\r\n\r\n",
            b"HTTP/1.1 200 OK\r\n continued: x\r\n\r\n",
            b"HTTP/1.1 200 OK\r\nspace : x\r\n\r\n",
            b"HTTP/1.1 200 \xff\xfe\r\n\r\n",
        ] {
            assert_eq!(ResponseHead::parse(bad), Err(HttpError::Malformed), "{bad:x?}");
        }
    }

    #[test]
    fn a_length_that_lies_or_isnt_one_is_refused() {
        let check = |text: &str| Headers(text).content_length();
        assert_eq!(check("Content-Length: 7"), Ok(Some(7)));
        assert_eq!(check("Content-Length: 7\r\nContent-Length: 7"), Ok(Some(7)));
        assert_eq!(
            check("Content-Length: 7\r\nContent-Length: 8"),
            Err(HttpError::Malformed)
        );
        assert_eq!(check("Content-Length: -1"), Err(HttpError::Malformed));
        assert_eq!(check("Content-Length: +1"), Err(HttpError::Malformed));
        assert_eq!(check("Content-Length: 1 2"), Err(HttpError::Malformed));
        assert_eq!(check("Content-Length: "), Err(HttpError::Malformed));
        assert_eq!(
            check("Content-Length: 99999999999999999999999"),
            Err(HttpError::Malformed)
        );
    }

    #[test]
    fn chunked_is_only_if_its_the_last_coding() {
        assert!(Headers("Transfer-Encoding: chunked").is_chunked());
        assert!(Headers("Transfer-Encoding: gzip, Chunked").is_chunked());
        assert!(!Headers("Transfer-Encoding: chunked, gzip").is_chunked());
        assert!(!Headers("A: b").is_chunked());
    }

    #[test]
    fn a_request_head_is_read() {
        let text = b"GET /a/b?c=d HTTP/1.1\r\nHost: here\r\n\r\n";
        let head = RequestHead::parse(text).unwrap().unwrap();
        assert_eq!(head.method, "GET");
        assert_eq!(head.target, "/a/b?c=d");
        assert_eq!(head.headers.get("host"), Some("here"));
        assert_eq!(head.length, text.len());
    }

    #[test]
    fn bad_requests_are_refused() {
        for bad in [
            &b"get / HTTP/1.1\r\n\r\n"[..],
            b"GET HTTP/1.1\r\n\r\n",
            b"GET /  HTTP/1.1\r\n\r\n",
            b"GET / HTTP/1.1 extra\r\n\r\n",
            b"GET nopath HTTP/1.1\r\n\r\n",
            b"GET / HTTP/2\r\n\r\n",
            b" / HTTP/1.1\r\n\r\n",
        ] {
            assert_eq!(RequestHead::parse(bad), Err(HttpError::Malformed), "{bad:x?}");
        }
    }

    fn dechunk(body: &[u8], step: usize) -> Result<(Vec<u8>, usize), HttpError> {
        let mut decoder = ChunkedDecoder::new();
        let mut out = Vec::new();
        let mut at = 0;
        while at < body.len() && !decoder.is_done() {
            let piece = &body[at..(at + step).min(body.len())];
            let mut used = 0;
            while used < piece.len() && !decoder.is_done() {
                let decoded = decoder.feed(&piece[used..])?;
                out.extend_from_slice(&piece[used..][decoded.data.0..decoded.data.1]);
                used += decoded.consumed;
            }
            at += used;
        }
        assert!(decoder.is_done(), "it never got to the end");
        Ok((out, at))
    }

    #[test]
    fn chunked_comes_out_the_same_however_it_arrives() {
        let body = b"5\r\nhello\r\n6;name=value\r\n world\r\nA\r\n0123456789\r\n0\r\nTrailer: yes\r\n\r\nNEXT";
        for step in [1, 2, 3, 5, 7, 11, 1000] {
            let (out, used) = dechunk(body, step).unwrap();
            assert_eq!(out, b"hello world0123456789", "{step}");
            if step == 1 {
                assert_eq!(&body[used..], b"NEXT");
            }
        }
    }

    #[test]
    fn bad_chunks_are_refused() {
        for bad in [
            &b"xyz\r\n"[..],
            b"\r\n",
            b"5\nhello",
            b"5\r\nhelloX\r\n",
            b"5\r\nhello\rX",
            b"ffffffffffffffffffffffffff\r\n",
            b"0\r\nA\rB",
        ] {
            let mut decoder = ChunkedDecoder::new();
            let mut at = 0;
            let mut result = Ok(());
            while at < bad.len() {
                match decoder.feed(&bad[at..]) {
                    Ok(decoded) => at += decoded.consumed.max(1),
                    Err(error) => {
                        result = Err(error);
                        break;
                    }
                }
            }
            assert_eq!(result, Err(HttpError::Malformed), "{bad:x?}");
        }
    }

    #[test]
    fn nothing_anyone_sends_panics_it() {
        let mut rng = Rng::new(13);
        let seeds: [&[u8]; 3] = [
            b"HTTP/1.1 200 OK\r\nContent-Length: 5\r\nA: b\r\n\r\nhello",
            b"GET / HTTP/1.1\r\nHost: x\r\n\r\n",
            b"5\r\nhello\r\n0\r\n\r\n",
        ];
        for _ in 0..200_000 {
            let mut data = seeds[rng.below(3) as usize].to_vec();
            for _ in 0..rng.below(4) {
                let at = rng.below(data.len() as u64) as usize;
                data[at] = rng.next() as u8;
            }
            if let Ok(Some(head)) = ResponseHead::parse(&data) {
                let _ = head.headers.content_length();
                let _ = head.headers.is_chunked();
                let _ = head.headers.iter().count();
            }
            let _ = RequestHead::parse(&data);
            let mut decoder = ChunkedDecoder::new();
            let mut at = 0;
            while at < data.len() {
                match decoder.feed(&data[at..]) {
                    Ok(decoded) if decoded.consumed > 0 => at += decoded.consumed,
                    _ => break,
                }
            }
        }
    }
}
