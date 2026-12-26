//! Windows-only process and slot I/O. The exchange is opened independently
//! by the provider. Only its request loop uses this file cursor.
use std::fs::{File, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
use std::os::windows::process::CommandExt;
use std::path::{Component, Path, PathBuf, Prefix};
use std::process::Command;

use super::{Result, invalid};

pub(super) trait FileExt {
    fn read_exact_at(&self, dst: &mut [u8], offset: u64) -> Result<()>;
    fn write_all_at(&self, src: &[u8], offset: u64) -> Result<()>;
}

impl FileExt for File {
    fn read_exact_at(&self, dst: &mut [u8], offset: u64) -> Result<()> {
        let mut file = self;
        file.seek(SeekFrom::Start(offset))?;
        file.read_exact(dst)
    }

    fn write_all_at(&self, src: &[u8], offset: u64) -> Result<()> {
        let mut file = self;
        file.seek(SeekFrom::Start(offset))?;
        file.write_all(src)
    }
}

fn drive_path(path: &Path) -> bool {
    path.is_absolute()
        && matches!(path.components().next(), Some(Component::Prefix(p)) if matches!(p.kind(), Prefix::Disk(_)))
        && !path.components().any(|part| matches!(part, Component::ParentDir))
}

pub(super) struct Program {
    path: PathBuf,
    root: PathBuf,
    _pinned: File,
}

impl Program {
    pub fn open(path: PathBuf) -> Result<Self> {
        if !drive_path(&path) || path.file_name().is_none_or(|n| !n.eq_ignore_ascii_case("ffmpeg.exe")) {
            return Err(invalid("expected an absolute drive path to ffmpeg.exe"));
        }
        let root = PathBuf::from(std::env::var_os("SystemRoot").ok_or_else(|| invalid("missing SystemRoot"))?);
        if !drive_path(&root) || !root.is_dir() {
            return Err(invalid("invalid SystemRoot"));
        }
        const REPARSE_POINT: u32 = 0x400;
        for component in path.ancestors() {
            if component.symlink_metadata()?.file_attributes() & REPARSE_POINT != 0 {
                return Err(invalid("encoder path traverses a reparse point"));
            }
        }
        // FILE_SHARE_READ only. Keep this handle for the lifetime of Install.
        let mut file = OpenOptions::new().read(true).share_mode(1).open(&path)?;
        let mut magic = [0; 2];
        file.read_exact(&mut magic)?;
        if !file.metadata()?.is_file() || &magic != b"MZ" {
            return Err(invalid("expected a native Windows executable"));
        }
        Ok(Self { path, root, _pinned: file })
    }

    pub fn command(&self) -> Command {
        let mut command = Command::new(&self.path);
        command.env_clear().env("SystemRoot", &self.root).env("WINDIR", &self.root)
            .current_dir(&self.root).creation_flags(0x0800_0000); // CREATE_NO_WINDOW
        command
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn executable_selection_excludes_search_relative_and_network_paths() {
        assert!(drive_path(Path::new(r"C:\Media Tools\ffmpeg.exe")));
        for bad in [r"ffmpeg.exe", r"C:ffmpeg.exe", r"C:\Tools\..\ffmpeg.exe", r"\\server\share\ffmpeg.exe", r"\\.\pipe\ffmpeg.exe"] {
            assert!(!drive_path(Path::new(bad)));
        }
    }
}
