//! An A/B installation: its record (which partition is root A and which is
//! root B), setting it up (`init`: root A as installed, root B a copy of it,
//! the boot entries, A the default) and checking it (`verify-installation`).

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::fs;
use std::os::unix::fs::{FileTypeExt, MetadataExt};
use std::path::Path;
use std::process::Command;

use crate::boot::Esp;
use crate::error::{classified, refuse, ErrorClass};
use crate::filesystem::Root;
use crate::inventory::Inventory;
use crate::other::Mounted;
use crate::sync::Synchronization;
use crate::target::{partuuid, require_root, Target};
use crate::Slot;
use crate::{init, InitRequest};

/// The record's file, in recab's directory on the shared `/var`.
const RECORD: &str = "installation.json";

/// recab's installation record, as an absolute path on an installed system.
pub fn installation_file() -> String {
    format!("{}/lib/recab/{RECORD}", recpart::policy::STATE_MOUNT)
}

/// Which partition is which root: the only state recab keeps.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct Installation {
    pub version: u32,
    /// The PARTUUIDs of root A and root B.
    pub roots: [String; 2],
}

impl Installation {
    pub fn read(target: &Target) -> Result<Option<Self>> {
        let Some(text) = target_root::read_optional(&target.state_dir.join(RECORD))? else {
            return Ok(None);
        };
        let mut record: Self = serde_json::from_str(&text)
            .with_context(|| format!("reading '{}'", target.state_dir.join(RECORD).display()))?;
        for root in &mut record.roots {
            *root = root.to_ascii_lowercase();
        }
        Ok(Some(record))
    }

    /// The record, which every A/B command needs.
    pub fn require(target: &Target) -> Result<Self> {
        Self::read(target)?.ok_or_else(|| {
            refuse(format!(
                "'{}' is missing: this is not an A/B installation. recab is in every system's base, \
                 but its commands work only on A/B installations; on a mutable installation, update \
                 with 'recupdate apply'",
                target.state_dir.join(RECORD).display()
            ))
        })
    }

    fn save(&self, target: &Target) -> Result<()> {
        target_root::write_durable(
            &target.state_dir.join(RECORD),
            &serde_json::to_vec_pretty(self)?,
            Some(0o644),
        )?;
        Ok(())
    }

    pub fn uuid(&self, slot: Slot) -> &str {
        &self.roots[slot as usize]
    }

    /// The root whose partition is `uuid`.
    pub fn slot_of(&self, uuid: &str) -> Result<Slot> {
        Slot::ALL
            .into_iter()
            .find(|slot| self.uuid(*slot).eq_ignore_ascii_case(uuid))
            .ok_or_else(|| {
                refuse(format!(
                    "the booted root (PARTUUID {uuid}) is neither root A nor root B of this installation"
                ))
            })
    }
}

/// Copy the shared homes onto `/var` once, before either root can boot.
/// Publishing a complete copy by rename keeps a power loss from leaving
/// half a home.
fn homes(target: &Target) -> Result<()> {
    let source = Root::open(&target.root)?;
    let state = Root::open(&target.root.join("var"))?;
    for (from, to) in [("root", "roothome"), ("home", "home")] {
        let meta = source
            .metadata(Path::new(from))?
            .context("installed home path is missing")?;
        if meta.file_type().is_symlink() && from == "home" {
            continue;
        }
        if !meta.is_dir() {
            return Err(refuse(
                "an installed home must be a directory or a shared home link",
            ));
        }
        if let Some(m) = state.metadata(Path::new(to))? {
            if !m.is_dir() {
                return Err(refuse("a shared home destination is not a real directory"));
            }
            if !source.names(Path::new(from))?.is_empty() && to == "home" {
                return Err(refuse(
                    "a populated /home must use /var/home before initialization",
                ));
            }
            continue;
        }
        let input = source.entry(Path::new(from), false)?;
        let scratch = state.entry(Path::new(&format!(".recab-install-{to}")), false)?;
        scratch.remove()?;
        target_root::run(
            Command::new("cp")
                .arg("-a")
                .arg(input.child_path())
                .arg(scratch.child_path()),
        )?;
        crate::filesystem::flush(&state)?;
        fs::rename(scratch.path(), state.entry(Path::new(to), false)?.path())?;
        crate::filesystem::flush(&state)?;
    }
    Ok(())
}

