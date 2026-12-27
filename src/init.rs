//! `recab init`: set up the boot layout of a freshly installed system, so
//! the layout recab later reads and rewrites is written by recab: the
//! target's systemd-boot on its ESP, the entries, the kernels and
//! loader.conf.
//!
//! A/B: see `installation`. Mutable: one entry for the one root.

use anyhow::{Context, Result};
use std::path::{Path, PathBuf};

use crate::boot::Esp;
use crate::error::refuse;
use crate::installation::Installation;
use crate::target::{partuuid, Target};
use recpart::policy::STATE_MOUNT;

/// The root partitions `init` writes entries for.
#[derive(Debug, Clone)]
pub enum InitLayout {
    /// Root A's partition (holding the installed system) and root B's.
    /// `slot_b_erase`: root B's exact PARTUUID, given to use it whatever it
    /// holds (`--slot-b-erase`).
    Ab {
        slot_a: PathBuf,
        slot_b: PathBuf,
        slot_b_erase: Option<String>,
    },
    /// The one root partition of a mutable install.
    Mutable { root_device: PathBuf },
}

/// The installed system `init` sets up.
#[derive(Debug, Clone)]
pub struct InitRequest {
    /// The installed system's root, with its ESP and its `/var` partition
    /// mounted where the layout puts them (`boot/`, `var/`).
    pub root: PathBuf,
    pub layout: InitLayout,
    pub kernel: PathBuf,
    pub initrd: Option<PathBuf>,
    /// Extra kernel options for the entries (consoles, for example).
    pub options: String,
    /// Move a foreign `EFI/BOOT/BOOT<ARCH>.EFI` aside and put the loader
    /// there (`--take-fallback`).
    pub take_fallback: bool,
    /// Accept a vfat `/boot` whose partition type is not an ESP's
    /// (`--esp-type-any`).
    pub esp_type_any: bool,
    /// A/B on an encrypted install: the disk key recpart made
    /// (`/run/recpart/disk-<disk>.key`, the key_file `recpart apply` reports),
    /// written into root A before it is copied.
    pub disk_key: Option<PathBuf>,
    /// Accept an initramfs without the unlock step on an encrypted root (a
    /// person who will replace the initramfs before the first boot).
    pub allow_initramfs_without_unlock: bool,
}

/// Set up the system `target` (installed under `request.root`).
pub(crate) fn run(target: Target, request: &InitRequest) -> Result<()> {
    match &request.layout {
        InitLayout::Ab {
            slot_a,
            slot_b,
            slot_b_erase,
        } => crate::installation::run(target, request, slot_a, slot_b, slot_b_erase.as_deref()),
        InitLayout::Mutable { root_device } => {
            let uuid = partuuid(root_device)?;
            check_mounts(&target, &request.layout, &uuid)?;
            // An encrypted mutable root needs the initramfs's unlock step, or
            // the system would not boot.
            if crate::luks::is_luks(root_device)? && !request.allow_initramfs_without_unlock {
                let initrd = request.initrd.as_deref().ok_or_else(|| {
                    refuse("the root partition is encrypted, but no initramfs was given (--initrd); the system would not boot")
                })?;
                recinit::installed::check_luks_unlock_initramfs(initrd).map_err(|err| {
                    refuse(format!(
                        "The root partition is encrypted, but '{}' has no unlock step ({err}); the system would not boot. Build the initramfs with a recinit that carries '{}'. Override: --allow-initramfs-without-unlock (for a person who will replace the initramfs before the first boot)",
                        initrd.display(),
                        recinit::installed::LUKS_INIT_MARKER.trim_start_matches("# "),
                    ))
                })?;
            }
            let esp = Esp::new(&target)?;
            let (partition, _) = esp.partition(request.esp_type_any)?;
            let loader = loader_precheck(&target, request, &partition)?;
            // Refuse before writing when the ESP cannot hold the one root's
            // boot files and the loader.
            esp.require_init_room(
                &[None],
                &request.kernel,
                request.initrd.as_deref(),
                &loader_files(&target, request, &loader)?,
            )?;
            esp.write_slot(
                None,
                &uuid,
                &request.kernel,
                request.initrd.as_deref(),
                &request.options,
                false,
            )?;
            let id = format!("{}.conf", target.entry_prefix()?);
            esp.write_loader_default(&id)?;
            install_loader(&target, request, &loader, &partition)?;
            point_firmware(&id)
        }
    }
}

/// Before anything is written: the loader layout of the installed system,
/// and the refusal when nothing would start it (no firmware entry can be
/// written here, or none can name the ESP, and `EFI/BOOT/BOOT<ARCH>.EFI`
/// belongs to another system; `--take-fallback` overrides).
pub(crate) fn loader_precheck(
    target: &Target,
    request: &InitRequest,
    partition: &recboot::esp::Partition,
) -> Result<recboot::loader::Layout> {
    let layout = recboot::loader::Layout::new(&target.esp, &target.root)
        .map_err(|err| if recboot::is_refused(&err) { refuse(format!("{err:#}")) } else { err })?;
    let host = recboot::vars::Efi::system();
    let cannot_write = host.can_write().err();
    let fix = if cannot_write.is_some() { "Fix efivarfs, or pass" } else { "Pass" };
    if let Some(why) = cannot_write.or_else(|| recboot::firmware::cannot_name(partition)) {
        if !request.take_fallback && layout.owner(&layout.fallback_rel())? == recboot::loader::Owner::Foreign {
            return Err(refuse(format!(
                "the firmware entry cannot be written ({why}) and {} belongs to another system, so nothing would start {}. \
{fix} {} to move the other file to {}.{}-saved and put {}'s loader there",
                layout.fallback_rel(),
                layout.os.name,
                recboot::TAKE_FALLBACK_FLAG,
                layout.fallback_rel(),
                layout.os.id,
                layout.os.name
            )));
        }
    }
    Ok(layout)
}

