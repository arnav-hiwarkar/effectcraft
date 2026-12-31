//! Bounded, exact raw-video relay. Validation is shared with regular files.
use std::io::{Read, Write};
use std::path::Path;
use std::process::Command;

use super::Result;

pub(super) fn transfer(mut source: impl Read, mut destination: impl Write, mut remaining: u64, deep: bool) -> Result<()> {
    if remaining == 0 || (deep && !remaining.is_multiple_of(2)) {
        return Err("invalid decoded length".into());
    }
    // Fill even blocks even when a pipe read splits a little-endian word.
    let mut chunk = [0; 65536];
    while remaining > 0 {
        let count = remaining.min(chunk.len() as u64) as usize;
        let block = &mut chunk[..count];
        source.read_exact(block)?;
        if deep && block.as_chunks::<2>().0.iter().any(|v| v[1] > 3) {
            return Err("expected low-aligned little-endian 10-bit codes".into());
        }
        destination.write_all(block)?;
        remaining -= count as u64;
    }
    if source.read(&mut [0])? != 0 {
        return Err("extra decoded data".into());
    }
    destination.flush()?;
    Ok(())
}

#[cfg(unix)]
pub(super) fn score(mut decoder: Command, mut metric: Command, decoded: &Path, size: u64, deep: bool) -> Result<()> {
    use std::process::{Child, Stdio};

    // Preserve the .yuv suffix for raw-input detection. The link lives in
    // the trial's private directory and resolves inside the metric process.
    std::os::unix::fs::symlink("/dev/stdin", decoded)?;

    struct Running(Child);
    impl Drop for Running {
        fn drop(&mut self) {
            // On a failed spawn, broken pipe or invalid sample do not leave
            // a producer blocked in write or a consumer waiting for EOF.
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }

    let mut consumer = Running(metric.stdin(Stdio::piped()).spawn()?);
    let mut producer = Running(decoder.arg("pipe:1").stdin(Stdio::null()).stdout(Stdio::piped()).spawn()?);
    let source = producer.0.stdout.take().ok_or("missing decoder output pipe")?;
    let sink = consumer.0.stdin.take().ok_or("missing metric input pipe")?;
    // transfer owns both handles and closes them before either wait.
    transfer(source, sink, size, deep)?;
    if !producer.0.wait()?.success() {
        return Err("streaming decoder failed".into());
    }
    if !consumer.0.wait()?.success() {
        return Err("v1 scoring failed on streamed input".into());
    }
    Ok(())
}

#[cfg(not(unix))]
pub(super) fn score(_: Command, _: Command, _: &Path, _: u64, _: bool) -> Result<()> {
    Err("tune-stream requires Unix with /dev/stdin".into())
}

#[cfg(test)]
mod tests {
    use std::io::{self, Read};

    use super::transfer;

    struct Split<'a>(&'a [u8]);

    impl Read for Split<'_> {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            let n = buf.len().min(127);
            self.0.read(&mut buf[..n])
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_complete_stream_still_requires_success_from_both_children() {
        use std::fs::File;
        use std::process::Command;

        for (decoder_exit, metric_exit) in [("0", "0"), ("1", "0"), ("0", "1")] {
            let dir = tempfile::tempdir().unwrap();
            let decoded = dir.path().join("decoded.yuv");
            let received = dir.path().join("received");
            let mut decoder = Command::new("sh");
            decoder.args(["-c", r#"printf abcd; exit "$1""#, "decoder", decoder_exit]);
            let mut metric = Command::new("sh");
            metric.args(["-c", r#"cat "$1" || exit 2; exit "$2""#, "metric"]).arg(&decoded).arg(metric_exit);
            metric.stdout(File::create(&received).unwrap());
            let result = super::score(decoder, metric, &decoded, 4, false);
            assert_eq!(result.is_ok(), decoder_exit == "0" && metric_exit == "0");
            if result.is_ok() {
                assert_eq!(std::fs::read(&received).unwrap(), b"abcd");
            }
        }
    }

    #[test]
    fn split_words_and_a_partial_last_block_relay_exactly_or_fail_closed() {
        let mut words = [255, 3].repeat(32771);
        let size = words.len() as u64;
        let mut received = Vec::new();
        transfer(Split(&words), &mut received, size, true).unwrap();
        assert_eq!(received, words);
        assert!(transfer(Split(&words), io::sink(), size + 2, true).is_err());
        assert!(transfer(Split(&words), io::sink(), size - 2, true).is_err());
        assert!(transfer(Split(&words), &mut [0; 8][..], size, true).is_err());
        *words.last_mut().unwrap() = 4;
        assert!(transfer(Split(&words), io::sink(), size, true).is_err());
        assert!(transfer(Split(&words), io::sink(), size, false).is_ok());
    }
}