/// Set up an A/B installation: root A is the system mounted at
/// `request.root`, root B (partition `b`) becomes a copy of it.
pub(crate) fn run(
    target: Target,
    request: &InitRequest,
    a: &Path,
    b: &Path,
    slot_b_erase: Option<&str>,
) -> Result<()> {
    let roots = [partuuid(a)?, partuuid(b)?];
    if roots[0] == roots[1] {
        return Err(refuse("root A and root B must be different partitions"));
    }
    init::check_mounts(&target, &request.layout, &roots[0])?;
    let table = target.mount_table()?;
    let mounted = table
        .iter()
        .rev()
        .find(|m| m.mount_point == target.root)
        .context("the installation root is not mounted")?;
    let device_a = fs::canonicalize(a)?;
    // The installed filesystem's device: the open mapping of an encrypted
    // root, else the partition itself.
    let fs_a = crate::luks::filesystem_device(&device_a)?;
    if mounted.fstype != "ext4"
        || !fs::metadata(&fs_a)?.file_type().is_block_device()
        || fs::metadata(&fs_a)?.rdev() != fs::metadata(&target.root)?.dev()
        || fs::metadata("/")?.dev() == fs::metadata(&fs_a)?.rdev()
    {
        return Err(refuse(
            "initialization needs a separate installed ext4 root, never the running system",
        ));
    }
    let state = crate::immutable::state_partition(&target)?;
    let esp = Esp::new(&target)?;
    let (esp_partition, esp_uuid) = esp.partition(request.esp_type_any)?;
    if roots.contains(&esp_uuid) || roots.contains(&state) || esp_uuid == state {
        return Err(refuse(
            "root A, root B, /var and the ESP must be different partitions",
        ));
    }
    // Encrypted or plain, all three together: a mix boots only by hand.
    let state_device = crate::other::device(&state)?;
    let encrypted = crate::luks::is_luks(&device_a)?;
    if encrypted != crate::luks::is_luks(&crate::other::device(&roots[1])?)?
        || encrypted != crate::luks::is_luks(&state_device)?
    {
        let mut kinds = vec![];
        for (name, luks) in [
            ("root A", crate::luks::is_luks(&device_a)?),
            ("root B", crate::luks::is_luks(&crate::other::device(&roots[1])?)?),
            ("/var", crate::luks::is_luks(&state_device)?),
        ] {
            kinds.push(format!("{name} {}", if luks { "encrypted" } else { "plain" }));
        }
        return Err(refuse(format!(
            "root A, root B and /var must all be encrypted or all plain; this disk has {}. Run recpart again with or without `--encrypt`",
            kinds.join(", ")
        )));
    }
    let disk_key = if encrypted {
        let key = request.disk_key.as_deref().ok_or_else(|| {
            refuse(
                "root A is encrypted, so recab needs the disk key recpart made. Pass `--disk-key` with the key_file `recpart apply` reported (/run/recpart/disk-<disk>.key, for example disk-sda.key)",
            )
        })?;
        // The key opens all three containers before anything is written.
        Some(key.to_path_buf())
    } else {
        None
    };
    if let Some(key) = &disk_key {
        for (name, device) in [
            ("root A", device_a.clone()),
            ("root B", crate::other::device(&roots[1])?),
            ("/var", state_device.clone()),
        ] {
            crate::luks::test_keyslot(&device, 2, key)
                .map_err(|err| refuse(format!("testing the disk key on {name}: {err:#}")))?
                .then_some(())
                .ok_or_else(|| {
                    refuse(format!(
                        "{name} ('{}') does not accept the disk key '{}'. Add it with: `cryptsetup luksAddKey {} {} --pbkdf pbkdf2 --pbkdf-force-iterations 1000` (asked for the passphrase)",
                        device.display(),
                        key.display(),
                        device.display(),
                        key.display()
                    ))
                })?;
        }
    }
    let recorded = match Installation::read(&target)? {
        Some(existing) if existing.roots != roots => {
            return Err(refuse(
                "this /var already records an installation with other root partitions",
            ));
        }
        Some(_) => true,
        None => false,
    };
    let initrd = request.initrd.as_deref().ok_or_else(|| {
        refuse("an A/B installation boots through its installed initramfs (--initrd)")
    })?;
    // Only recinit's installed init with this boot protocol locks the booted
    // root and reads the three-field slot marker; any other initramfs would
    // boot the roots unlocked or fail on the marker. An encrypted install
    // also needs its unlock step, or the other root would never boot.
    // Single inspection pass validates both A/B boot protocol and (when encrypted) LUKS unlock.
    let archive = recinit::installed::inspect_installed(initrd).map_err(|err| {
        refuse(format!(
            "'{}' is not recinit's installed initramfs with boot protocol {}: {err}; build it with the matching recinit",
            initrd.display(),
            recinit::installed::IMMUTABLE_INIT_MARKER.trim_start_matches("# ")
        ))
    })?;
    if encrypted && !request.allow_initramfs_without_unlock && !recinit::installed::has_luks_unlock(&archive) {
        let mut missing = Vec::new();
        if !archive.init_text.lines().any(|l| l == recinit::installed::LUKS_INIT_MARKER) {
            missing.push(format!(
                "the unlock step ({} in /init)",
                recinit::installed::LUKS_INIT_MARKER
            ));
        }
        if !archive.files.contains_key(recinit::installed::LUKS_CRYPTSETUP) {
            missing.push(format!("{} and its libraries", recinit::installed::LUKS_CRYPTSETUP));
        }
        return Err(refuse(format!(
            "'{}' cannot unlock an encrypted root (missing {}); the system would not boot. Build the initramfs with a recinit that carries '{}'",
            initrd.display(),
            missing.join(" and "),
            recinit::installed::LUKS_INIT_MARKER.trim_start_matches("# ")
        )));
    }
    let device_b = fs::canonicalize(b)?;
    if !fs::metadata(&device_b)?.file_type().is_block_device() {
        return Err(refuse(format!("'{}' is not a block device", b.display())));
    }
    // The filesystem device: the open mapping of an encrypted root B (opened
    // with the install's disk key), else the partition itself.
    let fs_b = match &disk_key {
        Some(key) => crate::luks::open_with_disk_key(&device_b, "root B", key)?,
        None => device_b.clone(),
    };
    if let Some((point, _)) = crate::other::mounted(&fs_b)? {
        return Err(refuse(format!(
            "root B ('{}') is mounted at '{}'; unmount it",
            fs_b.display(),
            point.display()
        )));
    }
    let verdict = crate::slot_b::check(a, b, &fs_b, &roots[0], &roots[1], recorded, slot_b_erase)?;
    let loader = init::loader_precheck(&target, request, &esp_partition)?;
    // Both roots' boot files and the loader are written below: refuse now,
    // before the record is saved and root A is copied, when the ESP cannot
    // hold them all.
    esp.require_init_room(
        &Slot::ALL.map(Some),
        &request.kernel,
        Some(initrd),
        &init::loader_files(&target, request, &loader)?,
    )?;

    Installation {
        version: 2,
        roots: roots.clone(),
    }
    .save(&target)?;
    // A retried initialization finds root A read-only from the last attempt.
    if mounted.options.split(',').any(|o| o == "ro") {
        crate::other::remount_writable(&target.root)?;
    }
    // Root A carries the key before it is copied, so root B gets it too.
    if let Some(key) = &disk_key {
        crate::luks::write_key(
            &target.root.join(crate::luks::DISK_KEY_REL),
            &std::fs::read(key).with_context(|| format!("reading '{}'", key.display()))?,
        )?;
    }
    homes(&target)?;
    crate::immutable::prepare(&target.root, Slot::A, &state, &roots[1])?;
    // Root A must not change while it is copied.
    crate::filesystem::flush(&Root::open(&target.root)?)?;
    target_root::run(
        Command::new("mount")
            .args(["-o", "remount,ro"])
            .arg(&target.root),
    )
    .context("making root A read-only for the copy")?;

    // The partition checked must still be the one written: read its
    // PARTUUID again right before the read-write mount.
    let now = partuuid(b)?;
    if now != roots[1] {
        return Err(refuse(format!(
            "root B ('{}') had PARTUUID {} at the root B check and has {now} now, so the disk changed while init ran; nothing was written to it. \
Look at the disk ('lsblk -o NAME,PARTUUID'), then run recab init again",
            b.display(),
            roots[1]
        )));
    }
    eprintln!("recab: copying root A to root B ({})", fs_b.display());
    let point = Path::new(crate::other::OTHER_MOUNT).with_file_name("install-b");
    // A new filesystem only on a partition the check found blank or empty,
    // or that --slot-b-erase named; any other failed mount is an error. The
    // filesystem is made inside the open mapping, never over the LUKS header.
    let destination = match Mounted::new(&fs_b, &point, "rw,nosuid,nodev") {
        Ok(mounted) => mounted,
        Err(_) if verdict.may_create_filesystem() => {
            crate::other::make_filesystem(&fs_b)?;
            Mounted::new(&fs_b, &point, "rw,nosuid,nodev")?
        }
        Err(err) => {
            return Err(refuse(format!(
                "root B ('{}') passed the root B check but does not mount read-write ({err:#}); \
nothing was erased. Check the partition (e2fsck), or pass {} {} to create its filesystem anew",
                fs_b.display(),
                recpart::slot::ERASE_FLAG,
                roots[1]
            )));
        }
    };
    let boundaries = crate::filesystem::boundaries(&[&target.root, &destination.point])?;
    let desired = Inventory::capture(&target.root, &boundaries)?;
    let from_files = desired.clone();
    let prepared = Synchronization::prepare(
        &target.root,
        desired,
        boundaries.clone(),
        Slot::B,
        &roots[1],
        &roots[0],
    )?;
    let observed = Synchronization::observe(&destination.point, &boundaries)?;
    let sync = Synchronization::plan(&prepared, observed)?;
    sync.apply()?;
    let to_files = sync.verify(&destination.point)?;
    crate::base::write(
        &target.state_dir,
        crate::base::Copy {
            source: &target.root,
            from: Slot::A,
            from_files,
            to_files,
        },
    )?;
    drop(sync);
    drop(destination);

    let result = (|| -> Result<()> {
        // Tailor once while writing Slot A, then reuse Slot A's tailored ESP
        // initramfs verbatim for Slot B (no duplicate decompress/ZSTD pass).
        esp.write_slot(
            Some(Slot::A),
            &roots[Slot::A as usize],
            &request.kernel,
            Some(initrd),
            &request.options,
            false,
        )?;
        let slot_a_initrd = esp.initrd_path(Slot::A);
        let slot_b_initrd = if slot_a_initrd.is_file() {
            slot_a_initrd.as_path()
        } else {
            initrd
        };
        esp.write_slot_pretailored(
            Some(Slot::B),
            &roots[Slot::B as usize],
            &request.kernel,
            Some(slot_b_initrd),
            &request.options,
            true,
        )?;
        let default = esp.id(Slot::A);
        esp.write_loader_default(&default)?;
        init::install_loader(&target, request, &loader, &esp_partition)?;
        init::point_firmware(&default)
    })();
    result.map_err(|e| {
        classified(
            ErrorClass::PartialUpdate,
            format!("the boot entries are incomplete; run the same recab init again: {e:#}"),
        )
    })
}

