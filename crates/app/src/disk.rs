//! Free disk space (DESIGN-RUST.md §3.8). Under Windows, this Linux keeps all of its files in one large file on drive C:. When
//! that drive is full, Linux itself stops with everything in it, while Linux still reports hundreds of free gigabytes. So
//! both are asked, and the smaller number counts.

use factory_core::util::disk_space;
use parking_lot::Mutex;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

/// With less than this left, or less than a tenth of a small disk, live orders start no new task. The file on drive C: that
/// holds Linux seldom grows: it reuses the room of deleted files. But a Windows restore point keeps the old text of every block
/// that changes, so what Linux writes still takes room on C: until Windows throws the oldest restore point away, which it does
/// by itself when they reach their limit: on 2026-12-25 at 1.6 GB free. A floor above that point would stop the factory for
/// good (PILOT-LOG.md, F11).
const FLOOR: u64 = 1 << 30;
/// An answer is used again for this long: asking a Windows drive takes a few milliseconds.
const KEEP: Duration = Duration::from_secs(5);
/// Where WSL shows the drive that its own disk file is on, unless a person moved it.
const WINDOWS_DRIVE: &str = "/mnt/c";

pub struct Disk {
    places: Vec<PathBuf>,
    last: Mutex<Option<(Instant, Space)>>,
}

/// What the disks said together.
#[derive(Clone, Copy)]
pub struct Space {
    /// free bytes on the fullest disk; None when no disk answers: then nothing is held back
    pub free: Option<u64>,
    pub low: bool,
}

impl Disk {
    /// The disk of the runs folder and, under WSL, the Windows drive below it.
    pub fn of(runs_dir: &Path) -> Disk {
        let mut places = vec![runs_dir.to_path_buf()];
        if factory_agents::machine::under_wsl() {
            places.push(WINDOWS_DRIVE.into());
        }
        Disk { places, last: Mutex::new(None) }
    }

    pub fn space(&self) -> Space {
        let mut last = self.last.lock();
        if let Some((at, space)) = *last
            && at.elapsed() < KEEP
        {
            return space;
        }
        let space = judge(self.places.iter().filter_map(|p| disk_space(p)));
        *last = Some((Instant::now(), space));
        space
    }

    pub fn low(&self) -> bool {
        self.space().low
    }

    /// Test hook: what the disks say from now on.
    #[cfg(test)]
    pub fn pretend(&self, low: bool) {
        *self.last.lock() = Some((Instant::now() + Duration::from_secs(3600), Space { free: Some(1), low }));
    }
}

fn judge(disks: impl Iterator<Item = (u64, u64)>) -> Space {
    let mut space = Space { free: None, low: false };
    for (free, all) in disks {
        space.free = Some(space.free.map_or(free, |least| least.min(free)));
        space.low |= free < FLOOR.min(all / 10);
    }
    space
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn one_full_disk_is_enough_and_a_missing_one_says_nothing() {
        const GB: u64 = 1 << 30;
        let of = |disks: &[(u64, u64)]| judge(disks.iter().copied());
        assert!(of(&[(800 * GB, 1000 * GB), (GB / 2, 460 * GB)]).low);
        assert_eq!(of(&[(800 * GB, 1000 * GB), (4 * GB, 460 * GB)]).free, Some(4 * GB));
        assert!(!of(&[(4 * GB, 460 * GB)]).low);
        assert!(!of(&[(2 * GB, 4 * GB)]).low, "a small disk with room");
        assert!(of(&[(GB / 5, 4 * GB)]).low);
        assert!(of(&[]).free.is_none() && !of(&[]).low);
        let dir = tempfile::tempdir().unwrap();
        assert!(disk_space(dir.path()).is_some_and(|(free, all)| 0 < free && free <= all));
        assert!(disk_space(&dir.path().join("gone")).is_none());
    }
}
