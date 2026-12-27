//! The source files a frame entry on disk was made of (#3184): stored with the pixels, checked
//! when the entry is used. Only the files that frame read are looked at, never every file of the
//! project.
//!
//! Layout (little endian), before the frame's pixel payload:
//! `u32 count`, then per file `u32 path length`, the path (UTF-8), a tag byte and its fields:
//! `0` a file on disk (`u64 size`, `u8 has time`, `i128 time`: nanoseconds since the Unix epoch,
//! negative before it), `1` bytes from the browser's file table (`u64 size`, `u64 content
//! hash`), `2` a file that could not be read, `4` as `0` followed by a 128-bit content fingerprint,
//! `5` as `0` followed by the `i128` change time, `u64` device and `u64` file number.
//! Former tag `3` lacked the device and is a miss even when the other fields match.

use std::sync::Arc;

use super::VirtualFileId;
use crate::reads::{FileStamp, MAX_READ_FILES, NativeChange, ReadFile, ReadFiles, ReadIdentity};

// Never scan a large movie per packet group on a filesystem without
// change times. Bound the total across the list, including on decode.
const CONTENT_LIMIT: u64 = 1 << 20;

/// Longest path an entry stores (bytes): a longer one is not a path this app opened.
pub(super) const MAX_PATH_BYTES: usize = 1 << 16;

/// Count, then length, path, tag and at most a full native stamp per file.
pub(super) const MAX_LIST_BYTES: usize = 4 + MAX_READ_FILES * (4 + MAX_PATH_BYTES + 1 + 8 + 1 + 16 + 16 + 8 + 8);

#[derive(Debug)]
pub(super) enum DecodeError {
    Short,
    Invalid,
}

/// A file's identity as a frame entry keeps it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EntryStamp {
    /// Size and modification time (nanoseconds since the Unix epoch, negative before it) on
    /// disk.
    Native { len: u64, modified: Option<i128> },
    /// Size and content hash from the [`VirtualFileId`] hook (the browser's file table).
    Virtual { len: u64, hash: u64 },
    /// It could not be read when the frame was made: it still must not be readable.
    Missing,
    /// Full file fingerprint at packet settlement. This does not establish
    /// the change time required for same-job speculative reuse.
    Content { len: u64, modified: Option<i128>, digest: u128 },
    /// As `Native`, with what a program can't set back: when the file system last changed the
    /// file in any way (nanoseconds since the Unix epoch), its device and file number.
    Settled { len: u64, modified: Option<i128>, changed: i128, device: u64, number: u64 },
}

/// One file of a frame entry.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EntryFile {
    pub path: Arc<str>,
    pub stamp: EntryStamp,
    // Only carried from a live read to settlement. Never infer this from
    // the current path when recovering a weak frame or layer from disk.
    observed: Option<ReadIdentity>,
}

/// Every file a frame entry was made of.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct EntryFiles(Vec<EntryFile>);

impl EntryFiles {
    /// The list to store for a frame that read `files`: `None` when the frame can't be checked
    /// against its files later (the list is incomplete, or a file from memory has no identity),
    /// so the frame must not be stored. Native stamps are the ones the files were read with,
    /// never a fresh look at the disk (a file changed during the render keeps the old one).
    pub fn of(files: &ReadFiles, virtual_id: Option<VirtualFileId<'_>>) -> Option<EntryFiles> {
        if !files.is_complete() {
            return None;
        }
        let mut out = Vec::with_capacity(files.len());
        for f in files.files() {
            let stamp = match f.stamp {
                FileStamp::Native { len, modified } => EntryStamp::Native { len, modified },
                FileStamp::Virtual => {
                    let (len, hash) = virtual_id.and_then(|id| id(&f.path))?;
                    EntryStamp::Virtual { len, hash }
                }
                FileStamp::Missing => EntryStamp::Missing,
            };
            out.push(EntryFile { path: f.path.clone(), stamp, observed: f.identity });
        }
        Some(EntryFiles(out))
    }

