//! Separate CLI processes have separate host reservations. Keep the file
//! around between runs so two contenders cannot lock different inodes.
//! Closing the descriptor also releases the lease after a helper crash.
use std::fs::File;
use std::os::unix::fs::OpenOptionsExt;
use std::path::Path;

pub struct VideoLease {
    _file: File,
}

impl VideoLease {
    #[cfg(target_os = "macos")]
    pub fn acquire() -> Result<Self, String> {
        let home = std::env::home_dir().ok_or("no home directory for the VT video lease")?;
        let dir = home.join("Library/Application Support/EffectCraft");
        std::fs::create_dir_all(&dir).map_err(|e| format!("could not prepare VT lease directory: {e}"))?;
        Self::at(&dir.join("vt-video.lock"))
    }

    fn at(path: &Path) -> Result<Self, String> {
        let file = File::options()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .mode(0o600)
            .open(path)
            .map_err(|e| format!("could not open VT video lease: {e}"))?;
        file.try_lock().map_err(|e| format!("VT video engine unavailable: {e}"))?;
        Ok(Self { _file: file })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn independent_opens_contend_until_the_session_drops() {
        let path = std::env::temp_dir().join(format!("effectcraft-vt-lease-{}", std::process::id()));
        let first = VideoLease::at(&path).unwrap();
        assert!(VideoLease::at(&path).is_err());
        drop(first);
        drop(VideoLease::at(&path).unwrap());
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn terminal_error_frees_the_video_lease_before_cancel_and_stale_cancel_spares_the_next_job() {
        use crate::lifecycle::JobSlot;

        let path = std::env::temp_dir().join(format!("effectcraft-vt-terminal-{}", std::process::id()));
        let mut job = Some(JobSlot::new(1, VideoLease::at(&path).unwrap()));
        let active = job.as_mut().unwrap();
        assert_eq!(active.run(|_| Ok::<_, &str>(())), Some(Ok(())));
        assert!(VideoLease::at(&path).is_err());
        assert_eq!(active.run(|_| Err::<(), _>("late failure")), Some(Err("late failure")));
        assert!(active.run::<(), ()>(|_| panic!("ran a failed job")).is_none());
        let next = VideoLease::at(&path).unwrap();
        JobSlot::end(&mut job, 1);
        assert!(job.is_none());
        job = Some(JobSlot::new(2, next));
        JobSlot::end(&mut job, 1);
        assert!(VideoLease::at(&path).is_err());
        JobSlot::end(&mut job, 2);
        drop(VideoLease::at(&path).unwrap());
        std::fs::remove_file(path).unwrap();
    }
}
