//! LUKS2 handling: encrypted roots and `/var` are one container per
//! partition, opened by their mapping `/dev/mapper/luks-<partuuid>` and read
//! through it. The passphrase and the recovery key open slots 0 and 1 (typed
//! at the boot prompt); the disk key in slot 2 opens `/var` and the other
//! root without a prompt. Every secret travels on stdin or a 0600 key file,
//! never on a command line or in the environment.

use anyhow::{Context, Result};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use crate::error::refuse;

/// recab's disk key, relative to a root: it opens `/var` and the other root.
pub const DISK_KEY_REL: &str = "usr/lib/recab/disk.key";

/// The mapping's name for the partition with PARTUUID `uuid`, lower case.
/// Any tool derives it from the PARTUUID without reading anything else.
pub fn mapper_name(uuid: &str) -> String {
    format!("luks-{}", uuid.to_ascii_lowercase())
}

/// The open mapping's device node.
pub fn mapper_device(uuid: &str) -> PathBuf {
    PathBuf::from(format!("/dev/mapper/{}", mapper_name(uuid)))
}

/// Whether `partition` holds a LUKS container.
pub fn is_luks(partition: &Path) -> Result<bool> {
    use std::io::Read;
    if let Ok(mut file) = std::fs::File::open(partition) {
        let mut magic = [0u8; 6];
        if file.read_exact(&mut magic).is_ok() {
            return Ok(&magic == b"LUKS\xba\xbe");
        }
    }
    let kind = target_root::blkid_tag(partition, "TYPE")
        .with_context(|| format!("reading the filesystem type of '{}'", partition.display()))?;
    Ok(kind.is_some_and(|kind| kind == "crypto_LUKS"))
}

/// The filesystem device of `partition`: the open mapping when one is open
/// on it, else the partition itself. Mount, fsck, mkfs and `rdev` comparisons
/// use this; the LUKS header and its keyslots are never touched by them.
pub fn filesystem_device(partition: &Path) -> Result<PathBuf> {
    target_root::filesystem_device(partition)
        .with_context(|| format!("reading the open mapping of '{}'", partition.display()))
}

/// Open `partition` (a LUKS container) as `mapper`, with the disk key in
/// `key_file`, naming keyslot 2 (without it cryptsetup tries slots 0 and 1
/// first and runs argon2id twice before it reaches slot 2).
pub fn open_with_key(partition: &Path, mapper: &str, key_file: &Path) -> Result<()> {
    let output = Command::new("cryptsetup")
        .args([
            "open",
            "--key-slot",
            "2",
            "--key-file",
        ])
        .arg(key_file)
        .arg(partition)
        .arg(mapper)
        .output()
        .with_context(|| format!("running cryptsetup open on '{}'", partition.display()))?;
    if !output.status.success() {
        anyhow::bail!(
            "cryptsetup open of '{}' failed: {}",
            partition.display(),
            String::from_utf8_lossy(&output.stderr).trim()
        );
    }
    Ok(())
}

/// Whether `key_file` opens `device` in `slot` (`cryptsetup open
/// --test-passphrase`): `false` when the key is wrong, an error when the
/// device cannot be tested.
pub fn test_keyslot(device: &Path, slot: u32, key_file: &Path) -> Result<bool> {
    let output = Command::new("cryptsetup")
        .args([
            "open",
            "--test-passphrase",
            "--key-slot",
            &slot.to_string(),
            "--key-file",
        ])
        .arg(key_file)
        .arg(device)
        .output()
        .with_context(|| format!("running cryptsetup open --test-passphrase on '{}'", device.display()))?;
    Ok(output.status.success())
}

/// Whether `luksDump` reads `partition`: a damaged header fails here.
pub fn header_readable(partition: &Path) -> bool {
    Command::new("cryptsetup")
        .args(["luksDump", &partition.to_string_lossy()])
        .output()
        .is_ok_and(|output| output.status.success())
}

/// Open `partition` with the disk key in `key_file` when it is a LUKS
/// container that is not open yet, and return its filesystem device.
/// Refuses (naming the `luksAddKey` fix) when the disk key does not open it,
/// and (naming the `luksFormat` fix) when its header is damaged.
pub fn open_with_disk_key(partition: &Path, what: &str, key_file: &Path) -> Result<PathBuf> {
    if !is_luks(partition)? {
        return Ok(partition.to_path_buf());
    }
    let fsdev = filesystem_device(partition)?;
    let canonical = fs::canonicalize(partition).unwrap_or_else(|_| partition.to_path_buf());
    if fsdev != canonical {
        return Ok(fsdev);
    }
    let mapper = mapper_name(&crate::target::partuuid(partition)?);
    open_with_key(partition, &mapper, key_file).map_err(|_| {
        if !header_readable(partition) {
            refuse(format!(
                "{what}'s encryption header is damaged (cryptsetup cannot read it). Make a new one with `cryptsetup luksFormat --type luks2 {}`, add the disk key as below, then run the command again; recab makes the filesystem",
                partition.display()
            ))
        } else {
            refuse(format!(
                "{what} does not accept the disk key '{}'. Add it with: `cryptsetup luksAddKey {} {} --pbkdf pbkdf2 --pbkdf-force-iterations 1000` (asked for the passphrase), then run the command again",
                key_file.display(),
                partition.display(),
                key_file.display()
            ))
        }
    })?;
    filesystem_device(partition)
}

