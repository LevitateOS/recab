//! The other root's partition: finding it, opening its LUKS container when it
//! has one, unlocking its block device, mounting it and, when it cannot be
//! used, creating its filesystem anew (inside the container, never over the
//! LUKS header).

use anyhow::{Context, Result};
use std::fs;
use std::os::fd::AsRawFd;
use std::os::unix::fs::{FileTypeExt, MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::process::Command;

use crate::error::refuse;

/// Where the other root is mounted, read-write, on a running A/B system. The
/// initramfs mounts it here at every boot; `copy` mounts it here when it
/// is not.
pub const OTHER_MOUNT: &str = "/run/recab/other";

/// `BLKROSET`: set a block device's read-only flag.
const BLKROSET: libc::Ioctl = 0x125d;

/// The one block device with PARTUUID `uuid`.
pub(crate) fn device(uuid: &str) -> Result<PathBuf> {
    // The kernel says it in sysfs without a process; one from before 6.9 does
    // not, and there blkid reads the partition tables. Not udev's link: two
    // partitions with one id share that, and a cloned disk has to be refused.
    let named = kernel_partitions(uuid);
    if let [one] = named.as_slice() {
        if fs::metadata(one).is_ok_and(|m| m.file_type().is_block_device()) {
            return Ok(one.clone());
        }
    }
    let output = Command::new("blkid")
        .args(["-c", "/dev/null", "-o", "device", "-t"])
        .arg(format!("PARTUUID={uuid}"))
        .output()
        .context("running blkid")?;
    let text = String::from_utf8_lossy(&output.stdout);
    let devices = text
        .lines()
        .filter(|l| !l.trim().is_empty())
        .collect::<Vec<_>>();
    match devices.as_slice() {
        [one] => {
            let device = fs::canonicalize(one.trim())?;
            if !fs::metadata(&device)?.file_type().is_block_device() {
                return Err(refuse(format!(
                    "'{}' is not a block device",
                    device.display()
                )));
            }
            Ok(device)
        }
        [] => Err(refuse(format!("no partition has PARTUUID {uuid}"))),
        _ => Err(refuse(format!(
            "more than one partition has PARTUUID {uuid}; detach the cloned disk"
        ))),
    }
}

/// The partitions whose PARTUUID, as the kernel read it, is `uuid`.
fn kernel_partitions(uuid: &str) -> Vec<PathBuf> {
    let Ok(blocks) = fs::read_dir("/sys/class/block") else {
        return Vec::new();
    };
    blocks
        .flatten()
        .filter_map(|block| {
            let uevent = fs::read_to_string(block.path().join("uevent")).ok()?;
            let value = |key: &str| uevent.lines().find_map(|line| line.strip_prefix(key));
            value("PARTUUID=")?
                .eq_ignore_ascii_case(uuid)
                .then(|| Path::new("/dev").join(value("DEVNAME=").unwrap_or_default()))
        })
        .collect()
}

/// Where `device` is mounted, and whether that mount is read-only. `device`
/// is the filesystem device: the open mapping of an encrypted root.
pub(crate) fn mounted(device: &Path) -> Result<Option<(PathBuf, bool)>> {
    let rdev = fs::metadata(device)?.rdev();
    let table = target_root::mount_table()?;
    Ok(table
        .iter()
        .rev()
        .find(|m| libc::makedev(m.dev.0, m.dev.1) == rdev)
        .map(|m| {
            (
                m.mount_point.clone(),
                m.options.split(',').any(|o| o == "ro"),
            )
        }))
}

/// Clear `device`'s read-only flag (the initramfs sets it on the booted
/// root's mapping). `device` is the filesystem device.
pub(crate) fn unlock(device: &Path) -> Result<()> {
    let file = fs::File::open(device).with_context(|| format!("opening '{}'", device.display()))?;
    let value: libc::c_int = 0;
    // SAFETY: BLKROSET reads one int from a pointer valid for the call.
    if unsafe { libc::ioctl(file.as_raw_fd(), BLKROSET, &value) } < 0 {
        return Err(std::io::Error::last_os_error())
            .with_context(|| format!("making '{}' writable", device.display()));
    }
    Ok(())
}

/// Mount `device` (ext4) at `point` read-write, creating `point`. Reading it
/// writes no access times ([`crate::written`]).
pub(crate) fn mount(device: &Path, point: &Path) -> Result<()> {
    fs::create_dir_all(point).with_context(|| format!("creating '{}'", point.display()))?;
    target_root::run(
        Command::new("mount")
            .args(["-t", "ext4", "-o", "rw,nosuid,nodev,noatime"])
            .arg(device)
            .arg(point),
    )?;
    Ok(())
}

/// Mount `device` (ext4) at `point` read-only, creating `point`. `false`:
/// mount refused the filesystem. A mount that could not run or was ended
/// says nothing about the filesystem and is an error.
pub(crate) fn mount_to_read(device: &Path, point: &Path) -> Result<bool> {
    fs::create_dir_all(point).with_context(|| format!("creating '{}'", point.display()))?;
    let output = Command::new("mount")
        .args(["-t", "ext4", "-o", "ro,nosuid,nodev"])
        .arg(device)
        .arg(point)
        .output()
        .context("running mount")?;
    match output.status.code() {
        Some(0) => Ok(true),
        // mount(8): "mount failure".
        Some(32) => Ok(false),
        _ => Err(refuse(format!(
            "mounting '{}' at '{}' failed ({}): {}",
            device.display(),
            point.display(),
            target_root::status_text(output.status),
            String::from_utf8_lossy(&output.stderr).trim()
        ))),
    }
}

/// Make the mount at `point` read-write.
pub(crate) fn remount_writable(point: &Path) -> Result<()> {
    target_root::run(Command::new("mount").args(["-o", "remount,rw"]).arg(point))?;
    Ok(())
}

pub(crate) fn unmount(point: &Path) -> Result<()> {
    target_root::run(Command::new("umount").arg(point))?;
    Ok(())
}

/// Create a new, empty ext4 filesystem on `device` (the filesystem device:
/// the open mapping of an encrypted root), keeping its label. Its PARTUUID,
/// which names it in the boot entries, is the partition's and stays. A LUKS
/// container itself is never formatted: its header and keyslots stay.
pub(crate) fn make_filesystem(device: &Path) -> Result<()> {
    if crate::luks::is_luks(device)? {
        return Err(refuse(format!(
            "'{}' is a LUKS container, not a filesystem; recab makes the filesystem inside its open mapping",
            device.display()
        )));
    }
    let label = target_root::blkid_tag(device, "LABEL").ok().flatten();
    let mut command = Command::new("mkfs.ext4");
    command.args(["-F", "-q"]);
    if let Some(label) = &label {
        command.args(["-L", label]);
    }
    target_root::run(command.arg(device))
        .with_context(|| format!("creating a filesystem on '{}'", device.display()))?;
    Ok(())
}

/// The other root's filesystem type and label from blkid (`None` when it has
/// no signature at all). The type is lower case (`ext4`, `ntfs`, `swap`).
pub(crate) fn filesystem_type(device: &Path) -> Result<(Option<String>, Option<String>)> {
    let fs = target_root::blkid_tag(device, "TYPE")
        .ok()
        .flatten()
        .map(|t| t.to_ascii_lowercase());
    let label = target_root::blkid_tag(device, "LABEL").ok().flatten();
    Ok((fs, label))
}

/// Refuse to create the other root `slot`'s filesystem anew when blkid shows
/// a filesystem that is not the ext4 recab manages: reformatting the
/// partition in place keeps its PARTUUID, so this may be someone's files,
/// and `mkfs.ext4 -F` would erase them. An empty partition (no signature)
/// and a damaged ext4 pass. `--fresh` is the explicit erase.
pub(crate) fn require_fresh_or_ext4(device: &Path, slot: crate::Slot) -> Result<()> {
    let (fs, label) = filesystem_type(device)?;
    match fs.as_deref() {
        None | Some("ext4") => Ok(()),
        Some(other) => Err(refuse(format!(
            "root {slot} ('{}') holds a {other} filesystem{}, not the ext4 filesystem of this installation. \
'recab copy' and 'recab update' make the other root a copy of the booted root, erasing that filesystem. \
Back up anything you keep there, then pass --fresh to create its filesystem anew",
            device.display(),
            label.map(|l| format!(" labelled '{l}'")).unwrap_or_default(),
        ))),
    }
}

/// Refuse to create the other root `slot`'s filesystem anew while something
/// holds `device` (the filesystem device: the open mapping of an encrypted
/// root), such as a mount in another mount namespace: the exclusive open
/// mkfs.ext4 makes too. Any other failed open is left to the steps after.
pub(crate) fn require_not_in_use(device: &Path, slot: crate::Slot) -> Result<()> {
    let opened = fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_EXCL)
        .open(device);
    match opened {
        Err(err) if err.raw_os_error() == Some(libc::EBUSY) => Err(refuse(format!(
            "root {slot} ('{}') is in use, though it is not mounted here: another mount namespace (a container or a service) may have it mounted, so its filesystem cannot be created anew; nothing was changed. \
Stop what uses it ('grep -lw {number} /proc/*/mountinfo' finds it), then run the command again",
            device.display(),
            number = fs::metadata(device)
                .map(|m| format!("{}:{}", libc::major(m.rdev()), libc::minor(m.rdev())))
                .unwrap_or_else(|_| device.display().to_string()),
        ))),
        _ => Ok(()),
    }
}

/// A temporary mount, unmounted (and its directory removed) when dropped.
pub(crate) struct Mounted {
    pub point: PathBuf,
}

impl Mounted {
    /// `device` mounted at `point` with `options`.
    pub fn new(device: &Path, point: &Path, options: &str) -> Result<Self> {
        fs::create_dir_all(point).with_context(|| format!("creating '{}'", point.display()))?;
        target_root::run(
            Command::new("mount")
                .args(["-t", "ext4", "-o", options])
                .arg(device)
                .arg(point),
        )?;
        Ok(Self {
            point: point.to_path_buf(),
        })
    }
}

impl Drop for Mounted {
    fn drop(&mut self) {
        // Never panics: at the end of a stopped compare the front end may be
        // gone already.
        match unmount(&self.point) {
            Ok(()) => {
                let _ = fs::remove_dir(&self.point);
            }
            Err(err) => crate::stop::emit(&format!("recab: warning: {err:#}")),
        }
    }
}
