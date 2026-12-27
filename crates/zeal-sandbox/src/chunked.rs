//! Finds the end of a chunked HTTP/1.1 body. The bytes are passed on as they are, so the
//! scanner takes only framing that every server reads in the same way.

/// Longest chunk size in hex digits, which a `u64` holds.
const MAX_SIZE_DIGITS: u8 = 16;

#[derive(Clone, Copy, Debug)]
enum State {
    Size { digits: u8, value: u64 },
    Extension { size: u64 },
    SizeEnd { size: u64 },
    Data { left: u64 },
    DataCr,
    DataLf,
    TrailerStart,
    Trailer,
    TrailerEnd,
    BodyEnd,
    Done,
}

/// Follows the framing of one body.
#[derive(Debug)]
pub(crate) struct ChunkScanner(State);

/// The body breaks the framing.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Malformed;

const SIZE: State = State::Size {
    digits: 0,
    value: 0,
};

impl ChunkScanner {
    pub(crate) fn new() -> Self {
        Self(SIZE)
    }

    /// Reads the next bytes of the connection. Returns how many of them belong to the body.
    pub(crate) fn scan(&mut self, bytes: &[u8]) -> Result<usize, Malformed> {
        let mut at = 0;
        while at < bytes.len() && !matches!(self.0, State::Done) {
            if let State::Data { left } = self.0 {
                let rest = (bytes.len() - at) as u64;
                let taken = left.min(rest);
                at += taken as usize;
                self.0 = if taken == left {
                    State::DataCr
                } else {
                    State::Data { left: left - taken }
                };
                continue;
            }
            self.0 = step(self.0, bytes[at])?;
            at += 1;
        }
        Ok(at)
    }
}

fn step(state: State, byte: u8) -> Result<State, Malformed> {
    let text = byte == b'\t' || (byte >= b' ' && byte != 0x7f);
    Ok(match (state, byte) {
        (State::Size { digits, value }, _) if byte.is_ascii_hexdigit() => {
            if digits == MAX_SIZE_DIGITS {
                return Err(Malformed);
            }
            let digit = char::from(byte).to_digit(16).ok_or(Malformed)?;
            State::Size {
                digits: digits + 1,
                value: value << 4 | u64::from(digit),
            }
        }
        (State::Size { digits: 1.., value }, b'\r') => State::SizeEnd { size: value },
        (State::Size { digits: 1.., value }, b';') => State::Extension { size: value },
        (State::Extension { size }, b'\r') => State::SizeEnd { size },
        (State::Extension { size }, _) if text => State::Extension { size },
        (State::SizeEnd { size: 0 }, b'\n') => State::TrailerStart,
        (State::SizeEnd { size }, b'\n') => State::Data { left: size },
        (State::DataCr, b'\r') => State::DataLf,
        (State::DataLf, b'\n') => SIZE,
        (State::TrailerStart, b'\r') => State::BodyEnd,
        (State::TrailerStart | State::Trailer, _) if text => State::Trailer,
        (State::Trailer, b'\r') => State::TrailerEnd,
        (State::TrailerEnd, b'\n') => State::TrailerStart,
        (State::BodyEnd, b'\n') => State::Done,
        _ => return Err(Malformed),
    })
}