/// What [`install_loader`] writes on the ESP, for the room check: the loader
/// in `EFI/<ID>/`, then the fallback unless it stays another system's.
pub(crate) fn loader_files(
    target: &Target,
    request: &InitRequest,
    layout: &recboot::loader::Layout,
) -> Result<Vec<(PathBuf, String)>> {
    let source = layout.source(&target.root);
    let fallback = layout.fallback_rel();
    let mut files = vec![(source.clone(), layout.loader_rel())];
    if request.take_fallback || layout.owner(&fallback)? != recboot::loader::Owner::Foreign {
        files.push((source, fallback));
    }
    Ok(files)
}

/// Put the installed system's systemd-boot on its ESP (`EFI/<ID>/`, and the
/// fallback when absent, ours, or `--take-fallback`), then this machine's
/// firmware entry for it, first in `BootOrder` unless this machine runs an
/// A/B installation of its own (installing onto another disk).
pub(crate) fn install_loader(
    target: &Target,
    request: &InitRequest,
    layout: &recboot::loader::Layout,
    partition: &recboot::esp::Partition,
) -> Result<()> {
    let host = recboot::vars::Efi::system();
    let installed = layout
        .install(&target.root, &host, partition, request.take_fallback)
        .map_err(|err| if recboot::is_refused(&err) { refuse(format!("{err:#}")) } else { err })?;
    for note in &installed.notes {
        eprintln!("recab: {note}");
    }
    let first = Installation::read(&Target::running()?)?.is_none();
    match layout.firmware(&host, partition, first) {
        Ok(recboot::firmware::EntryState::Ok { .. }) if !first => eprintln!(
            "recab: note: the firmware entry '{}' was added last in this machine's boot order, because this machine runs its own A/B installation; \
choose it in the firmware's boot menu ({}) or move it first in the firmware settings",
            layout.os.name,
            recboot::FIRMWARE_MENU_KEYS
        ),
        Ok(recboot::firmware::EntryState::Ok { .. }) => {}
        Ok(recboot::firmware::EntryState::CannotWrite(why)) => {
            eprintln!("recab: warning: {}", recboot::loader::menu_text(&layout.os.name, &layout.fallback_rel(), &why))
        }
        Err(err) if recboot::is_unavailable(&err) => eprintln!(
            "recab: warning: {}",
            recboot::loader::menu_text(&layout.os.name, &layout.fallback_rel(), &format!("{err:#}"))
        ),
        Err(err) => return Err(err.context("writing the firmware boot entry")),
    }
    Ok(())
}

/// Point this machine's firmware at the installed system's default entry,
/// unless this machine runs an A/B installation of its own (installing from
/// an installed system onto another disk): a previous install may have left
/// systemd-boot variables naming another entry, and they win over loader.conf.
pub(crate) fn point_firmware(default_entry: &str) -> Result<()> {
    let running = Target::running()?;
    let host = Esp::new(&running)?;
    if Installation::read(&running)?.is_some() {
        eprintln!(
            "recab: note: this machine runs its own A/B installation, so its firmware variables were left as they are; \
the installed system boots '{default_entry}' from its own loader.conf"
        );
    } else if host.firmware_unwritable().is_none() {
        match host.point_firmware_at(default_entry) {
            Err(err) if recboot::is_unavailable(&err) => eprintln!(
                "recab: warning: the firmware refused the write ({err:#}), so systemd-boot's LoaderEntryDefault and LoaderEntryOneShot left by an earlier install could not be reset to '{default_entry}'"
            ),
            done => done.with_context(|| {
                format!("pointing systemd-boot's firmware variables at '{default_entry}'")
            })?,
        }
    } else {
        eprintln!(
            "recab: warning: EFI variables are not available here (no efivarfs), so systemd-boot's \
LoaderEntryDefault and LoaderEntryOneShot left by an earlier install could not be reset to '{default_entry}'"
        );
    }
    Ok(())
}

pub(crate) fn check_mounts(
    target: &Target,
    layout: &InitLayout,
    installed_partuuid: &str,
) -> Result<()> {
    let table = target.mount_table()?;
    let mounted = |point: &Path| table.iter().rev().find(|m| m.mount_point == point);
    let root = mounted(&target.root).ok_or_else(|| {
        refuse(format!(
            "'{}' is not a mount point; mount the installed root there",
            target.root.display()
        ))
    })?;
    if partuuid(Path::new(&root.source))? != installed_partuuid {
        let which = if matches!(layout, InitLayout::Ab { .. }) {
            "--slot-a"
        } else {
            "--root-device"
        };
        return Err(refuse(format!(
            "{which} is not the partition mounted at '{}' ({})",
            target.root.display(),
            root.source
        )));
    }
    let mut needed = vec![target.esp.clone()];
    if matches!(layout, InitLayout::Ab { .. }) {
        needed.push(target.root.join(STATE_MOUNT.trim_start_matches('/')));
    }
    for point in needed {
        if mounted(&point).is_none() {
            return Err(refuse(format!(
                "'{}' is not a mount point; mount the installed system's partition there",
                point.display()
            )));
        }
    }
    Ok(())
}
