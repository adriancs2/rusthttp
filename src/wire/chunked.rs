//! Incremental decoder for `Transfer-Encoding: chunked` (RFC 9112 §7.1).
//!
//! ```text
//! 7\r\n
//! part 1\n\r\n      <- a chunk: hex size, CRLF, data, CRLF
//! 0\r\n
//! \r\n              <- the zero-size chunk and an empty line end the body
//! ```

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum State {
    Size,
    Data,
    DataCr,
    DataLf,
    Trailer,
    Done,
}

const MAX_LINE: usize = 4096;
const MAX_TRAILER: usize = 16 * 1024;

/// Feed it bytes as they arrive; it appends decoded data and reports how much it consumed.
#[derive(Debug)]
pub struct ChunkedDecoder {
    state: State,
    remaining: u64,
    line: Vec<u8>,
    trailer_bytes: usize,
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
            line: Vec::new(),
            trailer_bytes: 0,
        }
    }

    /// True once the terminating zero-size chunk and trailer section have been read.
    pub fn is_done(&self) -> bool {
        self.state == State::Done
    }

    /// Decodes as much of `input` as possible into `out`.
    ///
    /// Returns the number of bytes consumed. It stops right after the end of the body, so any
    /// remaining bytes belong to the next pipelined request.
    pub fn feed(&mut self, input: &[u8], out: &mut Vec<u8>) -> Result<usize, &'static str> {
        let mut i = 0;
        while i < input.len() && self.state != State::Done {
            match self.state {
                State::Size | State::Trailer => {
                    let b = input[i];
                    i += 1;
                    if b == b'\n' {
                        if self.line.last() != Some(&b'\r') {
                            return Err("Bare LF in chunked framing");
                        }
                        self.line.pop();
                        let line = std::mem::take(&mut self.line);
                        if self.state == State::Size {
                            let size = parse_size(&line)?;
                            if size == 0 {
                                self.state = State::Trailer;
                            } else {
                                self.remaining = size;
                                self.state = State::Data;
                            }
                        } else if line.is_empty() {
                            self.state = State::Done;
                        } else {
                            // Trailer fields are read and discarded.
                            self.trailer_bytes += line.len();
                            if self.trailer_bytes > MAX_TRAILER {
                                return Err("Chunked trailer section too large");
                            }
                        }
                    } else {
                        if self.line.last() == Some(&b'\r') {
                            return Err("Bare CR in chunked framing");
                        }
                        self.line.push(b);
                        if self.line.len() > MAX_LINE {
                            return Err("Chunk size line too long");
                        }
                    }
                }
                State::Data => {
                    let avail = (input.len() - i) as u64;
                    let take = avail.min(self.remaining) as usize;
                    out.extend_from_slice(&input[i..i + take]);
                    i += take;
                    self.remaining -= take as u64;
                    if self.remaining == 0 {
                        self.state = State::DataCr;
                    }
                }
                State::DataCr => {
                    if input[i] != b'\r' {
                        return Err("Missing CRLF after chunk data");
                    }
                    i += 1;
                    self.state = State::DataLf;
                }
                State::DataLf => {
                    if input[i] != b'\n' {
                        return Err("Missing CRLF after chunk data");
                    }
                    i += 1;
                    self.state = State::Size;
                }
                State::Done => unreachable!(),
            }
        }
        Ok(i)
    }
}

fn parse_size(line: &[u8]) -> Result<u64, &'static str> {
    // Chunk extensions (";name=value") are allowed and ignored.
    let mut size = match line.iter().position(|&b| b == b';') {
        Some(p) => &line[..p],
        None => line,
    };
    while let [rest @ .., b' ' | b'\t'] = size {
        size = rest;
    }
    if size.is_empty() || size.len() > 15 {
        return Err("Invalid chunk size");
    }
    let mut n: u64 = 0;
    for &b in size {
        let d = (b as char).to_digit(16).ok_or("Invalid chunk size")?;
        n = n * 16 + d as u64;
    }
    Ok(n)
}