    /// The list with each file on disk known by more than its size and modification time, which a
    /// copy of another version may share. `None` when one was changed after `before`, so it may
    /// not be what was read. Also require the identity recorded by the
    /// reader, since a cached read can predate the start of this export.
    pub fn settled(self, before: std::time::SystemTime) -> Option<EntryFiles> {
        self.settled_with(before, last_change)
    }

    pub(super) fn settled_with(mut self, before: std::time::SystemTime, change: fn(&std::fs::Metadata) -> Option<NativeChange>) -> Option<EntryFiles> {
        let before = crate::reads::epoch_nanos(before);
        // A late unprovable input (for example, a streamed movie on a
        // filesystem without change times) rules out the entire packet.
        // Avoid reading and hashing every earlier overlay in that case.
        let mut remaining = CONTENT_LIMIT;
        for f in &self.0 {
            let EntryStamp::Native { len, .. } = f.stamp else { continue };
            match f.observed? {
                ReadIdentity::Content(_) => remaining = remaining.checked_sub(len)?,
                ReadIdentity::Change(id) if id.changed > before => return None,
                ReadIdentity::Change(_) => {}
            }
        }
        for f in &mut self.0 {
            let EntryStamp::Native { len, modified } = f.stamp else { continue };
            let md = std::fs::metadata(&*f.path).ok()?;
            if !md.is_file() || FileStamp::of_metadata(&md) != (FileStamp::Native { len, modified }) {
                return None;
            }
            f.stamp = match (f.observed.take()?, change(&md)) {
                (ReadIdentity::Change(observed), Some(current)) if observed == current => {
                    let NativeChange { changed, device, number } = current;
                    EntryStamp::Settled { len, modified, changed, device, number }
                }
                (ReadIdentity::Content(digest), None) if fingerprint(&f.path, &md)? == digest => EntryStamp::Content { len, modified, digest },
                _ => return None,
            };
        }
        Some(self)
    }

    /// Every source has a file number and change time predating this job.
    /// A weak native stamp can compare equal after a same-size replacement
    /// with restored mtime. An empty list needs no filesystem support.
    pub fn settled_before(&self, started: std::time::SystemTime) -> bool {
        let before = crate::reads::epoch_nanos(started);
        self.0.iter().all(|file| matches!(file.stamp, EntryStamp::Settled { changed, .. } if changed <= before))
    }

    /// Legacy native entries can survive replacement with a restored mtime.
    /// Only sealed packet readers need this stricter admission rule.
    pub(super) fn packet_sources(&self) -> bool {
        self.0.iter().all(|f| matches!(f.stamp, EntryStamp::Settled { .. } | EntryStamp::Content { .. }))
            && self.0.windows(2).all(|pair| pair[0].path < pair[1].path)
    }

