//! `recab passphrase`: change the passphrase (or the recovery key) of an
//! encrypted A/B install's three LUKS containers together.
//!
//! The disk key in slot 2 authorizes every header write, so one command
//! changes root A, root B and `/var` together; killing and re-adding slot 0
//! (or 1) instead of `luksChangeKey` keeps a recovery key typed as "current"
//! from replacing the recovery slot. A run that stops half way is finished by
//! running it again with the same new passphrase: partitions that already
//! accept it are skipped.

use anyhow::{Context, Result};
use std::path::{Path, PathBuf};

use crate::ab::Running;
use crate::error::refuse;

/// Change the passphrase both roots and `/var` take.
pub fn passphrase(recovery_key: bool, from_stdin: bool, short: bool) -> Result<()> {
    crate::target::require_root("passphrase")?;
    let running = Running::read()?;
    let _lock = running.target.lock()?;
    let record = crate::installation::Installation::require(&running.target)?;
    let booted_partition = crate::other::device(record.uuid(running.booted))?;
    if !crate::luks::is_luks(&booted_partition)? {
        return Err(refuse(
            "This installation is not encrypted; there is no passphrase to change.",
        ));
    }
    let disk_key = PathBuf::from("/").join(crate::luks::DISK_KEY_REL);
    if !disk_key.is_file() {
        return Err(refuse(format!(
            "this root holds no disk key ('{}'); an encrypted install keeps one there",
            disk_key.display()
        )));
    }
    let partitions = partitions(&running)?;

    // The person proves they know a secret: the current passphrase or the
    // recovery key opens slot 0 or 1 of the booted root.
    let (current, new) = read_secrets(from_stdin, recovery_key)?;
    check_not_empty(&current)?;
    let current_file = write_temp(&current)?;
    let current_ok = crate::luks::test_keyslot(&booted_partition, 0, &current_file)
        .map_err(|err| refuse(format!("the booted root cannot be tested: {err:#}")))?
        || crate::luks::test_keyslot(&booted_partition, 1, &current_file)
            .map_err(|err| refuse(format!("the booted root cannot be tested: {err:#}")))?;
    remove_temp(&current_file);
    if !current_ok {
        return Err(refuse(
            "The current passphrase or recovery key does not open the booted root.",
        ));
    }

    let slot = if recovery_key { 1 } else { 0 };
    let new: Vec<u8> = match new {
        Some(new) => {
            check_not_empty(&new)?;
            if let Some(why) = recpart::passphrase::untypeable(&new) {
                return Err(refuse(format!(
                    "{why}; it could not be typed at the boot prompt. Use letters, digits, spaces and signs."
                )));
            }
            if new.len() < recpart::passphrase::MIN_PASSPHRASE_LEN && !short {
                return Err(refuse(format!(
                    "Use at least {} characters; a sentence of four or five words is easier to type at boot. To use a shorter one anyway, add --short-passphrase.",
                    recpart::passphrase::MIN_PASSPHRASE_LEN
                )));
            }
            new
        }
        None => {
            let key = recpart::passphrase::new_recovery_key()
                .map_err(|err| refuse(format!("no recovery key can be made: {err:#}")))?;
            println!(
                "New recovery key (type the letters without the spaces at the boot prompt):\n  {}\nWrite it down now and keep it away from the computer. It opens the disk if the passphrase is lost. It is not stored anywhere.",
                recpart::passphrase::show_recovery_key(&key)
            );
            key
        }
    };
    let new_file = write_temp(&new)?;
    let mut changed = Vec::new();
    let mut skipped = Vec::new();
    for (name, partition) in &partitions {
        if crate::luks::test_keyslot(partition, slot, &new_file).map_err(|err| {
            refuse(format!("{name} ('{}') cannot be tested: {err:#}", partition.display()))
        })? {
            skipped.push(name.clone());
            continue;
        }
        set_slot(partition, name, slot, &disk_key, &new)?;
        changed.push(name.clone());
    }
    remove_temp(&new_file);
    for name in &changed {
        println!("{name} takes the new {} now.", if recovery_key { "recovery key" } else { "passphrase" });
    }
    for name in &skipped {
        println!("{name} already took it; left as it is.");
    }
    if changed.is_empty() {
        println!("Nothing changed: every partition already takes it.");
    } else {
        println!("Run this command again with the same {} to finish any partition it missed.", if recovery_key { "recovery key" } else { "passphrase" });
    }
    Ok(())
}

/// The three partitions, with names: root A, root B and `/var`.
fn partitions(running: &Running) -> Result<Vec<(String, PathBuf)>> {
    let record = crate::installation::Installation::require(&running.target)?;
    let state = crate::immutable::state_partition(&running.target)?;
    Ok(vec![
        ("root A".to_string(), crate::other::device(record.uuid(crate::Slot::A))?),
        ("root B".to_string(), crate::other::device(record.uuid(crate::Slot::B))?),
        ("/var".to_string(), crate::other::device(&state)?),
    ])
}

