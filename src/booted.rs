//! The booted root without anything mounted in it, at
//! [`BOOTED_BIND`](recinit::installed::BOOTED_BIND). On an A/B system `/etc`
//! is an overlay holding this computer's settings, so `/` is not the root as
//! it ships. `copy`, `compare` and the slot files read the root here.
//!
//! The initramfs makes the bind; recab never trusts that it is there. Before
//! every read it checks in `/proc/self/mountinfo` that the topmost mount at
//! that path is the root's own filesystem (same device as `/`, its top
//! folder), read-only, with nothing mounted below it. When nothing is
//! mounted there, recab makes the bind itself (not recursive, private,
//! read-only). Anything else mounted there is refused by name. There is no
//! path on which recab reads `/` instead.

use anyhow::{Context, Result};
use recinit::installed::BOOTED_BIND;
use std::collections::BTreeSet;
use std::ffi::CString;
use std::path::{Path, PathBuf};

use crate::error::refuse;
use crate::target::{Kind, Target};

/// What the mount table says about [`BOOTED_BIND`].
enum Found {
    /// The bare booted root, read-only, nothing below it.
    Bare,
    /// The bare booted root, but writable.
    Writable,
    /// Nothing is mounted there.
    Missing,
}

/// The topmost mount at `point` in `table`.
fn top<'a>(table: &'a [target_root::Mount], point: &Path) -> Option<&'a target_root::Mount> {
    table.iter().rev().find(|m| m.mount_point == point)
}

fn inspect(target: &Target) -> Result<Found> {
    let table = target.mount_table()?;
    let point = Path::new(BOOTED_BIND);
    let root = top(&table, Path::new("/"))
        .ok_or_else(|| refuse("/proc/self/mountinfo has no mount at /"))?;
    let Some(at) = table.iter().rposition(|m| m.mount_point == point) else {
        return Ok(Found::Missing);
    };
    let bind = &table[at];
    if bind.dev != root.dev || bind.root != Path::new("/") || bind.root != root.root {
        return Err(refuse(format!(
            "{BOOTED_BIND} holds '{}' ({}, folder '{}' of device {}:{}) instead of the booted root (device {}:{}), \
             so recab cannot read the booted root without this computer's /etc settings. \
             Unmount it ('umount {BOOTED_BIND}'); recab binds the booted root there itself",
            bind.source,
            bind.fstype,
            bind.root.display(),
            bind.dev.0,
            bind.dev.1,
            root.dev.0,
            root.dev.1
        )));
    }
    // A mount appears in the table after the mount it is mounted in.
    if let Some(below) = table[at + 1..]
        .iter()
        .find(|m| m.mount_point != point && m.mount_point.starts_with(point))
    {
        return Err(refuse(format!(
            "'{}' ({}) is mounted inside {BOOTED_BIND}, so the booted root there is not bare. \
             Unmount it ('umount {}') and run the command again",
            below.mount_point.display(),
            below.source,
            below.mount_point.display()
        )));
    }
    Ok(if bind.options.split(',').any(|o| o == "ro") {
        Found::Bare
    } else {
        Found::Writable
    })
}

fn mount(source: &str, target: &str, flags: libc::c_ulong, what: &str) -> Result<()> {
    let source = CString::new(source)?;
    let target_c = CString::new(target)?;
    // SAFETY: both strings are NUL terminated and live through the call.
    let rc = unsafe {
        libc::mount(
            source.as_ptr(),
            target_c.as_ptr(),
            std::ptr::null(),
            flags,
            std::ptr::null(),
        )
    };
    if rc != 0 {
        return Err(std::io::Error::last_os_error()).with_context(|| format!("{what} at {target}"));
    }
    Ok(())
}

/// The bare booted root, checked (and bound when missing) now. Only for the
/// running system; needs root to bind.
pub(crate) fn bare_root(target: &Target) -> Result<PathBuf> {
    if target.kind != Kind::Running {
        return Err(refuse(
            "the bare booted root exists only on the running system",
        ));
    }
    match inspect(target)? {
        Found::Bare => {}
        Found::Writable => {
            mount(
                "none",
                BOOTED_BIND,
                libc::MS_REMOUNT | libc::MS_BIND | libc::MS_RDONLY,
                "making the bare booted root read-only",
            )?;
        }
        Found::Missing => {
            eprintln!(
                "recab: {BOOTED_BIND} is not mounted; binding the booted root there (read-only, without what is mounted in it)"
            );
            std::fs::create_dir_all(BOOTED_BIND)
                .with_context(|| format!("creating '{BOOTED_BIND}'"))?;
            // Not recursive: nothing mounted in the root comes along.
            mount("/", BOOTED_BIND, libc::MS_BIND, "binding the booted root")?;
            // A bind of a shared / would receive every later mount under /.
            mount(
                "none",
                BOOTED_BIND,
                libc::MS_PRIVATE,
                "making the bare booted root private",
            )?;
            mount(
                "none",
                BOOTED_BIND,
                libc::MS_REMOUNT | libc::MS_BIND | libc::MS_RDONLY,
                "making the bare booted root read-only",
            )?;
        }
    }
    match inspect(target)? {
        Found::Bare => Ok(PathBuf::from(BOOTED_BIND)),
        _ => Err(refuse(format!(
            "{BOOTED_BIND} is still not the read-only bare booted root after recab bound it; \
             unmount it ('umount {BOOTED_BIND}') and run the command again"
        ))),
    }
}

/// The boundaries of a copy or comparison of the bare booted root with the
/// root at `other`: the mount points of the live `/` (so what the root hides
/// under `/var` or a data disk's mount point is not read), except `etc`,
/// whose mount is the settings overlay and whose folder the bare root holds
/// as shipped, and the mount points inside `other`.
/// Without `other` (the other root is not mounted), the live `/` alone.
pub(crate) fn boundaries(other: Option<&Path>) -> Result<BTreeSet<Vec<u8>>> {
    let mut roots = vec![Path::new("/")];
    roots.extend(other);
    let mut found = crate::filesystem::boundaries(&roots)?;
    found.remove(b"etc".as_slice());
    Ok(found)
}