    /// A path can change between checking two groups. Require their captured
    /// versions to agree independently of what the filesystem says now.
    #[cfg(not(target_arch = "wasm32"))]
    pub(super) fn unchanged_together<'a>(lists: impl Iterator<Item = &'a Self>) -> bool {
        Self::check_versions(lists, |file| file_unchanged(file, None))
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn check_versions<'a>(lists: impl Iterator<Item = &'a Self>, check: impl FnMut(&EntryFile) -> bool) -> bool {
        // Borrow the retained lists. A job with many groups using the same
        // input still needs only one entry and one final probe per path.
        let mut versions = std::collections::HashMap::<&str, &EntryFile>::new();
        for file in lists.flat_map(Self::files) {
            if let Some(previous) = versions.get(file.path.as_ref()) {
                if previous.stamp != file.stamp {
                    return false;
                }
            } else {
                if versions.try_reserve(1).is_err() {
                    return false;
                }
                versions.insert(file.path.as_ref(), file);
            }
        }
        versions.into_values().all(check)
    }

    /// The listed files.
    pub fn files(&self) -> &[EntryFile] {
        &self.0
    }

    /// The number of listed files.
    pub fn len(&self) -> usize {
        self.0.len()
    }

    /// Whether no files are listed.
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// The files as a render reports them (to keep with the frame in memory).
    pub fn to_read_files(&self) -> ReadFiles {
        self.0
            .iter()
            .map(|f| {
                let stamp = match f.stamp {
                    EntryStamp::Native { len, modified } | EntryStamp::Settled { len, modified, .. } | EntryStamp::Content { len, modified, .. } => {
                        FileStamp::Native { len, modified }
                    }
                    EntryStamp::Virtual { .. } => FileStamp::Virtual,
                    EntryStamp::Missing => FileStamp::Missing,
                };
                ReadFile { path: f.path.clone(), stamp, identity: f.observed }
            })
            .collect()
    }

    /// Recheck metadata, stored content fingerprints and virtual file identities.
    pub fn unchanged(&self, virtual_id: Option<VirtualFileId<'_>>) -> bool {
        self.0.iter().all(|f| file_unchanged(f, virtual_id))
    }

    /// Appends the list to `out` in little-endian binary form.
    pub(super) fn encode(&self, out: &mut Vec<u8>) {
        self.encode_parts(|part| {
            out.extend_from_slice(part);
            Ok::<_, std::convert::Infallible>(())
        })
        .unwrap_or_else(|never| match never {});
    }

    /// Append fields in the same order to a contiguous entry or a bounded writer.
    pub(super) fn encode_parts<E>(&self, mut append: impl FnMut(&[u8]) -> Result<(), E>) -> Result<(), E> {
        append(&(self.0.len() as u32).to_le_bytes())?;
        for f in &self.0 {
            append(&(f.path.len() as u32).to_le_bytes())?;
            append(f.path.as_bytes())?;
            match f.stamp {
                EntryStamp::Native { len, modified } => {
                    append(&[0])?;
                    append(&len.to_le_bytes())?;
                    append(&[u8::from(modified.is_some())])?;
                    append(&modified.unwrap_or(0).to_le_bytes())?;
                }
                EntryStamp::Virtual { len, hash } => {
                    append(&[1])?;
                    append(&len.to_le_bytes())?;
                    append(&hash.to_le_bytes())?;
                }
                EntryStamp::Missing => append(&[2])?,
                EntryStamp::Content { len, modified, digest } => {
                    append(&[4])?;
                    append(&len.to_le_bytes())?;
                    append(&[u8::from(modified.is_some())])?;
                    append(&modified.unwrap_or(0).to_le_bytes())?;
                    append(&digest.to_le_bytes())?;
                }
                EntryStamp::Settled { len, modified, changed, device, number } => {
                    append(&[5])?;
                    append(&len.to_le_bytes())?;
                    append(&[u8::from(modified.is_some())])?;
                    append(&modified.unwrap_or(0).to_le_bytes())?;
                    append(&changed.to_le_bytes())?;
                    append(&device.to_le_bytes())?;
                    append(&number.to_le_bytes())?;
                }
            }
        }
        Ok(())
    }

    /// The list at the start of `p` and what follows it; `None` when it is damaged.
    pub(super) fn decode(p: &[u8]) -> Option<(EntryFiles, &[u8])> {
        Self::decode_prefix(p).ok()
    }

    pub(super) fn decode_prefix(p: &[u8]) -> Result<(EntryFiles, &[u8]), DecodeError> {
        let mut r = Reader(p);
        let n = r.u32()? as usize;
        if n > MAX_READ_FILES {
            return Err(DecodeError::Invalid);
        }
        let mut remaining = CONTENT_LIMIT;
        let mut out = Vec::with_capacity(n);
        for _ in 0..n {
            let len = r.u32()? as usize;
            if len > MAX_PATH_BYTES {
                return Err(DecodeError::Invalid);
            }
            let path: Arc<str> = std::str::from_utf8(r.take(len)?).map_err(|_| DecodeError::Invalid)?.into();
            let stamp = match r.u8()? {
                tag @ (0 | 4 | 5) => {
                    let len = r.u64()?;
                    let has = r.u8()?;
                    let t = r.i128()?;
                    let modified = match has {
                        0 => None,
                        1 => Some(t),
                        _ => return Err(DecodeError::Invalid),
                    };
                    match tag {
                        0 => EntryStamp::Native { len, modified },
                        4 => {
                            remaining = remaining.checked_sub(len).ok_or(DecodeError::Invalid)?;
                            EntryStamp::Content { len, modified, digest: u128::from_le_bytes(r.take(16)?.try_into().map_err(|_| DecodeError::Short)?) }
                        }
                        _ => EntryStamp::Settled { len, modified, changed: r.i128()?, device: r.u64()?, number: r.u64()? },
                    }
                }
                1 => EntryStamp::Virtual { len: r.u64()?, hash: r.u64()? },
                2 => EntryStamp::Missing,
                _ => return Err(DecodeError::Invalid),
            };
            out.push(EntryFile { path, stamp, observed: None });
        }
        Ok((EntryFiles(out), r.0))
    }
}

