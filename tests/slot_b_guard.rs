//! The root B guard of `recab init --mode ab`
//! (docs/production-readiness-designs/16-installer-flow-safety.md,
//! "Verification", "Root B guard"), with the real recab binary on loop disks.
//! Needs root (losetup, sfdisk, mkfs, mount); run as root with
//! `cargo test -p recab --test slot_b_guard -- --include-ignored`. As any
//! other user it fails, saying it did not run.
//!
//! Disk one is laid out by recpart's own plan and apply (A/B, roots of 2 GiB,
//! the state partition fixed, the rest free); three partitions are then
//! appended to it. Disk two holds one partition. Root B candidates, each
//! given to the real `recab init --mode ab` next to recpart's root A:
//!
//! 1. an ntfs filesystem (Linux type, root A's size): refused for what it holds
//!    (skipped, and said, when the host has no mkfs.ntfs);
//! 2. an ext4 holding a file (Linux type, root A's size): refused for what it holds;
//! 3. an empty ext4 on disk two (Linux type, root A's size): refused, not on root A's disk;
//! 4. an empty ext4 of half root A's size on disk one: refused for its size;
//! 5. the empty ext4 recpart made as root B: accepted.
//!
//! Every refused candidate is byte-identical afterwards (SHA-256 of the whole
//! partition before and after). Then `--slot-b-erase` on candidate 2: a
//! PARTUUID that is not the candidate's is refused; the exact one gets past
//! the root B check.
//!
//! "Accepted" here means the run gets past the root B check and stops at the
//! next check, which needs what this fixture does not have: the loader
//! precheck refuses because root A ships no systemd-boot
//! (`usr/lib/systemd/boot/efi`). That refusal comes before anything is
//! written, so the candidate is unchanged even then. A full init is not run on
//! purpose: it would copy a real system and write this host's own EFI
//! variables (the firmware entry, `LoaderEntryDefault`).
//!
//! The fixture is the smallest root `recab init` reaches the root B check
//! with: recpart's ESP (vfat, ESP type) at `boot/`, its state partition
//! (ext4) at `var/`, an `etc/os-release` (the entries' ID), any file as the
//! kernel, and an initramfs that passes recinit's installed-initramfs check:
//! a gzip newc archive whose executable `init` carries the boot protocol
//! marker and one kernel release line.
//!
//! Fail-before: point `SLOT_B_GUARD_RECAB` at a recab without the root B check
//! (the 1.0 one). It formats candidate 1 (or 2) as root B and copies into it,
//! so the checksum comparison fails. That run does write this host's EFI
//! variables; run it in a VM.

use sha2::{Digest, Sha256};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::Command;

/// The partition type every root candidate has.
const LINUX_TYPE: &str = recpart::policy::LINUX_TYPE;
/// Root A's (and B's) size; candidate 4 is half of it.
const ROOT_MB: u32 = 2048;
/// The state partition's size (recpart's minimum), so the rest of disk one stays free.
const STATE_MB: u32 = 4096;
/// The loader precheck's refusal: the first check after the root B check.
const PAST_THE_CHECK: &str = "must hold systemd-boot for exactly one architecture";
/// The start of every root B refusal (`recpart::slot::refusal_text`).
const NOT_ROOT_B: &str = "is not root B of this install";

