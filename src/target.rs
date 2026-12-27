//! The system recab looks at in one run, decided once: the running system,
//! or a system installed under a root (`init`, `verify-installation`). Every
//! path and fact recab reads about it comes from here.

use anyhow::{Context, Result};
use distro_profile::{os_release_fact, os_release_value, InitSystem};
use std::path::{Path, PathBuf};

use crate::error::{classified, refuse, ErrorClass};
use recpart::policy::{ESP_MOUNT, STATE_MOUNT};

/// recab's directory under the shared `/var` partition.
const STATE_DIR: &str = "lib/recab";

/// Which system the run looks at.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Kind {
    /// The running system: its root partition is the kernel command line's
    /// `root=`, and its firmware variables are this machine's.
    Running,
    /// A system mounted at `root` (an install target): its root partition is
    /// the one mounted there; which firmware boots it is unknown.
    Installed,
}

/// The firmware's variables, as this machine exposes them.
#[derive(Clone)]
pub(crate) struct Firmware {
    /// `/sys/firmware/efi`, present when the machine booted through UEFI.
    pub efi_dir: PathBuf,
    /// The variables (efivarfs).
    pub efivars: PathBuf,
}

#[derive(Clone)]
pub(crate) struct Target {
    pub kind: Kind,
    /// The system's `/`.
    pub root: PathBuf,
    /// Its ESP, where the entries, loader.conf and kernels live.
    pub esp: PathBuf,
    /// recab's directory on the shared `/var` (the installation record).
    pub state_dir: PathBuf,
    /// The run lock: always this machine's, whichever system the run looks at.
    pub lock: PathBuf,
    /// `None` for an installed system, whose firmware recab cannot see.
    pub firmware: Option<Firmware>,
    /// This machine's `/proc`.
    pub proc_dir: PathBuf,
    /// OpenRC's state directory and the system's runlevels.
    pub openrc_dir: PathBuf,
    pub runlevels_dir: PathBuf,
    /// The os-release, read once.
    os_release: String,
    os_release_path: PathBuf,
}

/// `absolute` (a path on the system) under `root`.
fn under(root: &Path, absolute: &str) -> PathBuf {
    root.join(absolute.trim_start_matches('/'))
}

/// The system's os-release, and the file it came from.
fn os_release(root: &Path) -> Result<(String, PathBuf)> {
    let opened = crate::filesystem::Root::open(root)?;
    for file in ["etc/os-release", "usr/lib/os-release"] {
        if let Some(text) = opened.optional_text(Path::new(file))? {
            return Ok((text, under(root, file)));
        }
    }
    Err(refuse(format!("'{}' has no os-release", root.display())))
}

impl Target {
    /// The running system.
    pub fn running() -> Result<Self> {
        let root = PathBuf::from("/");
        let (os_release, os_release_path) = os_release(&root)?;
        let efi_dir = PathBuf::from("/sys/firmware/efi");
        Ok(Self {
            kind: Kind::Running,
            esp: under(&root, ESP_MOUNT),
            state_dir: under(&root, STATE_MOUNT).join(STATE_DIR),
            lock: PathBuf::from("/run/lock/recab.lock"),
            firmware: Some(Firmware {
                efivars: efi_dir.join("efivars"),
                efi_dir,
            }),
            proc_dir: PathBuf::from("/proc"),
            openrc_dir: PathBuf::from("/run/openrc"),
            runlevels_dir: under(&root, "etc/runlevels"),
            root,
            os_release,
            os_release_path,
        })
    }

    /// The system installed under `root`: its ESP and `/var` where the
    /// layout mounts them, its os-release, its root the partition mounted at
    /// `root`. The lock stays this machine's.
    pub fn installed(root: &Path) -> Result<Self> {
        let running = Self::running()?;
        let (os_release, os_release_path) = os_release(root)?;
        Ok(Self {
            kind: Kind::Installed,
            root: root.to_path_buf(),
            esp: under(root, ESP_MOUNT),
            state_dir: under(root, STATE_MOUNT).join(STATE_DIR),
            runlevels_dir: under(root, "etc/runlevels"),
            firmware: None,
            os_release,
            os_release_path,
            ..running
        })
    }

    /// The kernel command line of the running system.
    pub fn cmdline_path(&self) -> PathBuf {
        self.proc_dir.join("cmdline")
    }

    /// This machine's mount table.
    pub fn mount_table(&self) -> Result<Vec<target_root::Mount>> {
        Ok(target_root::mount_table_at(
            &self.proc_dir.join("self/mountinfo"),
        )?)
    }