pub(crate) fn open_identity(md: &std::fs::Metadata, bytes: Option<&[u8]>) -> Option<ReadIdentity> {
    // Whole-file readers supply the actual bytes and the opening metadata.
    // A later return to the old length cannot make a short or long read valid.
    if !md.is_file() || bytes.is_some_and(|b| b.len() as u64 != md.len()) {
        return None;
    }
    if let Some(identity) = last_change(md) {
        return Some(ReadIdentity::Change(identity));
    }
    let bytes = bytes.filter(|_| md.len() <= CONTENT_LIMIT)?;
    let mut digest = super::Hash128::default();
    digest.write(bytes);
    Some(ReadIdentity::Content(digest.finish()))
}

pub(crate) fn read_identity(path: &str, stamp: FileStamp) -> Option<ReadIdentity> {
    read_identity_with(path, stamp, last_change)
}

pub(super) fn read_identity_with(path: &str, stamp: FileStamp, change: fn(&std::fs::Metadata) -> Option<NativeChange>) -> Option<ReadIdentity> {
    let FileStamp::Native { .. } = stamp else { return None };
    let md = std::fs::metadata(path).ok()?;
    if !md.is_file() || FileStamp::of_metadata(&md) != stamp {
        return None;
    }
    match change(&md) {
        Some(identity) => Some(ReadIdentity::Change(identity)),
        None => fingerprint(path, &md).map(ReadIdentity::Content),
    }
}

fn fingerprint(path: &str, before: &std::fs::Metadata) -> Option<u128> {
    if !before.is_file() || before.len() > CONTENT_LIMIT {
        return None;
    }
    let mut options = std::fs::File::options();
    options.read(true);
    #[cfg(windows)]
    {
        // A writer can defer the mtime update until close. Decline a
        // sharing conflict instead of fingerprinting its intermediate bytes.
        use std::os::windows::fs::OpenOptionsExt;
        const FILE_SHARE_READ: u32 = 1;
        options.share_mode(FILE_SHARE_READ);
    }
    fingerprint_open(path, before, options.open(path).ok()?)
}

fn fingerprint_open(path: &str, before: &std::fs::Metadata, mut file: std::fs::File) -> Option<u128> {
    use std::io::Read;
    let stable = |md: std::fs::Metadata| {
        md.is_file()
            && FileStamp::of_metadata(&md) == FileStamp::of_metadata(before)
            && last_change(&md) == last_change(before)
            && md.created().ok() == before.created().ok()
    };
    if !stable(file.metadata().ok()?) {
        return None;
    }
    let mut digest = super::Hash128::default();
    let mut chunk = [0; 8192];
    let mut left = usize::try_from(before.len()).ok()?;
    while left > 0 {
        let n = left.min(chunk.len());
        file.read_exact(&mut chunk[..n]).ok()?;
        digest.write(&chunk[..n]);
        left -= n;
    }
    (file.read(&mut [0]).ok()? == 0 && stable(file.metadata().ok()?) && stable(std::fs::metadata(path).ok()?)).then(|| digest.finish())
}