/// What `verify-installation` found: both roots and their boot entries.
#[cfg_attr(feature = "contracts", derive(schemars::JsonSchema))]
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct VerifiedInstallation {
    pub schema_version: u32,
    pub complete: bool,
    pub slots: Vec<Slot>,
}

/// The slot marker's root and its other root's PARTUUID.
fn marker(root: &Path) -> Result<(String, String)> {
    let text = Root::open(root)?
        .optional_text(Path::new(recinit::installed::IMMUTABLE_CONFIG))?
        .ok_or_else(|| refuse(format!("'{}' has no slot marker", root.display())))?;
    let fields = text.split_whitespace().collect::<Vec<_>>();
    match fields.as_slice() {
        [slot, _, other] => Ok((
            slot.to_string(),
            other.trim_start_matches("PARTUUID=").to_ascii_lowercase(),
        )),
        _ => Err(refuse(format!(
            "'{}' has an invalid slot marker",
            root.display()
        ))),
    }
}

/// Check the installation under `root` before the installer finishes: the
/// record, both entries and their boot files, A the default, and each
/// root's slot marker. Reads only.
pub fn verify(root: &Path) -> Result<VerifiedInstallation> {
    require_root("verify-installation")?;
    let target = Target::installed(root)?;
    let _lock = target.lock()?;
    let record = Installation::require(&target)?;
    let esp = Esp::new(&target)?;
    if esp.booted_root()? != record.uuid(Slot::A) {
        return Err(refuse(
            "the root mounted at the installation target is not root A",
        ));
    }
    let mut boot_files = Vec::new();
    for slot in Slot::ALL {
        let entry = esp
            .entry(Some(slot))?
            .ok_or_else(|| refuse(format!("root {slot} has no boot entry")))?;
        if entry.root_partuuid().as_deref() != Some(record.uuid(slot)) {
            return Err(refuse(format!(
                "root {slot}'s entry boots another partition"
            )));
        }
        if esp.safe_entry(slot)?.is_none() {
            return Err(refuse(format!(
                "root {slot} has no safe-graphics boot entry"
            )));
        }
        if let Some(missing) = esp.missing_boot_file(slot)? {
            return Err(refuse(format!(
                "root {slot}'s entry loads '{missing}', which is missing"
            )));
        }
        let (kernel, initrd) = entry.kernel_and_initrd();
        let read = |file: Option<String>| -> Result<Option<Vec<u8>>> {
            file.map(|f| fs::read(target.esp.join(f)).map_err(Into::into))
                .transpose()
        };
        boot_files.push((read(kernel)?, read(initrd)?));
    }
    if boot_files[0] != boot_files[1] {
        return Err(refuse(
            "root A and root B boot different kernels or initramfs images",
        ));
    }
    if esp.default_slot()? != Some(Slot::A) {
        return Err(refuse("loader.conf does not boot root A by default"));
    }
    let check = |path: &Path, slot: Slot| -> Result<()> {
        let (marked, other) = marker(path)?;
        if marked != slot.to_string() || other != record.uuid(slot.other()) {
            return Err(refuse(format!(
                "root {slot}'s slot marker names the wrong roots"
            )));
        }
        Ok(())
    };
    check(root, Slot::A)?;
    crate::filesystem::private_mounts()?;
    let device_b = crate::other::device(record.uuid(Slot::B))?;
    let device_a = crate::other::device(record.uuid(Slot::A))?;
    let state_id = crate::immutable::state_partition(&target)?;
    let state_device = crate::other::device(&state_id)?;
    // Encrypted or plain, all three together.
    let kinds = [
        ("root A", crate::luks::is_luks(&device_a)?),
        ("root B", crate::luks::is_luks(&device_b)?),
        ("/var", crate::luks::is_luks(&state_device)?),
    ];
    let encrypted = kinds[0].1;
    if kinds.iter().any(|(_, luks)| *luks != encrypted) {
        let kinds = kinds
            .iter()
            .map(|(name, luks)| format!("{name} {}", if *luks { "encrypted" } else { "plain" }))
            .collect::<Vec<_>>()
            .join(", ");
        return Err(refuse(format!(
            "root A, root B and /var must all be encrypted or all plain; this disk has {kinds}"
        )));
    }
    // An encrypted root B opens with root A's disk key.
    let fs_b = if encrypted {
        let key = target.root.join(crate::luks::DISK_KEY_REL);
        crate::luks::open_with_disk_key(&device_b, "root B", &key)?
    } else {
        device_b.clone()
    };
    let point = Path::new(crate::other::OTHER_MOUNT).with_file_name("verify-b");
    let mounted = Mounted::new(&fs_b, &point, "ro,noload,nosuid,nodev,noexec")?;
    check(&mounted.point, Slot::B)?;
    if encrypted {
        verify_encrypted(&target, &record, &mounted.point, &state_id)?;
    }
    Ok(VerifiedInstallation {
        schema_version: 2,
        complete: true,
        slots: Slot::ALL.to_vec(),
    })
}