fn run(program: &str, args: &[&str]) -> String {
    let output = Command::new(program)
        .args(args)
        .output()
        .unwrap_or_else(|e| panic!("{program}: {e}"));
    assert!(
        output.status.success(),
        "{program} {args:?} failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout).into_owned()
}

/// Whether `program` is on PATH.
fn have(program: &str) -> bool {
    Command::new("sh")
        .args(["-c", &format!("command -v {program} >/dev/null 2>&1")])
        .status()
        .is_ok_and(|s| s.success())
}

/// The recab under test: this package's binary, or `SLOT_B_GUARD_RECAB`.
fn recab_bin() -> String {
    std::env::var("SLOT_B_GUARD_RECAB").unwrap_or_else(|_| env!("CARGO_BIN_EXE_recab").to_string())
}

/// `recab init --mode ab` with root B `slot_b`: its exit code and what it printed.
fn init(fixture: &Fixture, slot_b: &str, extra: &[&str]) -> (i32, String) {
    let mut args = vec![
        "init".to_string(),
        "--root".into(),
        fixture.root.display().to_string(),
        "--mode".into(),
        "ab".into(),
        "--slot-a".into(),
        fixture.slot_a.clone(),
        "--slot-b".into(),
        slot_b.to_string(),
        "--kernel".into(),
        fixture.kernel.display().to_string(),
        "--initrd".into(),
        fixture.initrd.display().to_string(),
    ];
    args.extend(extra.iter().map(|s| s.to_string()));
    let output = Command::new(recab_bin())
        .args(&args)
        .output()
        .unwrap_or_else(|e| panic!("{}: {e}", recab_bin()));
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    (output.status.code().unwrap_or(-1), text)
}

/// SHA-256 of a whole block device.
fn checksum(device: &str) -> String {
    let mut file = std::fs::File::open(device).unwrap_or_else(|e| panic!("opening {device}: {e}"));
    let mut hash = Sha256::new();
    let mut buffer = vec![0u8; 1 << 20];
    loop {
        let n = file.read(&mut buffer).unwrap_or_else(|e| panic!("reading {device}: {e}"));
        if n == 0 {
            break;
        }
        hash.update(&buffer[..n]);
    }
    format!("{:x}", hash.finalize())
}

/// The PARTUUID of a partition, as blkid reads it from the device.
fn partuuid(device: &str) -> String {
    run("blkid", &["-p", "-s", "PART_ENTRY_UUID", "-o", "value", device])
        .trim()
        .to_ascii_lowercase()
}

/// Tell the kernel about a loop disk's partition table and wait for udev.
fn reread(disk: &str) {
    run("partx", &["-u", disk]);
    if have("udevadm") {
        let _ = Command::new("udevadm").arg("settle").status();
    }
}

/// A partition-scanned loop device over a sparse image, detached (and
/// unmounted under `mount_root`) when dropped.
struct LoopDisk {
    device: String,
    mount_root: PathBuf,
    _dir: tempfile::TempDir,
}

impl LoopDisk {
    fn new(size: &str) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let image = dir.path().join("disk.img");
        run("truncate", &["-s", size, image.to_str().unwrap()]);
        let device = run("losetup", &["-P", "-f", "--show", image.to_str().unwrap()])
            .trim()
            .to_string();
        let mount_root = dir.path().join("mnt");
        Self {
            device,
            mount_root,
            _dir: dir,
        }
    }

    fn partition(&self, index: u32) -> String {
        recpart::plan::partition_device(Path::new(&self.device), index)
    }
}

fn report(what: &str, status: std::io::Result<std::process::ExitStatus>) {
    match status {
        Ok(status) if status.success() => {}
        Ok(status) => eprintln!("cleanup: {what} failed ({status})"),
        Err(err) => eprintln!("cleanup: {what} did not run: {err}"),
    }
}

impl Drop for LoopDisk {
    fn drop(&mut self) {
        // The test may have unmounted it already; what does not clean up is said.
        let mounted = target_root::mount_table()
            .map(|table| table.iter().any(|m| m.mount_point.starts_with(&self.mount_root)));
        if mounted.unwrap_or(true) {
            report("umount -R", Command::new("umount").arg("-R").arg(&self.mount_root).status());
        }
        report("losetup -d", Command::new("losetup").args(["-d", &self.device]).status());
    }
}

/// What every `recab init` of the test gets: the root with its ESP and
/// `/var` mounted, root A, the kernel and the initramfs.
struct Fixture {
    root: PathBuf,
    slot_a: String,
    kernel: PathBuf,
    initrd: PathBuf,
}