/// Open `partition` with this root's disk key (`/usr/lib/recab/disk.key`)
/// and return its filesystem device. See [`open_with_disk_key`].
pub fn open_other(partition: &Path, what: &str) -> Result<PathBuf> {
    open_with_disk_key(partition, what, &Path::new("/").join(DISK_KEY_REL))
}

/// Write `bytes` to `path` with mode 0600 (the disk key in a root).
pub fn write_key(path: &Path, bytes: &[u8]) -> Result<()> {
    use std::os::unix::fs::PermissionsExt;
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)
            .with_context(|| format!("creating '{}'", parent.display()))?;
    }
    target_root::write_durable(path, bytes, Some(0o600))
        .with_context(|| format!("writing '{}'", path.display()))?;
    let _ = fs::set_permissions(path, fs::Permissions::from_mode(0o600));
    Ok(())
}

/// Overwrite `buf` with zeros using volatile writes + a compiler fence so the
/// compiler cannot dead-store-eliminate the wipe.
pub(crate) fn zeroize_bytes(buf: &mut [u8]) {
    for b in buf.iter_mut() {
        // SAFETY: `b` is a valid, aligned mutable reference to a byte we own.
        unsafe { std::ptr::write_volatile(b, 0) };
    }
    std::sync::atomic::compiler_fence(std::sync::atomic::Ordering::SeqCst);
}

/// Sensitive bytes that are zeroized on drop.
pub(crate) struct SecretBytes(Vec<u8>);

impl SecretBytes {
    pub(crate) fn new(bytes: Vec<u8>) -> Self {
        Self(bytes)
    }
}

impl std::ops::Deref for SecretBytes {
    type Target = [u8];

    fn deref(&self) -> &[u8] {
        &self.0
    }
}

impl Drop for SecretBytes {
    fn drop(&mut self) {
        zeroize_bytes(&mut self.0);
        self.0.clear();
    }
}

/// Ask for a passphrase on the terminal twice, without echo.
pub(crate) fn prompt_twice(first: &str, second: &str) -> Result<SecretBytes> {
    let once = prompt_once(first)?;
    let twice = prompt_once(second)?;
    if *once != *twice {
        anyhow::bail!("the two passphrases differ; run the command again and type the same one twice");
    }
    Ok(once)
}

/// Ask for a passphrase on the terminal once, without echo.
pub(crate) fn prompt_once(prompt: &str) -> Result<SecretBytes> {
    use std::io::Write;
    use std::os::unix::io::AsRawFd;
    let mut tty = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open("/dev/tty")
        .context("no terminal for the passphrase prompt (pipe it on stdin with --stdin)")?;
    write!(tty, "{prompt}").ok();
    tty.flush().ok();
    // SAFETY: termios calls only touch `term` for the open descriptor.
    let mut secret = SecretBytes::new(Vec::new());
    unsafe {
        let fd = tty.as_raw_fd();
        let mut term: libc::termios = std::mem::zeroed();
        if libc::tcgetattr(fd, &mut term) != 0 {
            anyhow::bail!("the terminal refuses no-echo input");
        }
        let saved = term;
        // Ctrl-C as a signal would end recab with the echo still off: the
        // key ends the line instead, and the read below sees it.
        term.c_lflag &= !(libc::ECHO | libc::ECHONL | libc::ISIG);
        term.c_cc[libc::VEOL] = saved.c_cc[libc::VINTR];
        libc::tcsetattr(fd, libc::TCSANOW, &term);
        let mut byte = [0u8; 1];
        let result = (|| -> Result<()> {
            loop {
                use std::io::Read;
                match tty.read(&mut byte) {
                    Ok(0) => break,
                    Ok(_) if byte[0] == b'\n' => break,
                    Ok(_) if byte[0] != 0 && byte[0] == saved.c_cc[libc::VINTR] => {
                        writeln!(tty).ok();
                        anyhow::bail!("cancelled at the passphrase prompt");
                    }
                    Ok(_) => secret.0.push(byte[0]),
                    Err(err) => return Err(err).context("reading the passphrase"),
                }
            }
            Ok(())
        })();
        zeroize_bytes(&mut byte);
        libc::tcsetattr(fd, libc::TCSANOW, &saved);
        result?;
    }
    writeln!(tty).ok();
    while secret.0.last().is_some_and(|b| *b == b'\n' || *b == b'\r') {
        if let Some(last) = secret.0.last_mut() {
            zeroize_bytes(std::slice::from_mut(last));
        }
        secret.0.pop();
    }
    Ok(secret)
}