/// Whether the file still matches its stored stamp, by its native stamp or by its in-memory identity.
fn file_unchanged(f: &EntryFile, virtual_id: Option<VirtualFileId<'_>>) -> bool {
    let from_memory = || virtual_id.and_then(|id| id(&f.path));
    match f.stamp {
        EntryStamp::Content { len, modified, digest } => std::fs::metadata(&*f.path).is_ok_and(|md| {
            FileStamp::of_metadata(&md) == FileStamp::Native { len, modified } && fingerprint(&f.path, &md) == Some(digest)
        }),
        EntryStamp::Native { len, modified } => FileStamp::native(&f.path) == Some(FileStamp::Native { len, modified }),
        EntryStamp::Settled { len, modified, changed, device, number } => std::fs::metadata(&*f.path).is_ok_and(|md| {
            md.is_file()
                && FileStamp::of_metadata(&md) == FileStamp::Native { len, modified }
                && last_change(&md) == Some(NativeChange { changed, device, number })
        }),
        EntryStamp::Virtual { len, hash } => from_memory() == Some((len, hash)),
        // (a folder at the path is still not a file to read)
        EntryStamp::Missing => !std::fs::metadata(&*f.path).is_ok_and(|m| m.is_file()) && from_memory().is_none(),
    }
}

/// Follow the opened file even when its path traverses a mount or symlink.
#[cfg(unix)]
fn last_change(md: &std::fs::Metadata) -> Option<NativeChange> {
    use std::os::unix::fs::MetadataExt;
    let changed = i128::from(md.ctime()) * 1_000_000_000 + i128::from(md.ctime_nsec());
    Some(NativeChange { changed, device: md.dev(), number: md.ino() })
}

#[cfg(not(unix))]
fn last_change(_: &std::fs::Metadata) -> Option<NativeChange> {
    None
}

/// Reads little-endian fields off the front of a byte slice.
struct Reader<'a>(&'a [u8]);

