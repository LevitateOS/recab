//! Whether anything was written to the other root since a moment.
//!
//! Nobody tells recab of a file changed by hand, but ext4 counts: every
//! change of a file, folder, link, owner, mode or attribute is part of a
//! journal transaction, and `/proc/fs/jbd2/<device>-8/info`, readable by
//! everyone, says how many were committed since the filesystem was mounted.
//! What is still only in memory is not counted, so a filesystem is synced
//! before its count is believed. The count is taken and not
//! `/sys/fs/ext4/<device>/session_write_kbytes`, because that one also moves
//! when the kernel moves finished work out of the journal, and stands still
//! where the block layer counts nothing for a partition.
//!
//! The count starts again at every mount. The inode number of the
//! filesystem's folder in sysfs is another at each, and tells them apart.
//!
//! Reading a file can write its access time. That would count too, so the
//! other root is made `noatime` before a mark is taken.

use serde::{Deserialize, Serialize};
use std::fs::File;
use std::os::fd::AsRawFd;
use std::os::unix::fs::MetadataExt;
use std::path::Path;
use std::time::{Duration, Instant};

/// How long `status` waits for changes in memory to reach the disk. Longer
/// means that much was just written: then the answer is that something was.
const PATIENCE: Duration = Duration::from_secs(2);

/// What a mounted filesystem was at one moment.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Mark {
    /// The inode number of `/sys/fs/ext4/<device>`: this mount of it.
    mounted: u64,
    /// The transactions committed since.
    transactions: u64,
}

impl Mark {
    /// The filesystem mounted at `point`, with all that was written to it on
    /// the disk. For root, right before the root is read: a write during the
    /// reading then counts as one after it. `None` when it cannot be told.
    pub fn take(point: &Path) -> Option<Self> {
        let root = File::open(point).ok()?;
        no_access_times(&root);
        // A sync can start a transaction of its own (ext4 now and then
        // brings its superblock up to date), so until it rests.
        let mut last = None;
        for _ in 0..5 {
            // SAFETY: syncfs on a descriptor this function owns.
            if unsafe { libc::syncfs(root.as_raw_fd()) } != 0 {
                return None;
            }
            let now = Self::now(&root);
            if now.is_none() || now == last {
                return now;
            }
            last = now;
        }
        last
    }

    /// Nothing was written to the filesystem at `point` since this mark.
    /// Needs no root. `false` when that cannot be told.
    pub fn holds(&self, point: &Path) -> bool {
        let Ok(root) = File::open(point) else {
            return false;
        };
        let same = || Self::now(&root).as_ref() == Some(self);
        same() && synced(&root) && same()
    }

    fn now(root: &File) -> Option<Self> {
        let device = root.metadata().ok()?.dev();
        let (major, minor) = (libc::major(device), libc::minor(device));
        // `nvme0n1p2`, or `dm-1` for an open LUKS container.
        let link = std::fs::read_link(format!("/sys/dev/block/{major}:{minor}")).ok()?;
        let name = link.file_name()?.to_str()?;
        let mounted = std::fs::metadata(format!("/sys/fs/ext4/{name}"))
            .ok()?
            .ino();
        // The journal is inode 8 of an ext4.
        let info = std::fs::read_to_string(format!("/proc/fs/jbd2/{name}-8/info")).ok()?;
        let (transactions, _) = info.split_once(" transactions ")?;
        Some(Mark {
            mounted,
            transactions: transactions.trim().parse().ok()?,
        })
    }
}

/// Reading through the mount `root` is of writes no access times from now
/// on. Where that is refused, reading counts as a write.
fn no_access_times(root: &File) {
    let attributes = libc::mount_attr {
        attr_set: libc::MOUNT_ATTR_NOATIME,
        attr_clr: libc::MOUNT_ATTR__ATIME,
        propagation: 0,
        userns_fd: 0,
    };
    // SAFETY: an empty NUL-terminated path (the descriptor itself is meant)
    // and a structure of the size given, both valid for the call.
    unsafe {
        libc::syscall(
            libc::SYS_mount_setattr,
            root.as_raw_fd(),
            c"".as_ptr(),
            libc::AT_EMPTY_PATH,
            &attributes,
            std::mem::size_of::<libc::mount_attr>(),
        );
    }
}

/// Sync the filesystem `root` is on, waiting at most [`PATIENCE`]. A sync
/// cannot be broken off, and a process does not end before its threads have,
/// so a child does it and is left behind when it takes longer.
fn synced(root: &File) -> bool {
    let fd = root.as_raw_fd() as libc::c_uint;
    // SAFETY: between fork and _exit the child makes only system calls.
    let child = unsafe { libc::fork() };
    if child == 0 {
        // It must not keep the caller's pipes and locks open.
        // SAFETY: system calls on this process's own descriptors.
        unsafe {
            let below = fd == 0 || libc::syscall(libc::SYS_close_range, 0, fd - 1, 0) == 0;
            let above = libc::syscall(libc::SYS_close_range, fd + 1, libc::c_uint::MAX, 0) == 0;
            let done = below && above && libc::syncfs(fd as libc::c_int) == 0;
            libc::_exit(if done { 0 } else { 1 });
        }
    }
    if child < 0 {
        return false;
    }
    let start = Instant::now();
    loop {
        let mut status = 0;
        // SAFETY: waits for the child made above.
        match unsafe { libc::waitpid(child, &mut status, libc::WNOHANG) } {
            0 if start.elapsed() < PATIENCE => std::thread::sleep(Duration::from_micros(500)),
            pid if pid == child => {
                return libc::WIFEXITED(status) && libc::WEXITSTATUS(status) == 0
            }
            _ => return false,
        }
    }
}
