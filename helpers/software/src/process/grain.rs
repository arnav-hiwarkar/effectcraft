//! The clean-master recipe adds texture at display time. An aomenc table
//! applies to the whole presentation, so it needs neither an image pass nor
//! a table entry per frame. The encoder advances the seed between frames.

use std::fs::{File, OpenOptions};
use std::io::{self, Write};
use std::os::fd::AsRawFd;
use std::os::unix::fs::OpenOptionsExt;
use std::sync::atomic::{AtomicU64, Ordering};

use crate::{DrainReceipt, Provider};

// Original luma curve for limited 8-bit video. Taper toward black and
// white. No chroma noise, no spatial AR neighbours, overlap blocks.
const TABLE: &[u8] = b"filmgrn1
E 0 9223372036854775807 1 19237 1
 p 0 6 0 8 0 1 0 0 0 0 0 0
 sY 4 16 0 48 36 204 36 235 0
 sCb 0
 sCr 0
 cY
 cCb 0
 cCr 0
";

/// The CLI needs a seekable pathname. Unlink before writing and only pass
/// a procfs reference to the held file. A stale name or inaccessible procfs
/// must fail the trial, never run the plain recipe under the grain label.
pub(super) fn attach(receipt: &mut DrainReceipt) -> io::Result<Option<File>> {
    if receipt.requested.provider != Provider::AomAv1LumaGrain {
        return Ok(None);
    }
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let pid = std::process::id();
    let index = NEXT.fetch_add(1, Ordering::Relaxed);
    let path = std::env::temp_dir().join(format!("effectcraft-grain-{pid}-{index}"));
    let mut table = OpenOptions::new().read(true).write(true).create_new(true).mode(0o600).open(&path)?;
    std::fs::remove_file(path)?;
    table.write_all(TABLE)?;
    receipt.argv.insert(0, format!("--film-grain-table=/proc/{pid}/fd/{}", table.as_raw_fd()));
    Ok(Some(table))
}
