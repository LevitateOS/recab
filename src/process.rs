//! Whether the process that began something is still running. A process number
//! alone does not say it: it is given out again. With the moment the process
//! started, in the kernel's own count since the boot, and the boot itself, it
//! names one process for good. No clock is asked, and no file is opened that
//! an ordinary account cannot open.

use serde::{Deserialize, Serialize};
use std::os::unix::fs::MetadataExt;
use std::path::Path;

/// One process of one boot.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Process {
    pub pid: u32,
    /// Clock ticks from the boot to its start (`/proc/<pid>/stat`, field 22).
    started: u64,
    boot_id: String,
    /// The process namespace that `pid` is a number of. In another one the
    /// same number is another process, or none.
    namespace: u64,
}

impl Process {
    /// The process `pid` that runs now; `None` when there is none.
    pub fn of(proc_dir: &Path, pid: u32) -> Option<Self> {
        let (_, started) = stat(proc_dir, pid).ok()??;
        Some(Process {
            pid,
            started,
            boot_id: boot_id(proc_dir)?,
            namespace: namespace(proc_dir)?,
        })
    }

    /// Whether it still runs; `None` when that cannot be told here.
    pub fn running(&self, proc_dir: &Path) -> Option<bool> {
        if boot_id(proc_dir)? != self.boot_id {
            return Some(false);
        }
        if namespace(proc_dir)? != self.namespace {
            return None;
        }
        match stat(proc_dir, self.pid) {
            // Z and X: it ended, and nobody has asked how yet.
            Ok(Some((state, started))) => {
                Some(started == self.started && !matches!(state, 'Z' | 'X'))
            }
            Ok(None) => None,
            // Gone, or `/proc` hides the processes of others (`hidepid`).
            // The kernel tells everyone whether the number is in use.
            Err(_) => {
                // SAFETY: signal 0 sends nothing.
                let gone = unsafe { libc::kill(self.pid as libc::pid_t, 0) } != 0
                    && std::io::Error::last_os_error().raw_os_error() == Some(libc::ESRCH);
                gone.then_some(false)
            }
        }
    }
}

/// The state and start of `pid`; `Ok(None)` when the line cannot be read.
fn stat(proc_dir: &Path, pid: u32) -> std::io::Result<Option<(char, u64)>> {
    let line = std::fs::read_to_string(proc_dir.join(pid.to_string()).join("stat"))?;
    // The name before it is in brackets and may hold anything.
    let fields = |line: &str| {
        let (_, rest) = line.rsplit_once(')')?;
        let mut rest = rest.split_whitespace();
        let state = rest.next()?.chars().next()?;
        Some((state, rest.nth(18)?.parse().ok()?))
    };
    Ok(fields(&line))
}

fn boot_id(proc_dir: &Path) -> Option<String> {
    let text = std::fs::read_to_string(proc_dir.join("sys/kernel/random/boot_id")).ok()?;
    Some(text.trim().to_string())
}

fn namespace(proc_dir: &Path) -> Option<u64> {
    Some(std::fs::metadata(proc_dir.join("self/ns/pid")).ok()?.ino())
}
