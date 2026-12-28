//! `recab passphrase`: change the passphrase (or the recovery key) of an
//! encrypted A/B install's three LUKS containers together.
//!
//! The disk key in slot 2 authorizes every header write, so one command
//! changes root A, root B and `/var` together; killing and re-adding slot 0
//! (or 1) instead of `luksChangeKey` keeps a recovery key typed as "current"
//! from replacing the recovery slot. The new secret is in a spare slot (30 for
//! the passphrase, 31 for the recovery key) while the old slot is replaced, so
//! a person can open the partition with it at every step. A passphrase change
//! that stops half way is finished by running it again with the same new
//! passphrase: partitions that already accept it are skipped. A recovery-key
//! change that stops is run again too; it makes a new key.

use anyhow::{Context, Result};
use std::path::{Path, PathBuf};

use crate::ab::Running;
use crate::error::refuse;
use crate::luks::{zeroize_bytes, SecretBytes};

/// How far above slot 0 or 1 its spare slot is: LUKS2's two highest slots,
/// because cryptsetup gives the lower ones to keys a person adds.
const SPARE: u32 = 30;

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
    // Slots 30 and 31: what a stopped run left in a spare slot.
    let mut current_ok = false;
    for slot in [0, 1, SPARE, 1 + SPARE] {
        current_ok = current_ok
            || crate::luks::test_keyslot(&booted_partition, slot, &current_file.0)
                .map_err(|err| refuse(format!("the booted root cannot be tested: {err:#}")))?;
    }
    drop(current_file);
    drop(current);
    if !current_ok {
        return Err(refuse(
            "The current passphrase or recovery key does not open the booted root.",
        ));
    }

    let slot = if recovery_key { 1 } else { 0 };
    let new: SecretBytes = match new {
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
            let key = SecretBytes::new(
                recpart::passphrase::new_recovery_key()
                    .map_err(|err| refuse(format!("no recovery key can be made: {err:#}")))?,
            );
            let mut shown = recpart::passphrase::show_recovery_key(&key);
            println!(
                "New recovery key (type the letters without the spaces at the boot prompt):\n  {shown}\nWrite it down now and keep it away from the computer. It opens the disk if the passphrase is lost. It is not stored anywhere."
            );
            // SAFETY: wiping the temporary display string before dropping.
            zeroize_bytes(unsafe { shown.as_bytes_mut() });
            key
        }
    };
    let new_file = write_temp(&new)?;
    let mut changed = Vec::new();
    let mut skipped = Vec::new();
    for (name, partition) in &partitions {
        let done = (|| -> Result<bool> {
            let takes_it = crate::luks::test_keyslot(partition, slot, &new_file.0).map_err(|err| {
                refuse(format!("{name} ('{}') cannot be tested: {err:#}", partition.display()))
            })?;
            set_slot(partition, name, slot, &disk_key, &new, takes_it)?;
            Ok(takes_it)
        })();
        match done {
            Ok(true) => skipped.push(name.clone()),
            Ok(false) => changed.push(name.clone()),
            Err(err) => {
                eprintln!(
                    "recab: {}",
                    if recovery_key {
                        "not every partition was changed. Running this command again makes a new recovery key, which replaces the one shown above."
                    } else {
                        "not every partition was changed. Run this command again with the same new passphrase to finish."
                    }
                );
                return Err(err);
            }
        }
    }
    for name in &changed {
        println!("{name} takes the new {} now.", if recovery_key { "recovery key" } else { "passphrase" });
    }
    for name in &skipped {
        println!("{name} already took it; left as it is.");
    }
    if changed.is_empty() {
        println!("Nothing changed: every partition already takes it.");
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

/// Put the new secret in `slot`, unless it is there already (`takes_it`),
/// authorized by the disk key. While an old secret in `slot` is replaced, the
/// new one is in the spare slot, so a person can open the partition with the
/// old or the new one at every step. Removes what is in the spare slot after.
fn set_slot(partition: &Path, name: &str, slot: u32, disk_key: &Path, new: &[u8], takes_it: bool) -> Result<()> {
    let spare = slot + SPARE;
    let used = used_slots(partition)?;
    let spare_used = used.contains(&spare.to_string());
    if takes_it && !spare_used {
        return Ok(());
    }
    // Header writes need the partition writable; the initramfs leaves the
    // booted root's partition writable, but an older one may not have.
    let was_ro = put_writable(partition)?;
    let result = (|| -> Result<()> {
        if !takes_it && used.contains(&slot.to_string()) {
            // What an earlier run left there; `slot` still opens.
            if spare_used {
                kill_slot(partition, name, spare, disk_key)?;
            }
            add_slot(partition, name, spare, disk_key, new)?;
            kill_slot(partition, name, slot, disk_key)?;
            add_slot(partition, name, slot, disk_key, new)?;
            return kill_slot(partition, name, spare, disk_key);
        }
        if !takes_it {
            add_slot(partition, name, slot, disk_key, new)?;
        }
        if spare_used {
            kill_slot(partition, name, spare, disk_key)?;
        }
        Ok(())
    })();
    if was_ro {
        let _ = put_read_only(partition);
    }
    result.with_context(|| format!("changing {name}'s passphrase"))
}

/// The keyslots of `partition` that hold a key.
fn used_slots(partition: &Path) -> Result<Vec<String>> {
    let output = std::process::Command::new("cryptsetup")
        .args(["luksDump", "--dump-json-metadata"])
        .arg(partition)
        .output()
        .context("running cryptsetup luksDump")?;
    if !output.status.success() {
        anyhow::bail!(
            "cryptsetup luksDump of '{}' failed: {}",
            partition.display(),
            String::from_utf8_lossy(&output.stderr).trim()
        );
    }
    let dump: serde_json::Value = serde_json::from_slice(&output.stdout)
        .with_context(|| format!("reading the keyslots of '{}'", partition.display()))?;
    let slots = dump["keyslots"]
        .as_object()
        .with_context(|| format!("'{}' lists no keyslots", partition.display()))?;
    Ok(slots.keys().cloned().collect())
}

fn kill_slot(partition: &Path, name: &str, slot: u32, disk_key: &Path) -> Result<()> {
    target_root::run(
        std::process::Command::new("cryptsetup")
            .args(["luksKillSlot", "--key-file"])
            .arg(disk_key)
            .arg(partition)
            .arg(slot.to_string()),
    )
    .with_context(|| format!("removing {name}'s slot {slot}"))?;
    Ok(())
}

fn add_slot(partition: &Path, name: &str, slot: u32, disk_key: &Path, new: &[u8]) -> Result<()> {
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
    let mut child = command.spawn().with_context(|| format!("adding {name}'s slot {slot}"))?;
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
fn read_secrets(from_stdin: bool, recovery_key: bool) -> Result<(SecretBytes, Option<SecretBytes>)> {
    if from_stdin {
        use std::io::Read;
        let mut text = Vec::new();
        let read_res = std::io::stdin()
            .read_to_end(&mut text)
            .context("reading the passphrases from stdin");
        if let Err(err) = read_res {
            zeroize_bytes(&mut text);
            return Err(err);
        }
        let mut lines = text.split(|b| *b == b'\n').map(|l| {
            let mut l = l.to_vec();
            while l.last() == Some(&b'\r') {
                l.pop();
            }
            SecretBytes::new(l)
        });
        let current = lines.next().unwrap_or_else(|| SecretBytes::new(Vec::new()));
        if recovery_key {
            zeroize_bytes(&mut text);
            return Ok((current, None));
        }
        let second = lines.next().unwrap_or_else(|| SecretBytes::new(Vec::new()));
        let third = lines.next().unwrap_or_else(|| SecretBytes::new(Vec::new()));
        zeroize_bytes(&mut text);
        if *second != *third {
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

/// A 0600 temp file holding a secret for cryptsetup's `--key-file`; wiped
/// with zeros and removed when dropped.
struct TempSecret(PathBuf);

impl Drop for TempSecret {
    fn drop(&mut self) {
        use std::io::Write;
        use std::os::unix::fs::OpenOptionsExt;
        if let Ok(mut file) = std::fs::OpenOptions::new()
            .write(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(&self.0)
        {
            if let Ok(meta) = file.metadata() {
                if meta.is_file() && meta.len() > 0 {
                    let zeros = [0u8; 4096];
                    let mut rem = meta.len();
                    while rem > 0 {
                        let chunk = (rem as usize).min(zeros.len());
                        if file.write_all(&zeros[..chunk]).is_err() {
                            break;
                        }
                        rem -= chunk as u64;
                    }
                    let _ = file.sync_all();
                }
            }
        }
        let _ = std::fs::remove_file(&self.0);
    }
}

fn write_temp(secret: &[u8]) -> Result<TempSecret> {
    let file = TempSecret(PathBuf::from(format!("/run/recab/passphrase-{}", std::process::id())));
    crate::luks::write_key(&file.0, secret)?;
    Ok(file)
}
