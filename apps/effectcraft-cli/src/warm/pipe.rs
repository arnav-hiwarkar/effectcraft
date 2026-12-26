//! One length-prefixed JSON value per message. A rendezvous channel keeps
//! reads bounded and gives the receiver a deadline even for a partial header.
use std::io::{self, Read, Write};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver};
use std::time::Duration;

use serde_json::Value;

const MAX_BYTES: usize = 256 * 1024;

pub(super) fn invalid(message: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message.into())
}

pub(super) fn send(out: &mut impl Write, value: &Value) -> io::Result<()> {
    // Refuse oversize receipts before writing even the length. Keep small
    // control messages in a single write on the parent's pipe.
    let mut bytes = vec![0; MAX_BYTES + 4];
    let mut body = &mut bytes[4..];
    serde_json::to_writer(&mut body, value).map_err(|_| invalid("export message too large"))?;
    let len = MAX_BYTES - body.len();
    bytes[..4].copy_from_slice(&(len as u32).to_be_bytes());
    out.write_all(&bytes[..4 + len])?;
    out.flush()
}

fn read(input: &mut impl Read) -> io::Result<Option<Value>> {
    let mut header = [0; 4];
    if input.read(&mut header[..1])? == 0 {
        return Ok(None);
    }
    input.read_exact(&mut header[1..])?;
    let len = u32::from_be_bytes(header) as usize;
    if !(1..=MAX_BYTES).contains(&len) {
        return Err(invalid("invalid export message length"));
    }
    let mut bytes = vec![0; len];
    input.read_exact(&mut bytes)?;
    serde_json::from_slice(&bytes).map(Some).map_err(|_| invalid("invalid export message"))
}

pub(super) struct Inbox {
    rx: Receiver<io::Result<Option<Value>>>,
    pub(super) disconnected: Arc<AtomicBool>,
}

impl Inbox {
    pub(super) fn open(mut input: impl Read + Send + 'static) -> io::Result<Self> {
        let (tx, rx) = mpsc::sync_channel(0);
        let disconnected = Arc::new(AtomicBool::new(false));
        let stop = Arc::clone(&disconnected);
        std::thread::Builder::new().name("export-pipe".into()).spawn(move || {
            loop {
                let frame = read(&mut input);
                let end = !matches!(frame, Ok(Some(_)));
                if end {
                    stop.store(true, Ordering::Release);
                }
                if tx.send(frame).is_err() || end {
                    break;
                }
            }
        })?;
        Ok(Self { rx, disconnected })
    }

    fn next(&self, timeout: Duration) -> io::Result<Option<Value>> {
        self.rx.recv_timeout(timeout).map_err(|e| match e {
            mpsc::RecvTimeoutError::Timeout => io::Error::new(io::ErrorKind::TimedOut, "export pipe timed out"),
            mpsc::RecvTimeoutError::Disconnected => invalid("export reader stopped"),
        })?
    }

    pub(super) fn receive(&self, timeout: Duration) -> io::Result<Value> {
        self.next(timeout)?.ok_or_else(|| invalid("export pipe closed before reply"))
    }

    pub(super) fn require(&self, expected: &Value, timeout: Duration) -> io::Result<()> {
        if self.receive(timeout)? != *expected {
            return Err(invalid("export protocol, build, batch or job mismatch"));
        }
        Ok(())
    }

    pub(super) fn end(&self, timeout: Duration) -> io::Result<()> {
        if self.next(timeout)?.is_some() {
            return Err(invalid("extra export reply"));
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::{MAX_BYTES, read, send};
    use serde_json::json;
    use std::io;

    #[test]
    fn truncation_is_not_clean_eof_and_oversize_never_writes_a_header() -> io::Result<()> {
        let mut frame = Vec::new();
        send(&mut frame, &json!(["render", 1]))?;
        assert!(read(&mut &frame[..0])?.is_none());
        for end in 1..frame.len() {
            assert!(read(&mut &frame[..end]).is_err());
        }
        let length = u32::MAX.to_be_bytes();
        assert!(matches!(read(&mut &length[..]), Err(e) if e.kind() == io::ErrorKind::InvalidData));
        frame.clear();
        assert!(send(&mut frame, &json!("x".repeat(MAX_BYTES))).is_err());
        assert!(frame.is_empty());
        Ok(())
    }
}