/// One newc entry: header, name (NUL-terminated, padded) and data (padded).
fn newc_entry(archive: &mut Vec<u8>, ino: u32, mode: u32, name: &str, data: &[u8]) {
    let name_size = name.len() + 1;
    let fields = [
        ino,
        mode,
        0,
        0,
        1,
        0,
        data.len() as u32,
        0,
        0,
        0,
        0,
        name_size as u32,
        0,
    ];
    archive.extend_from_slice(b"070701");
    for field in fields {
        archive.extend_from_slice(format!("{field:08X}").as_bytes());
    }
    archive.extend_from_slice(name.as_bytes());
    archive.push(0);
    archive.resize(archive.len() + (4 - (110 + name_size) % 4) % 4, 0);
    archive.extend_from_slice(data);
    archive.resize(archive.len() + (4 - data.len() % 4) % 4, 0);
}

/// The smallest initramfs recinit's installed-initramfs check accepts: an
/// executable `init` with the boot protocol marker and one kernel release line.
fn write_initramfs(path: &Path) {
    let init = format!(
        "#!/bin/sh\n{}\n# recab-kernel-release=6.1.0-slot-b-guard\nexit 1\n",
        recinit::installed::IMMUTABLE_INIT_MARKER
    );
    let mut archive = Vec::new();
    newc_entry(&mut archive, 1, 0o100755, "init", init.as_bytes());
    newc_entry(&mut archive, 2, 0, "TRAILER!!!", &[]);
    let cpio = path.with_extension("cpio");
    std::fs::write(&cpio, &archive).unwrap();
    let gz = Command::new("gzip")
        .args(["-n", "-c"])
        .arg(&cpio)
        .output()
        .unwrap_or_else(|e| panic!("gzip: {e}"));
    assert!(gz.status.success(), "gzip failed: {}", String::from_utf8_lossy(&gz.stderr));
    std::fs::write(path, gz.stdout).unwrap();
    std::fs::remove_file(&cpio).unwrap();
}

/// A refused candidate: exit 21, the root B refusal naming it and `reason`,
/// and the partition byte-identical afterwards.
fn expect_refused(fixture: &Fixture, what: &str, device: &str, reason: &str, extra: &[&str]) {
    let before = checksum(device);
    let (code, out) = init(fixture, device, extra);
    assert!(
        code == 21 && out.contains(NOT_ROOT_B) && out.contains(device) && out.contains(reason),
        "{what}: recab init with root B {device} must refuse with exit 21, '{NOT_ROOT_B}' and '{reason}'; it exited {code}:\n{out}"
    );
    assert!(
        !out.contains(PAST_THE_CHECK),
        "{what}: recab init went past the root B check:\n{out}"
    );
    assert_eq!(
        checksum(device),
        before,
        "{what}: the refused recab init changed {device}"
    );
}

/// An accepted candidate: the run gets past the root B check (and stops at
/// the loader precheck, before writing), the partition unchanged.
fn expect_past_check(fixture: &Fixture, what: &str, device: &str, extra: &[&str]) {
    let before = checksum(device);
    let (code, out) = init(fixture, device, extra);
    assert!(
        code == 21 && out.contains(PAST_THE_CHECK) && !out.contains(NOT_ROOT_B),
        "{what}: recab init with root B {device} must pass the root B check and stop at the loader precheck ('{PAST_THE_CHECK}'); it exited {code}:\n{out}"
    );
    assert_eq!(
        checksum(device),
        before,
        "{what}: recab init changed {device} although it stopped before writing"
    );
}

