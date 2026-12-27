//! Read a sealed encoded entry from one handle straight into the final packets.
//! Only a fully verified unit may leave this module.

use std::io::{BufReader, Read};
use std::sync::atomic::{AtomicBool, Ordering};

use super::{EncodedPacket, EncodedUnit, EntryFiles, FORMAT_ENCODED_FILES, Kind, MAGIC, checksum, checksum_extend, entry_files};

pub(super) struct Checked<'a> {
    input: &'a mut dyn Read,
    sum: u64,
}

impl Checked<'_> {
    /// Envelope checksum through the last byte consumed by the decoder.
    pub(super) fn sum(&self) -> u64 {
        self.sum
    }
}

impl Read for Checked<'_> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        let n = self.input.read(buf)?;
        self.sum = checksum_extend(self.sum, &buf[..n]);
        Ok(n)
    }
}

fn take<const N: usize>(reader: &mut impl Read) -> Option<[u8; N]> {
    let mut bytes = [0; N];
    reader.read_exact(&mut bytes).ok()?;
    Some(bytes)
}

/// The generic cache API accepts any nonempty unit. Export also knows the
/// expected packet count, requires an initial sync sample and caps payloads.
pub(super) fn packets(mut reader: impl Read, bytes: usize, limits: Option<(usize, usize)>, stop: Option<&AtomicBool>) -> Option<EncodedUnit> {
    let count = u32::from_le_bytes(take(&mut reader)?) as usize;
    let mut payload = bytes.checked_sub(4)?.checked_sub(count.checked_mul(13)?)?;
    if count == 0 || limits.is_some_and(|(n, cap)| count != n || payload > cap) {
        return None;
    }
    let mut packets = Vec::new();
    packets.try_reserve_exact(count).ok()?;
    for i in 0..count {
        let len = u32::from_le_bytes(take(&mut reader)?) as usize;
        payload = payload.checked_sub(len)?;
        let key = match take::<1>(&mut reader)? {
            [0] if i != 0 || limits.is_none() => false,
            [1] => true,
            _ => return None,
        };
        let offset = i32::from_le_bytes(take(&mut reader)?);
        let after = u32::from_le_bytes(take(&mut reader)?);
        let mut data = Vec::new();
        data.try_reserve_exact(len).ok()?;
        if let Some(stop) = stop {
            while data.len() < len {
                if stop.load(Ordering::Relaxed) {
                    return None;
                }
                let from = data.len();
                data.resize(len.min(from + (64 << 10)), 0);
                reader.read_exact(&mut data[from..]).ok()?;
            }
        } else {
            data.resize(len, 0);
            reader.read_exact(&mut data).ok()?;
        }
        packets.push(EncodedPacket { data, key, offset, after });
    }
    (payload == 0).then_some(EncodedUnit { packets })
}

pub(super) fn load(path: &std::path::Path, key: u128, max_file: u64, count: usize, max_payload: usize) -> Option<(EncodedUnit, EntryFiles, usize)> {
    let file = std::fs::File::open(path).ok()?;
    let metadata = file.metadata().ok()?;
    if !metadata.is_file() || metadata.len() > max_file {
        return None;
    }
    let len = usize::try_from(metadata.len()).ok()?;
    let (unit, files) = read(BufReader::new(file), len, key, count, max_payload)?;
    Some((unit, files, len.checked_sub(16)?))
}

fn read(file: impl Read, len: usize, key: u128, count: usize, max_payload: usize) -> Option<(EncodedUnit, EntryFiles)> {
    read_entry(file, len, key, count, entry_files::MAX_LIST_BYTES, |body, bytes| packets(body, bytes, Some((count, max_payload)), None))
}