    /// The entries' name prefix: the os-release `ID`, lower-cased. `init`
    /// names the entries by it and every reader finds them by it.
    pub fn entry_prefix(&self) -> Result<String> {
        os_release_value(&self.os_release, "ID")
            .filter(|id| {
                !id.is_empty()
                    && id
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
            })
            .map(|id| id.to_ascii_lowercase())
            .ok_or_else(|| {
                refuse(format!(
                    "'{}' has no ID, which names the boot entries",
                    self.os_release_path.display()
                ))
            })
    }

    /// The os-release `NAME` (entry titles), else its `ID`.
    pub fn os_name(&self) -> Result<String> {
        match os_release_value(&self.os_release, "NAME") {
            Some(name) => Ok(name),
            None => self.entry_prefix(),
        }
    }

    /// The init system of the distro profile (`REC_INIT`).
    pub fn init(&self) -> Result<InitSystem> {
        os_release_fact(&self.os_release, "REC_INIT").map_err(|err| {
            classified(
                ErrorClass::BackendUnavailable,
                format!("{}: {err}", self.os_release_path.display()),
            )
        })
    }

    /// Hold the exclusive recab lock, released when the [`Lock`] is
    /// dropped. Every writer of the other root holds it, recab or Recipe;
    /// this is recab's one place that takes it.
    ///
    /// - Inherited: when `RECAB_LOCK_FD` names a descriptor that is the
    ///   lock file (same device and inode) and `flock(LOCK_EX|LOCK_NB)` on
    ///   it succeeds, the parent's lock is this run's. The descriptor is
    ///   closed on exec again and never unlocked (that would release the
    ///   parent's lock too).
    /// - Otherwise the file is locked here. When another process holds it,
    ///   recab says who (the holder line) and waits. Once locked it writes
    ///   its own holder line: `<pid> <started-at RFC 3339> <command>`.
    pub fn lock(&self) -> Result<Lock> {
        use std::io::{Read, Seek, Write};
        use std::os::fd::AsRawFd;
        use std::os::unix::fs::OpenOptionsExt;
        if let Some(lock) = self.inherited_lock() {
            return Ok(lock);
        }
        if let Some(parent) = self.lock.parent() {
            std::fs::create_dir_all(parent)
                .with_context(|| format!("creating '{}'", parent.display()))?;
        }
        let mut file = std::fs::OpenOptions::new()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            // Whoever can open the file can hold the lock.
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW)
            .open(&self.lock)
            .with_context(|| format!("opening lock '{}'", self.lock.display()))?;
        let locked = |file: &std::fs::File, how: libc::c_int| -> std::io::Result<bool> {
            // SAFETY: flock on a descriptor this function owns.
            if unsafe { libc::flock(file.as_raw_fd(), how) } == 0 {
                return Ok(true);
            }
            let err = std::io::Error::last_os_error();
            if err.raw_os_error() == Some(libc::EWOULDBLOCK) {
                Ok(false)
            } else {
                Err(err)
            }
        };
        let failed = |err: std::io::Error| {
            anyhow::Error::from(err).context(format!("locking '{}'", self.lock.display()))
        };
        if !locked(&file, libc::LOCK_EX | libc::LOCK_NB).map_err(failed)? {
            let mut holder = String::new();
            let _ = file.read_to_string(&mut holder);
            eprintln!("recab: {}", waiting_text(holder.trim(), &self.lock));
            // Tried again and again, not blocked in flock: a front end's
            // stop ends the wait too.
            loop {
                match locked(&file, libc::LOCK_EX | libc::LOCK_NB) {
                    Ok(true) => break,
                    Ok(false) => {}
                    Err(err) if err.kind() == std::io::ErrorKind::Interrupted => {}
                    Err(err) => return Err(failed(err)),
                }
                crate::stop::check()?;
                std::thread::sleep(std::time::Duration::from_millis(100));
            }
        }
        let command = std::env::args().collect::<Vec<_>>().join(" ");
        let line = format!("{} {} {command}\n", std::process::id(), crate::time::now());
        file.set_len(0)?;
        file.rewind()?;
        file.write_all(line.as_bytes())?;
        Ok(Lock { file })
    }

    /// The lock a parent passed through `RECAB_LOCK_FD`, when that
    /// descriptor is this lock file and holds the lock.
    fn inherited_lock(&self) -> Option<Lock> {
        use std::os::fd::{FromRawFd, RawFd};
        use std::os::unix::fs::MetadataExt;
        let fd: RawFd = std::env::var(LOCK_FD_ENV).ok()?.parse().ok()?;
        if fd < 0 {
            return None;
        }
        let mut st: libc::stat = unsafe { std::mem::zeroed() };
        // SAFETY: fstat only reads the descriptor's status into `st`.
        if unsafe { libc::fstat(fd, &mut st) } != 0 {
            return None;
        }
        let file = std::fs::symlink_metadata(&self.lock).ok()?;
        if st.st_dev != file.dev() || st.st_ino != file.ino() {
            return None;
        }
        // SAFETY: the descriptor is the lock file (checked above); the
        // parent's open file description already holds the lock, so this
        // succeeds at once, and it never blocks.
        if unsafe { libc::flock(fd, libc::LOCK_EX | libc::LOCK_NB) } != 0 {
            return None;
        }
        // SAFETY: fcntl on a descriptor checked to be open.
        unsafe {
            let flags = libc::fcntl(fd, libc::F_GETFD);
            if flags < 0 || libc::fcntl(fd, libc::F_SETFD, flags | libc::FD_CLOEXEC) < 0 {
                return None;
            }
        }
        // SAFETY: the descriptor was passed to this process to own; closing
        // it at the end leaves the parent's lock in place.
        Some(Lock {
            file: unsafe { std::fs::File::from_raw_fd(fd) },
        })
    }
}