#[test]
#[ignore = "needs root: creates loop devices, partitions, formats and mounts them"]
fn root_b_guard_refuses_wrong_partitions_and_keeps_their_data() {
    // A run that checked nothing must not report a pass.
    assert!(
        target_root::is_root(),
        "slot_b_guard did not run: it needs root (losetup, sfdisk, mkfs, mount, and recab init itself); run it as root with --include-ignored"
    );
    for tool in ["losetup", "sfdisk", "partx", "blkid", "mkfs.ext4", "mkfs.vfat", "gzip", "truncate"] {
        assert!(have(tool), "slot_b_guard needs {tool} on PATH");
    }
    let disk = LoopDisk::new("32G");
    let other = LoopDisk::new("8G");

    // Disk one: recpart's A/B layout, with free space left after it.
    let inventory = recpart::inspect::inspect_disk(Path::new(&disk.device)).expect("recpart inspect");
    let plan = recpart::plan::build_plan(
        &inventory,
        recpart::InstallMode::Ab,
        recpart::LayoutRequest {
            efi_size_mb: None,
            root_size_mb: None,
            root_a_size_mb: Some(ROOT_MB),
            root_b_size_mb: None,
            state_size_mb: Some(STATE_MB),
        },
        &recpart::cli::EncryptArgs {
            encrypt: false,
            passphrase_file: None,
            short_passphrase: false,
        },
    )
    .expect("recpart plan");
    let applied = recpart::exec::execute_plan(
        &plan,
        &recpart::ApplyOptions {
            dry_run: false,
            skip_disk_checks: false,
            confirm_token: Some(recpart::types::CONFIRM_TOKEN.to_string()),
            mount_root: disk.mount_root.clone(),
            json: false,
        },
        &recpart::cli::EncryptArgs {
            encrypt: false,
            passphrase_file: None,
            short_passphrase: false,
        },
    )
    .expect("recpart apply");
    let slots = &applied.handoff.mode_context;
    let slot_a = slots.slot_a_device.clone().expect("recpart reported no root A");
    let slot_b = slots.slot_b_device.clone().expect("recpart reported no root B");
    let mut mounts: Vec<(String, String)> = applied
        .handoff
        .mount_map
        .iter()
        .map(|m| (m.path.clone(), m.device.clone()))
        .collect();
    mounts.sort_by_key(|(path, _)| path.len());

    // Three more partitions on disk one, with everything unmounted while the
    // table changes: root A's size twice, then half of it.
    run("umount", &["-R", disk.mount_root.to_str().unwrap()]);
    let script = format!(
        "size={ROOT_MB}MiB, type={LINUX_TYPE}\nsize={ROOT_MB}MiB, type={LINUX_TYPE}\nsize={}MiB, type={LINUX_TYPE}\n",
        ROOT_MB / 2
    );
    let mut sfdisk = Command::new("sfdisk")
        .args(["-q", "--append", "--no-reread", &disk.device])
        .stdin(std::process::Stdio::piped())
        .spawn()
        .expect("sfdisk");
    std::io::Write::write_all(sfdisk.stdin.as_mut().unwrap(), script.as_bytes()).unwrap();
    assert!(sfdisk.wait().unwrap().success(), "sfdisk --append on {} failed", disk.device);
    reread(&disk.device);
    let first_new = plan.partitions.len() as u32 + 1;
    let ntfs = disk.partition(first_new);
    let populated = disk.partition(first_new + 1);
    let smaller = disk.partition(first_new + 2);
    for device in [&ntfs, &populated, &smaller] {
        assert!(Path::new(device).exists(), "{device} did not appear after sfdisk --append");
    }

    // Disk two: one partition of root A's size, empty ext4.
    let mut sfdisk = Command::new("sfdisk")
        .args(["-q", &other.device])
        .stdin(std::process::Stdio::piped())
        .spawn()
        .expect("sfdisk");
    std::io::Write::write_all(
        sfdisk.stdin.as_mut().unwrap(),
        format!("label: gpt\nsize={ROOT_MB}MiB, type={LINUX_TYPE}\n").as_bytes(),
    )
    .unwrap();
    assert!(sfdisk.wait().unwrap().success(), "sfdisk on {} failed", other.device);
    reread(&other.device);
    let elsewhere = other.partition(1);

    // The candidates' contents.
    let ntfs_tool = have("mkfs.ntfs");
    if ntfs_tool {
        run("mkfs.ntfs", &["-Q", "-F", "-L", "windows", &ntfs]);
    } else {
        eprintln!(
            "slot_b_guard: this host has no mkfs.ntfs (ntfs-3g), so the ntfs candidate is skipped; the other refusals still run"
        );
    }
    run("mkfs.ext4", &["-F", "-q", "-L", "old-linux", &populated]);
    let scratch = disk.mount_root.with_file_name("populated");
    std::fs::create_dir_all(&scratch).unwrap();
    run("mount", &[&populated, scratch.to_str().unwrap()]);
    std::fs::write(scratch.join("kept-by-slot-b-guard.txt"), "this file must survive recab init\n").unwrap();
    run("umount", &[scratch.to_str().unwrap()]);
    run("mkfs.ext4", &["-F", "-q", &smaller]);
    run("mkfs.ext4", &["-F", "-q", &elsewhere]);

    // The fixture: root A, its ESP and /var mounted again as recpart mounted them.
    for (path, device) in &mounts {
        std::fs::create_dir_all(path).unwrap();
        run("mount", &[device, path]);
    }
    let root = disk.mount_root.clone();
    std::fs::create_dir_all(root.join("etc")).unwrap();
    std::fs::write(root.join("etc/os-release"), "ID=slotbguard\nNAME=\"Slot B Guard\"\n").unwrap();
    let files = disk.mount_root.with_file_name("boot-files");
    std::fs::create_dir_all(&files).unwrap();
    let kernel = files.join("vmlinuz");
    std::fs::write(&kernel, b"not a kernel: recab init stops before it reads it\n").unwrap();
    let initrd = files.join("initramfs-installed.img");
    write_initramfs(&initrd);
    assert!(
        recinit::installed::check_immutable_initramfs(&initrd).is_ok(),
        "the fixture's initramfs does not pass recinit's installed-initramfs check"
    );
    let fixture = Fixture {
        root,
        slot_a,
        kernel,
        initrd,
    };

    // Four refusals (three without mkfs.ntfs), data unchanged.
    if ntfs_tool {
        expect_refused(&fixture, "an ntfs partition", &ntfs, "ntfs", &[]);
    }
    expect_refused(&fixture, "a populated ext4", &populated, "its ext4 filesystem holds files", &[]);
    expect_refused(
        &fixture,
        "a partition on the other disk",
        &elsewhere,
        &format!("root A is on {}", disk.device),
        &[],
    );
    expect_refused(
        &fixture,
        "a smaller partition",
        &smaller,
        "the two roots are the same size",
        &[],
    );

    // One success: the empty ext4 recpart made.
    expect_past_check(&fixture, "the empty ext4 recpart made", &slot_b, &[]);

    // --slot-b-erase: refused unless it names the candidate's exact PARTUUID.
    let exact = partuuid(&populated);
    let wrong = partuuid(&smaller);
    assert!(!exact.is_empty() && exact != wrong, "blkid gave no distinct PARTUUIDs ({exact}, {wrong})");
    let before = checksum(&populated);
    let (code, out) = init(&fixture, &populated, &[recpart::slot::ERASE_FLAG, &wrong]);
    assert!(
        code == 21 && out.contains("does not name root B") && out.contains(&exact),
        "{} {wrong} (another partition's PARTUUID) must be refused naming {exact}; it exited {code}:\n{out}",
        recpart::slot::ERASE_FLAG
    );
    assert_eq!(checksum(&populated), before, "the refused --slot-b-erase changed {populated}");
    expect_past_check(
        &fixture,
        "the populated ext4 with --slot-b-erase and its exact PARTUUID",
        &populated,
        &[recpart::slot::ERASE_FLAG, &exact],
    );
}