/// Validate the complete envelope before returning a decoded value or a replay index.
/// The callback can only consume the keyed body, never the checksum.
pub(super) fn read_entry<T>(
    mut file: impl Read,
    len: usize,
    key: u128,
    count: usize,
    list_limit: usize,
    decode: impl FnOnce(&mut Checked<'_>, usize) -> Option<T>,
) -> Option<(T, EntryFiles)> {
    let mut input = (&mut file).take(len.checked_sub(8)? as u64);
    let header = take::<8>(&mut input)?;
    if header.get(..4)? != MAGIC || header[4] != Kind::Encoded.tag() || header[5] != FORMAT_ENCODED_FILES {
        return None;
    }
    // Reuse the entry-list parser. Leave space in the size bound for all
    // mandatory packet records. Bytes read past the list are chained back without rehashing.
    let min_body = count.checked_mul(13)?.checked_add(20)?;
    let max_list = usize::try_from(input.limit()).ok()?.checked_sub(min_body)?.min(entry_files::MAX_LIST_BYTES).min(list_limit);
    let mut head = Vec::new();
    let (files, start) = loop {
        let from = head.len();
        let end = from.saturating_mul(2).max(4096).min(max_list);
        if end <= from {
            return None;
        }
        head.try_reserve_exact(end - from).ok()?;
        head.resize(end, 0);
        input.read_exact(head.get_mut(from..)?).ok()?;
        match EntryFiles::decode_prefix(&head) {
            Ok((files, rest)) => break (files, head.len() - rest.len()),
            Err(entry_files::DecodeError::Short) => continue,
            Err(entry_files::DecodeError::Invalid) => return None,
        }
    };
    // Charge prefetched packet bytes only when the decoder consumes them.
    // A packet checkpoint must exclude every byte of the following record.
    let (list, prefix) = head.split_at(start);
    let bytes = prefix.len().checked_add(usize::try_from(input.limit()).ok()?)?.checked_sub(16)?;
    let mut stream = prefix.chain(&mut input);
    let mut body = Checked { input: &mut stream, sum: checksum_extend(checksum(&header), list) };
    if take::<16>(&mut body)? != key.to_le_bytes() {
        return None;
    }
    let unit = decode(&mut body, bytes)?;
    if body.read(&mut [0]).ok()? != 0 {
        return None;
    }
    let sum = body.sum();
    if input.limit() != 0 || sum != u64::from_le_bytes(take(&mut file)?) || file.read(&mut [0]).ok()? != 0 {
        return None;
    }
    Some((unit, files))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::disk_cache::{encode_unit, seal_format};
    use crate::reads::{FileStamp, ReadFile, ReadFiles};

    struct Short<'a>(&'a [u8]);

    impl Read for Short<'_> {
        fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
            let n = buf.len().min(3);
            self.0.read(&mut buf[..n])
        }
    }

    #[test]
    fn short_reads_cross_the_list_and_packet_boundaries_and_verify_the_footer() {
        let unit = EncodedUnit {
            packets: vec![
                EncodedPacket { data: vec![37; 9000], key: true, offset: -42, after: 2 },
                EncodedPacket { data: vec![0; 100], key: false, offset: 42, after: u32::MAX },
            ],
        };
        for path_size in [1, 4070, 9000] {
            let reads: ReadFiles = [ReadFile::new("f".repeat(path_size), FileStamp::Native { len: 1, modified: None })].into_iter().collect();
            let files = EntryFiles::of(&reads, None).unwrap();
            let mut payload = Vec::new();
            files.encode(&mut payload);
            payload.extend_from_slice(&7_u128.to_le_bytes());
            encode_unit(&mut payload, unit.clone());
            let mut sealed = seal_format(Kind::Encoded, FORMAT_ENCODED_FILES, &payload);
            let n = sealed.len();
            let load = |bytes: &[u8]| read(Short(bytes), n, 7, 2, unit.len());
            let (found, sources) = load(&sealed).unwrap();
            assert_eq!(found, unit);
            assert_eq!(sources.files(), files.files());
            assert!(load(&sealed[..n - 1]).is_none());
            sealed.push(0);
            assert!(load(&sealed).is_none());
            sealed.pop();
            sealed[n - 9] ^= 1;
            assert!(load(&sealed).is_none());
        }
    }
}
