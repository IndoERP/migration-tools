//! The CSV parser deliberately accepts malformed quotes. Check framing before
//! forwarding each input buffer so a broken quote cannot swallow the file.
//! Apply the same record limits to snapshots as the CSV encoder writes them.
use memchr::{memchr_iter, memrchr2};
use std::io::{self, Read};

const MAX_BYTES: usize = 16 * 1024 * 1024;
const MAX_FIELDS: usize = 65_536;

#[derive(Clone, Copy)]
enum State {
    Start,
    Plain,
    Quoted,
    Closing,
}

pub struct Checked<R> {
    inner: R,
    delimiter: u8,
    state: State,
    first: bool,
    size: usize,
    fields: usize,
}

fn invalid() -> io::Error {
    io::ErrorKind::InvalidData.into()
}

impl<R> Checked<R> {
    pub fn new(inner: R, delimiter: u8) -> Self {
        Self {
            inner,
            delimiter,
            state: State::Start,
            first: true,
            size: 0,
            fields: 1,
        }
    }

    pub(crate) fn into_inner(self) -> R {
        self.inner
    }

    fn count(&mut self, bytes: &[u8]) -> io::Result<()> {
        self.size += bytes.len();
        self.fields += memchr_iter(self.delimiter, bytes).count();
        if self.size > MAX_BYTES || self.fields > MAX_FIELDS {
            return Err(invalid());
        }
        Ok(())
    }

    // This span contains no quotes. On ordinary chunks every complete record
    // fits both limits even in the worst case (all separators). Only inspect
    // the final partial record, whose counters carry into the next span.
    fn span(&mut self, bytes: &[u8]) -> io::Result<()> {
        let Some(&last) = bytes.last() else {
            return Ok(());
        };
        if matches!(self.state, State::Quoted) {
            self.size += bytes.len();
            return if self.size > MAX_BYTES {
                Err(invalid())
            } else {
                Ok(())
            };
        }
        let boundary = |b| b == self.delimiter || matches!(b, b'\r' | b'\n');
        if matches!(self.state, State::Closing) && !boundary(bytes[0]) {
            return Err(invalid());
        }
        self.state = if boundary(last) {
            State::Start
        } else {
            State::Plain
        };
        if self.size + bytes.len() <= MAX_BYTES && self.fields + bytes.len() <= MAX_FIELDS {
            if let Some(end) = memrchr2(b'\r', b'\n', bytes) {
                self.size = 0;
                self.fields = 1;
                return self.count(&bytes[end + 1..]);
            }
            return self.count(bytes);
        }
        let mut start = 0;
        for end in memchr::memchr2_iter(b'\r', b'\n', bytes) {
            self.count(&bytes[start..end])?;
            self.size = 0;
            self.fields = 1;
            start = end + 1;
        }
        self.count(&bytes[start..])
    }

    fn check(&mut self, bytes: &[u8]) -> io::Result<()> {
        let mut start = 0;
        for quote in memchr_iter(b'"', bytes) {
            self.span(&bytes[start..quote])?;
            self.state = match self.state {
                State::Start | State::Closing => State::Quoted,
                State::Quoted => State::Closing,
                State::Plain => return Err(invalid()),
            };
            self.size += 1;
            if self.size > MAX_BYTES {
                return Err(invalid());
            }
            start = quote + 1;
        }
        self.span(&bytes[start..])
    }
}

impl<R: Read> Read for Checked<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if buf.is_empty() {
            return Ok(0);
        }
        let n = self.inner.read(buf)?;
        if n == 0 && matches!(self.state, State::Quoted) {
            return Err(invalid());
        }
        let bytes = &buf[..n];
        if self.first {
            self.first = false;
            self.check(bytes.strip_prefix(b"\xef\xbb\xbf").unwrap_or(bytes))?;
        } else {
            self.check(bytes)?;
        }
        Ok(n)
    }
}

// Use with a CSV encoder and a temporary file. As with the reader, discard
// the stream on error. Limits apply to the actual escaped UTF-8 bytes.
impl<W: io::Write> io::Write for Checked<W> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.check(buf)?;
        self.inner.write_all(buf)?;
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        self.inner.flush()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    #[test]
    fn snapshot_limits_follow_records_across_buffers() {
        let mut output = Checked::new(Vec::new(), b',');
        output.write_all(b"key,value\n1,\"a\n").unwrap();
        output.write_all(b"b,c\"\n").unwrap();
        output.write_all(&vec![b','; MAX_FIELDS - 1]).unwrap();
        assert!(output.write_all(b",").is_err());
        let mut rows = Vec::new();
        Checked::new(&output.into_inner()[..], b',')
            .read_to_end(&mut rows)
            .unwrap();
        assert!(rows.starts_with(b"key,value\n1,\"a\nb,c\"\n"));
    }
}
