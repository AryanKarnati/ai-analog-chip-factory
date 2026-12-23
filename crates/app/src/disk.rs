//! Free disk space (DESIGN-RUST.md §3.8). Under Windows, this Linux keeps all of its files in one large file on drive C:. When
//! that drive is full, Linux itself stops with everything in it, while Linux still reports hundreds of free gigabytes. So
//! both are asked, and the smaller number counts.

use factory_core::util::free_disk;
use parking_lot::Mutex;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

/// With less than this left, live orders start no new task.
pub const FLOOR: u64 = 5 << 30;
/// An answer is used again for this long: asking a Windows drive takes a few milliseconds.
const KEEP: Duration = Duration::from_secs(5);
/// Where WSL shows the drive that its own disk file is on, unless a person moved it.
const WINDOWS_DRIVE: &str = "/mnt/c";

pub struct Disk {
    places: Vec<PathBuf>,
    floor: u64,
    last: Mutex<Option<(Instant, Option<u64>)>>,
}

impl Disk {
    /// The disk of the runs folder and, under WSL, the Windows drive below it.
    pub fn of(runs_dir: &Path) -> Disk {
        let mut places = vec![runs_dir.to_path_buf()];
        if factory_agents::machine::under_wsl() {
            places.push(WINDOWS_DRIVE.into());
        }
        Disk { places, floor: FLOOR, last: Mutex::new(None) }
    }

    #[cfg(test)]
    pub fn with_floor(runs_dir: &Path, floor: u64) -> Disk {
        Disk { places: vec![runs_dir.to_path_buf()], floor, last: Mutex::new(None) }
    }

    /// Free bytes on the fullest of the disks. None when no disk answers: then nothing is held back.
    pub fn free(&self) -> Option<u64> {
        let mut last = self.last.lock();
        if let Some((at, free)) = *last
            && at.elapsed() < KEEP
        {
            return free;
        }
        let free = self.places.iter().filter_map(|p| free_disk(p)).min();
        *last = Some((Instant::now(), free));
        free
    }

    pub fn low(&self) -> bool {
        self.free().is_some_and(|free| free < self.floor)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_fullest_disk_counts_and_a_missing_one_does_not() {
        let dir = tempfile::tempdir().unwrap();
        let free = free_disk(dir.path()).expect("a real disk");
        assert!(free > 0);
        let gone = Disk { places: vec![dir.path().join("gone")], floor: u64::MAX, last: Mutex::new(None) };
        assert!(gone.free().is_none() && !gone.low());
        let both = Disk { places: vec![dir.path().join("gone"), dir.path().into()], floor: u64::MAX, last: Mutex::new(None) };
        assert!(both.free().is_some() && both.low());
        assert!(!Disk::with_floor(dir.path(), 0).low());
    }
}
