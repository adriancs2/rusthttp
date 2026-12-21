//! Incremental, zero-copy decoder for `Transfer-Encoding: chunked` (RFC 9112 §7.1).
//!
//! `decode()` returns zero-copy slices directly into the caller's input buffer without
//! intermediate heap allocations, while strictly validating chunk extensions and trailer bytes.
//! `feed()` is a convenience wrapper that appends decoded bytes into a `Vec<u8>`.

use super::chars::{hex_value, is_field_value_byte, is_tchar};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum State {
    Size,
    AfterSize,
    Extension,
    SizeLf,
    Data,
    DataCr,
    DataLf,
    TrailerStart,
    TrailerLine,
    TrailerLineLf,
    FinalLf,
    Done,
    Failed,
}

const MAX_LINE: usize = 4096;
const MAX_TRAILER: usize = 16 * 1024;

/// Result of a single zero-copy [`ChunkedDecoder::decode`] step.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChunkedStep<'a> {
    /// All available input was consumed; feed more bytes.
    NeedMoreData(usize),
    /// A zero-copy slice of decoded body bytes inside `input`, plus bytes consumed.
    Data { slice: &'a [u8], consumed: usize },
    /// Terminating zero-size chunk and trailers finished; remaining bytes belong to next request.
    Complete(usize),
    /// Malformed chunked framing.
    Error(&'static str),
}

/// Zero-copy incremental decoder for `Transfer-Encoding: chunked`.
#[derive(Debug)]
pub struct ChunkedDecoder {
    state: State,
    remaining: u64,
    digits: usize,
    line_len: usize,
    trailer_bytes: usize,
    pub allow_bare_lf: bool,
    err_msg: Option<&'static str>,
}

impl Default for ChunkedDecoder {
    fn default() -> Self {
        Self::new()
    }
}

impl ChunkedDecoder {
    pub fn new() -> Self {
        Self {
            state: State::Size,
            remaining: 0,
            digits: 0,
            line_len: 0,
            trailer_bytes: 0,
            allow_bare_lf: false,
            err_msg: None,
        }
    }

    /// True once the terminating zero-size chunk and trailer section have been read.
    pub fn is_done(&self) -> bool {
        self.state == State::Done
    }

    /// Zero-copy step: returns at most one body slice pointing into `input`.
    pub fn decode<'a>(&mut self, input: &'a [u8]) -> ChunkedStep<'a> {
        let mut pos = 0;
        loop {
            match self.state {
                State::Done => return ChunkedStep::Complete(pos),
                State::Failed => return ChunkedStep::Error(self.err_msg.unwrap_or("Malformed chunked body")),
                State::Data => {
                    if pos >= input.len() {
                        return ChunkedStep::NeedMoreData(pos);
                    }
                    let avail = (input.len() - pos) as u64;
                    let take = avail.min(self.remaining) as usize;
                    let slice = &input[pos..pos + take];
                    pos += take;
                    self.remaining -= take as u64;
                    if self.remaining == 0 {
                        self.state = State::DataCr;
                    }
                    return ChunkedStep::Data { slice, consumed: pos };
                }
                _ => {}
            }

            if pos >= input.len() {
                return ChunkedStep::NeedMoreData(pos);
            }
            let b = input[pos];
            pos += 1;

            match self.state {
                State::Size => {
                    self.line_len += 1;
                    if self.line_len > MAX_LINE {
                        return self.fail("Chunk size line too long");
                    }
                    if let Some(h) = hex_value(b) {
                        if self.remaining > (u64::MAX >> 4) {
                            return self.fail("Chunk size too large");
                        }
                        self.remaining = (self.remaining << 4) | (h as u64);
                        self.digits += 1;
                        continue;
                    }
                    if self.digits == 0 {
                        return self.fail("Invalid chunk size");
                    }
                    match b {
                        b' ' | b'\t' => self.state = State::AfterSize,
                        b';' => self.state = State::Extension,
                        b'\r' => self.state = State::SizeLf,
                        b'\n' if self.allow_bare_lf => self.end_size_line(),
                        _ => return self.fail("Invalid chunk size line"),
                    }
                }
                State::AfterSize => {
                    self.line_len += 1;
                    if self.line_len > MAX_LINE {
                        return self.fail("Chunk size line too long");
                    }
                    match b {
                        b' ' | b'\t' => {}
                        b';' => self.state = State::Extension,
                        b'\r' => self.state = State::SizeLf,
                        b'\n' if self.allow_bare_lf => self.end_size_line(),
                        _ => return self.fail("Invalid chunk size line"),
                    }
                }
                State::Extension => {
                    self.line_len += 1;
                    if self.line_len > MAX_LINE {
                        return self.fail("Chunk extension too long");
                    }
                    match b {
                        b'\r' => self.state = State::SizeLf,
                        b'\n' if self.allow_bare_lf => self.end_size_line(),
                        _ if is_field_value_byte(b) => {}
                        _ => return self.fail("Invalid character in chunk extension"),
                    }
                }
                State::SizeLf => {
                    if b != b'\n' {
                        return self.fail("Bare CR in chunk size line");
                    }
                    self.end_size_line();
                }
                State::DataCr => match b {
                    b'\r' => self.state = State::DataLf,
                    b'\n' if self.allow_bare_lf => self.start_next_chunk(),
                    _ => return self.fail("Missing CRLF after chunk data"),
                },
                State::DataLf => {
                    if b != b'\n' {
                        return self.fail("Missing LF after chunk data");
                    }
                    self.start_next_chunk();
                }
                State::TrailerStart => match b {
                    b'\r' => self.state = State::FinalLf,
                    b'\n' if self.allow_bare_lf => self.state = State::Done,
                    _ if is_tchar(b) => {
                        self.trailer_bytes += 1;
                        if self.trailer_bytes > MAX_TRAILER {
                            return self.fail("Chunked trailer section too large");
                        }
                        self.state = State::TrailerLine;
                    }
                    _ => return self.fail("Invalid trailer field"),
                },
                State::TrailerLine => {
                    self.trailer_bytes += 1;
                    if self.trailer_bytes > MAX_TRAILER {
                        return self.fail("Chunked trailer section too large");
                    }
                    match b {
                        b'\r' => self.state = State::TrailerLineLf,
                        b'\n' if self.allow_bare_lf => self.state = State::TrailerStart,
                        _ if is_field_value_byte(b) => {}
                        _ => return self.fail("Invalid character in trailer"),
                    }
                }
                State::TrailerLineLf => {
                    if b != b'\n' {
                        return self.fail("Bare CR in trailer");
                    }
                    self.state = State::TrailerStart;
                }
                State::FinalLf => {
                    if b != b'\n' {
                        return self.fail("Bare CR after last chunk");
                    }
                    self.state = State::Done;
                }
                State::Data | State::Done | State::Failed => unreachable!(),
            }
        }
    }

    /// Decodes as much of `input` as possible into `out`, returning total bytes consumed.
    pub fn feed(&mut self, input: &[u8], out: &mut Vec<u8>) -> Result<usize, &'static str> {
        let mut total = 0;
        while total < input.len() || self.state == State::Done {
            match self.decode(&input[total..]) {
                ChunkedStep::Data { slice, consumed } => {
                    out.extend_from_slice(slice);
                    total += consumed;
                }
                ChunkedStep::NeedMoreData(consumed) => {
                    total += consumed;
                    break;
                }
                ChunkedStep::Complete(consumed) => {
                    total += consumed;
                    break;
                }
                ChunkedStep::Error(msg) => return Err(msg),
            }
        }
        Ok(total)
    }

    fn end_size_line(&mut self) {
        self.line_len = 0;
        self.digits = 0;
        self.state = if self.remaining == 0 {
            State::TrailerStart
        } else {
            State::Data
        };
    }

    fn start_next_chunk(&mut self) {
        self.remaining = 0;
        self.digits = 0;
        self.line_len = 0;
        self.state = State::Size;
    }

    fn fail<'a>(&mut self, msg: &'static str) -> ChunkedStep<'a> {
        self.state = State::Failed;
        self.err_msg = Some(msg);
        ChunkedStep::Error(msg)
    }
}