/// The variable that names the descriptor of a lock the parent passed on.
pub(crate) const LOCK_FD_ENV: &str = "RECAB_LOCK_FD";
/// The descriptor number a holder passes the lock on as.
const PASSED_FD: libc::c_int = 9;

/// What a process waiting for the lock prints, from the holder line
/// `<pid> <started-at> <command>`.
fn waiting_text(holder: &str, lock: &Path) -> String {
    let mut fields = holder.splitn(3, ' ');
    match (fields.next(), fields.next(), fields.next()) {
        (Some(pid), Some(since), Some(command))
            if !command.trim().is_empty() && pid.bytes().all(|b| b.is_ascii_digit()) =>
        {
            format!(
                "waiting for {} (pid {pid}, since {}) to finish",
                command.trim(),
                crate::time::local_clock(since)
            )
        }
        _ => format!(
            "waiting for another recab or Recipe run that holds '{}' to finish",
            lock.display()
        ),
    }
}

/// The recab lock, held until dropped (see [`Target::lock`]).
pub(crate) struct Lock {
    file: std::fs::File,
}

impl Lock {
    /// Pass the lock to the one child `command` starts: the child gets it
    /// as descriptor 9, open across exec, and `RECAB_LOCK_FD=9`. recab's own
    /// descriptor stays closed on exec, so no other child gets it.
    pub fn pass_to(&self, command: &mut std::process::Command) {
        use std::os::fd::AsRawFd;
        use std::os::unix::process::CommandExt;
        let fd = self.file.as_raw_fd();
        command.env(LOCK_FD_ENV, PASSED_FD.to_string());
        // SAFETY: dup2 and fcntl are async-signal-safe, as pre_exec needs.
        unsafe {
            command.pre_exec(move || {
                if fd != PASSED_FD && libc::dup2(fd, PASSED_FD) < 0 {
                    return Err(std::io::Error::last_os_error());
                }
                // dup2 leaves the copy open across exec; when the lock is
                // descriptor 9 already, its close-on-exec flag is cleared here.
                let flags = libc::fcntl(PASSED_FD, libc::F_GETFD);
                if flags < 0 || libc::fcntl(PASSED_FD, libc::F_SETFD, flags & !libc::FD_CLOEXEC) < 0
                {
                    return Err(std::io::Error::last_os_error());
                }
                Ok(())
            });
        }
    }
}

/// The PARTUUID of `device`, which recab names root partitions by. A device
/// open through dm-crypt (a mapping) gives its backing partition's
/// (`target_root::partuuid` resolves through the mapping).
pub(crate) fn partuuid(device: &Path) -> Result<String> {
    target_root::partuuid(device)
        .with_context(|| format!("reading the PARTUUID of '{}'", device.display()))?
        .map(|id| id.to_ascii_lowercase())
        .ok_or_else(|| {
            refuse(format!(
                "'{}' has no PARTUUID; root partitions must be GPT partitions",
                device.display()
            ))
        })
}

/// Root, for `command`.
pub(crate) fn require_root(command: &str) -> Result<()> {
    if !target_root::is_root() {
        return Err(classified(
            ErrorClass::Permission,
            format!("{command} must run as root"),
        ));
    }
    Ok(())
}