impl<'a> Reader<'a> {
    /// Takes the next `n` bytes, or `Short` when fewer remain.
    fn take(&mut self, n: usize) -> Result<&'a [u8], DecodeError> {
        let (head, rest) = self.0.split_at_checked(n).ok_or(DecodeError::Short)?;
        self.0 = rest;
        Ok(head)
    }
    /// Reads one byte.
    fn u8(&mut self) -> Result<u8, DecodeError> {
        self.take(1)?.first().copied().ok_or(DecodeError::Short)
    }
    /// Reads a little-endian `u32`.
    fn u32(&mut self) -> Result<u32, DecodeError> {
        Ok(u32::from_le_bytes(self.take(4)?.try_into().map_err(|_| DecodeError::Short)?))
    }
    /// Reads a little-endian `u64`.
    fn u64(&mut self) -> Result<u64, DecodeError> {
        Ok(u64::from_le_bytes(self.take(8)?.try_into().map_err(|_| DecodeError::Short)?))
    }
    /// Reads a little-endian `i128`.
    fn i128(&mut self) -> Result<i128, DecodeError> {
        Ok(i128::from_le_bytes(self.take(16)?.try_into().map_err(|_| DecodeError::Short)?))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn an_unprovable_tail_refuses_settlement_before_probing_the_prefix() {
        let dir = tempfile::tempdir().unwrap();
        let input = |name, len| {
            let path = dir.path().join(name);
            std::fs::write(&path, vec![7u8; len]).unwrap();
            let path = path.to_str().unwrap();
            let stamp = FileStamp::native(path).unwrap();
            ReadFile { path: path.into(), stamp, identity: read_identity_with(path, stamp, |_| None) }
        };
        let overlay = input("a", CONTENT_LIMIT as usize);
        let tail = input("b", 1);
        let weak = ReadFile::from_cached_stamp(tail.path.clone(), tail.stamp);
        let now = std::time::SystemTime::now();
        let prefix = EntryFiles::of(&[overlay.clone()].into_iter().collect(), None).unwrap();
        assert!(prefix.settled_with(now, |_| None).is_some());
        for last in [weak, tail] {
            let list = EntryFiles::of(&[overlay.clone(), last].into_iter().collect(), None).unwrap();
            assert!(list.settled_with(now, |_| panic!("probed a doomed packet")).is_none());
        }
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn whole_file_reads_must_agree_with_the_opening_length_before_settlement() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("input");
        std::fs::write(&path, b"frame").unwrap();
        let md = std::fs::metadata(&path).unwrap();
        let settle = |bytes: &[u8]| {
            let read = ReadFile::from_open_file(path.to_str().unwrap(), &md, Some(bytes));
            EntryFiles::of(&[read].into_iter().collect(), None).unwrap().settled(std::time::SystemTime::now())
        };
        assert!(settle(b"frame").is_some());
        assert!(settle(b"fram").is_none());
        assert!(settle(b"frames").is_none());
    }

    #[cfg(unix)]
    #[test]
    fn a_bounded_probe_cannot_certify_a_redirected_path_with_the_old_handle() {
        use std::os::unix::fs::symlink;

        let dir = tempfile::tempdir().unwrap();
        let link = dir.path().join("input");
        let path = link.to_str().unwrap();
        let old = dir.path().join("old");
        let new = dir.path().join("new");
        for (file, bytes) in [(&old, b"old"), (&new, b"new")] {
            std::fs::write(file, bytes).unwrap();
            std::fs::File::options().write(true).open(file).unwrap().set_modified(std::time::UNIX_EPOCH).unwrap();
        }
        symlink(&old, &link).unwrap();
        let before = std::fs::metadata(path).unwrap();
        let original = std::fs::File::open(path).unwrap();
        assert!(fingerprint(path, &before).is_some());
        std::fs::remove_file(&link).unwrap();
        symlink(&new, &link).unwrap();
        assert_eq!(FileStamp::native(path), Some(FileStamp::of_metadata(&before)));
        assert!(fingerprint_open(path, &before, original).is_none());
        assert!(fingerprint(path, &before).is_none());
    }

    #[cfg(windows)]
    #[test]
    fn a_bounded_probe_declines_an_open_writer() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("input");
        let path = file.to_str().unwrap();
        std::fs::write(path, b"frame").unwrap();
        let writer = std::fs::File::options().write(true).open(path).unwrap();
        assert!(fingerprint(path, &writer.metadata().unwrap()).is_none());
        drop(writer);
        assert!(fingerprint(path, &std::fs::metadata(path).unwrap()).is_some());
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn replay_cannot_validate_two_versions_by_switching_the_path_between_probes() {
        let source = |digest| EntryFile {
            path: "input".into(),
            stamp: EntryStamp::Content { len: 1, modified: None, digest },
            observed: None,
        };
        let a = EntryFiles(vec![source(1)]);
        let b = EntryFiles(vec![source(2)]);
        // Even a path that presents the requested version on every visit
        // cannot satisfy contradictory packets from separate group reads.
        assert!(!EntryFiles::check_versions([&a, &b].into_iter(), |_| true));
        assert!(!EntryFiles(vec![source(1), source(2)]).packet_sources());
        let mut probes = 0;
        assert!(EntryFiles::check_versions([&a, &a].into_iter(), |_| {
            probes += 1;
            true
        }));
        assert_eq!(probes, 1);
        assert!(!EntryFiles::check_versions([&a, &a].into_iter(), |_| false));
    }

    #[cfg(unix)]
    #[test]
    fn switching_filesystems_with_matching_inode_and_times_invalidates_packet_sources() {
        // Model two mounted copies without requiring a second mount on the test host.
        fn other_device(md: &std::fs::Metadata) -> Option<NativeChange> {
            let mut id = last_change(md)?;
            id.device ^= 1;
            Some(id)
        }
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("input");
        std::fs::write(&file, b"original").unwrap();
        let path = file.to_str().unwrap();
        let md = std::fs::File::open(path).unwrap().metadata().unwrap();
        let actual = ReadFile::from_open_file(path, &md, None);
        let mut other = actual.clone();
        other.identity = read_identity_with(path, other.stamp, other_device);
        let mixed: ReadFiles = [actual.clone(), other.clone()].into_iter().collect();
        assert!(!mixed.is_complete());

        let started = std::time::SystemTime::now();
        let list = |read| EntryFiles::of(&[read].into_iter().collect(), None).unwrap();
        assert!(list(actual).settled(started).unwrap().unchanged(None));
        assert!(list(other.clone()).settled(started).is_none());
        let sealed = list(other).settled_with(started, other_device).unwrap();
        let mut bytes = Vec::new();
        sealed.encode(&mut bytes);
        let (reopened, _) = EntryFiles::decode(&bytes).unwrap();
        assert_eq!(reopened, sealed);
        assert!(!reopened.unchanged(None));

        // A source written before the device was recorded cannot prove a match.
        let tag = 4 + 4 + path.len();
        bytes[tag] = 3;
        let number = bytes.split_off(bytes.len() - 8);
        bytes.truncate(bytes.len() - 8);
        bytes.extend(number);
        assert!(EntryFiles::decode(&bytes).is_none());
    }

    /// A sample list of native, missing and virtual files for the tests.
    fn files() -> ReadFiles {
        [
            ReadFile::new("/a.png", FileStamp::Native { len: 3, modified: Some(9) }),
            ReadFile::new("/b.png", FileStamp::Native { len: 4, modified: None }),
            // Before 1970, and past where `u64` nanoseconds end (2554).
            ReadFile::new("/d.png", FileStamp::Native { len: 5, modified: Some(-86_400_000_000_000) }),
            ReadFile::new("/e.png", FileStamp::Native { len: 6, modified: Some(i128::from(u64::MAX) + 1) }),
            ReadFile::new("/c.png", FileStamp::Missing),
            ReadFile::new("/v.mov", FileStamp::Virtual),
        ]
        .into_iter()
        .collect()
    }

    #[test]
    fn lists_round_trip_and_damage_is_caught() {
        let id = |p: &str| (p == "/v.mov").then_some((8, 77));
        let list = EntryFiles::of(&files(), Some(&id)).unwrap();
        assert_eq!(list.files()[5].stamp, EntryStamp::Virtual { len: 8, hash: 77 });
        let mut bytes = vec![];
        list.encode(&mut bytes);
        bytes.extend_from_slice(b"rest");
        let (back, rest) = EntryFiles::decode(&bytes).unwrap();
        assert_eq!((back, rest), (list.clone(), &b"rest"[..]));
        assert_eq!(list.to_read_files(), files());
        // Every truncation is caught (never a panic, never a shorter list).
        let mut plain = vec![];
        list.encode(&mut plain);
        for n in 0..plain.len() {
            assert!(EntryFiles::decode(&plain[..n]).is_none(), "cut at {n}");
        }
        // Bad tags and counts.
        let mut bad = plain.clone();
        bad[0..4].copy_from_slice(&u32::MAX.to_le_bytes());
        assert!(EntryFiles::decode(&bad).is_none());
    }

    #[test]
    fn frames_that_cant_be_checked_are_not_stored() {
        let mut incomplete = files();
        incomplete.mark_incomplete();
        let id = |_: &str| Some((1, 1));
        assert!(EntryFiles::of(&incomplete, Some(&id)).is_none(), "an incomplete list");
        assert!(EntryFiles::of(&files(), None).is_none(), "a file from memory without the hook");
        assert!(EntryFiles::of(&ReadFiles::default(), None).is_some_and(|l| l.is_empty()), "a frame that reads no file");
    }
}