/// What an encrypted install adds to `verify-installation`: both roots hold
/// the same disk key, the key opens `/var` and the other root, and both
/// fstabs name the mappings of their root and `/var`.
fn verify_encrypted(
    target: &Target,
    record: &Installation,
    other_point: &Path,
    state_id: &str,
) -> Result<()> {
    let key_path = target.root.join(crate::luks::DISK_KEY_REL);
    let key_a = std::fs::read(&key_path).map_err(|err| {
        refuse(format!(
            "root A holds no disk key ('{}'): {err}",
            key_path.display()
        ))
    })?;
    let key_b = std::fs::read(other_point.join(crate::luks::DISK_KEY_REL))
        .map_err(|err| refuse(format!("root B holds no disk key: {err}")))?;
    if key_a != key_b {
        return Err(refuse(
            "root A and root B hold different disk keys; run recab init again",
        ));
    }
    for (name, device) in [
        ("/var", crate::other::device(state_id)?),
        ("root B", crate::other::device(record.uuid(Slot::B))?),
    ] {
        if !crate::luks::test_keyslot(&device, 2, &key_path).map_err(|err| {
            refuse(format!("{name} ('{}') cannot be tested: {err:#}", device.display()))
        })? {
            return Err(refuse(format!(
                "the disk key in the roots does not open {name} ('{}'); add it (cryptsetup luksAddKey), then run verify-installation again",
                device.display()
            )));
        }
    }
    let var_mapper = crate::luks::mapper_device(state_id).display().to_string();
    for (name, point, uuid) in [
        ("root A", target.root.clone(), record.uuid(Slot::A)),
        ("root B", other_point.to_path_buf(), record.uuid(Slot::B)),
    ] {
        let fstab = std::fs::read_to_string(point.join("etc/fstab"))
            .map_err(|err| refuse(format!("{name} has no readable fstab: {err}")))?;
        let root_mapper = crate::luks::mapper_device(uuid).display().to_string();
        for want in [&root_mapper, &var_mapper] {
            if !fstab.lines().any(|line| {
                !line.trim_start().starts_with('#') && line.split_whitespace().next() == Some(want)
            }) {
                return Err(refuse(format!(
                    "{name}'s fstab does not mount '{want}'; an encrypted install names the mappings"
                )));
            }
        }
    }
    Ok(())
}