/// Kill `slot` and add the new secret there, authorized by the disk key. The
/// other slots still open the partition in between, so no step locks anyone
/// out; rerunning finishes a stopped run.
fn set_slot(partition: &Path, name: &str, slot: u32, disk_key: &Path, new: &[u8]) -> Result<()> {
    // Header writes need the partition writable; the initramfs leaves the
    // booted root's partition writable, but an older one may not have.
    let was_ro = put_writable(partition)?;
    let result = (|| -> Result<()> {
        target_root::run(
            std::process::Command::new("cryptsetup")
                .args(["luksKillSlot", "--key-file"])
                .arg(disk_key)
                .arg(partition)
                .arg(slot.to_string()),
        )
        .with_context(|| format!("removing {name}'s old slot {slot}"))?;
        let mut command = std::process::Command::new("cryptsetup");
        command
            .args([
                "luksAddKey",
                "--key-file",
                &disk_key.to_string_lossy(),
                "--key-slot",
                "2",
                "--new-key-slot",
                &slot.to_string(),
                "--pbkdf",
                "argon2id",
                &partition.to_string_lossy(),
                "-",
            ])
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped());
        use std::io::Write;
        let mut child = command.spawn().with_context(|| format!("adding {name}'s new slot {slot}"))?;
        child
            .stdin
            .take()
            .context("cryptsetup takes the new passphrase on stdin")?
            .write_all(new)
            .context("passing the new passphrase to cryptsetup")?;
        let output = child.wait_with_output().context("waiting for cryptsetup luksAddKey")?;
        if !output.status.success() {
            anyhow::bail!(
                "cryptsetup luksAddKey on {name} failed: {}",
                String::from_utf8_lossy(&output.stderr).trim()
            );
        }
        Ok(())
    })();
    if was_ro {
        let _ = put_read_only(partition);
    }
    result.with_context(|| format!("changing {name}'s passphrase"))
}

/// Make `partition` writable for the header write; whether it was read-only.
fn put_writable(partition: &Path) -> Result<bool> {
    let ro = std::process::Command::new("blockdev")
        .args(["--getro", &partition.to_string_lossy()])
        .output()
        .context("running blockdev --getro")
        .map(|o| String::from_utf8_lossy(&o.stdout).trim() == "1")
        .unwrap_or(false);
    if ro {
        crate::other::unlock(partition)?;
    }
    Ok(ro)
}

fn put_read_only(partition: &Path) -> Result<()> {
    use std::os::fd::AsRawFd;
    let file = std::fs::File::open(partition)
        .with_context(|| format!("opening '{}'", partition.display()))?;
    let value: libc::c_int = 1;
    // SAFETY: BLKROSET reads one int from a pointer valid for the call.
    const BLKROSET: libc::Ioctl = 0x125d;
    if unsafe { libc::ioctl(file.as_raw_fd(), BLKROSET, &value) } < 0 {
        return Err(std::io::Error::last_os_error())
            .with_context(|| format!("making '{}' read-only again", partition.display()));
    }
    Ok(())
}

/// Read the secrets: piped on stdin with `--stdin` (the current passphrase on
/// the first line, the new one on the second and third, twice the same; the
/// recovery-key change pipes only the current one), else asked on the
/// terminal without echo. Returns the current secret and the new passphrase
/// (`None`: make a recovery key).
fn read_secrets(from_stdin: bool, recovery_key: bool) -> Result<(Vec<u8>, Option<Vec<u8>>)> {
    if from_stdin {
        use std::io::Read;
        let mut text = Vec::new();
        std::io::stdin()
            .read_to_end(&mut text)
            .context("reading the passphrases from stdin")?;
        let mut lines = text.split(|b| *b == b'\n').map(|l| {
            let mut l = l.to_vec();
            while l.last() == Some(&b'\r') {
                l.pop();
            }
            l
        });
        let current = lines.next().unwrap_or_default();
        if recovery_key {
            return Ok((current, None));
        }
        let (second, third) = (lines.next().unwrap_or_default(), lines.next().unwrap_or_default());
        if second != third {
            anyhow::bail!("the two new passphrases on stdin differ; pass the same one twice");
        }
        return Ok((current, Some(second)));
    }
    let current = crate::luks::prompt_once("Current passphrase or recovery key: ")?;
    if recovery_key {
        return Ok((current, None));
    }
    let new = crate::luks::prompt_twice("New passphrase: ", "Type it again: ")?;
    Ok((current, Some(new)))
}

fn check_not_empty(secret: &[u8]) -> Result<()> {
    if secret.is_empty() {
        return Err(refuse(
            "the passphrase is not empty: cryptsetup cannot unlock with an empty one at the boot prompt.",
        ));
    }
    Ok(())
}

/// A 0600 temp file holding a secret for cryptsetup's `--key-file`.
fn write_temp(secret: &[u8]) -> Result<PathBuf> {
    let path = PathBuf::from(format!("/run/recab/passphrase-{}", std::process::id()));
    crate::luks::write_key(&path, secret)?;
    Ok(path)
}

fn remove_temp(path: &Path) {
    let _ = std::fs::remove_file(path);
}
