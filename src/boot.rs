//! The installed ESP's boot entries, which recab alone writes for an A/B
//! system: loader.conf, the entries and each entry's kernel directory
//! (systemd-boot itself, its fallback copy and the firmware boot entry are
//! recboot's); which root is the boot default and which, if any, is
//! picked for the next boot only.
//!
//! systemd-boot boots, in order: `LoaderEntryOneShot` (once; it removes the
//! variable as it boots it), else `LoaderEntryDefault`, else loader.conf's
//! `default`. recab keeps the default variable and loader.conf naming the
//! same entry.

use anyhow::{Context, Result};
use std::fs;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};

use crate::entry::{
    cmdline_root, cmdline_root_text, entry_file, entry_name, layout_name, loader_default,
    loader_with_default, safe_entry_name, safe_title, shipped_entry_name, slot_of_entry,
    slot_title, Entry, ENTRIES_DIR, INITRD_FILE, KERNEL_FILE, LOADER_CONF,
};
use crate::error::{classified, error_class, refuse, ErrorClass};
use crate::target::{partuuid, Kind, Target};
use crate::Slot;
use recboot::vars::{Efi, LoaderVar};

/// What the boot loader starts by default.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Default {
    /// A root of this layout whose entry and files are on the ESP.
    Root(Slot),
    /// Another system's entry, which exists on the ESP.
    Foreign(String),
    /// Nothing that can boot: systemd-boot falls back to some entry.
    None,
}

/// The ESP and boot selection of the system the run looks at.
pub(crate) struct Esp {
    target: Target,
    vars: Efi,
    prefix: String,
}

impl Esp {
    pub fn new(target: &Target) -> Result<Self> {
        Ok(Self {
            vars: match &target.firmware {
                Some(firmware) => Efi::at(firmware.efi_dir.clone(), firmware.efivars.clone()),
                None => Efi::none(),
            },
            prefix: target.entry_prefix()?,
            target: target.clone(),
        })
    }

    fn path(&self, relative: &str) -> std::path::PathBuf {
        self.target.esp.join(relative.trim_start_matches('/'))
    }

    pub(crate) fn initrd_path(&self, slot: Slot) -> std::path::PathBuf {
        self.path(&layout_name(&self.prefix, Some(slot)))
            .join(INITRD_FILE)
    }

    fn entry_path(&self, slot: Option<Slot>) -> std::path::PathBuf {
        self.path(ENTRIES_DIR).join(entry_file(&self.prefix, slot))
    }

    /// `slot`'s shipped-settings entry file.
    fn shipped_path(&self, slot: Slot) -> std::path::PathBuf {
        self.path(ENTRIES_DIR)
            .join(shipped_entry_name(&self.prefix, slot))
    }

    /// `slot`'s safe-graphics entry file.
    fn safe_path(&self, slot: Slot) -> std::path::PathBuf {
        self.path(ENTRIES_DIR)
            .join(safe_entry_name(&self.prefix, slot))
    }

    /// `slot`'s shipped-settings entry, if it exists.
    pub fn shipped_entry(&self, slot: Slot) -> Result<Option<Entry>> {
        Ok(target_root::read_optional(&self.shipped_path(slot))?
            .as_deref()
            .map(Entry::parse))
    }

    /// `slot`'s safe-graphics entry, if it exists.
    pub fn safe_entry(&self, slot: Slot) -> Result<Option<Entry>> {
        Ok(target_root::read_optional(&self.safe_path(slot))?
            .as_deref()
            .map(Entry::parse))
    }

    /// The entry id of `slot` (`<prefix>-a.conf`).
    pub fn id(&self, slot: Slot) -> String {
        entry_name(&self.prefix, slot)
    }

    /// The layout's entry (`None`: the mutable root's), if it exists.
    pub fn entry(&self, slot: Option<Slot>) -> Result<Option<Entry>> {
        Ok(target_root::read_optional(&self.entry_path(slot))?
            .as_deref()
            .map(Entry::parse))
    }

    /// The first file `slot`'s entry loads that the ESP lacks; the entry
    /// itself when it is missing.
    pub fn missing_boot_file(&self, slot: Slot) -> Result<Option<String>> {
        let Some(entry) = self.entry(Some(slot))? else {
            return Ok(Some(self.entry_path(Some(slot)).display().to_string()));
        };
        let files = entry.boot_files();
        if files.is_empty() {
            return Ok(Some("the entry loads no kernel".into()));
        }
        for file in files {
            if !target_root::exists(&self.path(&file))? {
                return Ok(Some(file));
            }
        }
        Ok(None)
    }

    /// What systemd-boot boots by default: the default variable's entry when
    /// it can boot, else loader.conf's.
    pub fn default(&self) -> Result<Default> {
        let conf = target_root::read_optional(&self.path(LOADER_CONF))?
            .as_deref()
            .and_then(loader_default);
        for id in [self.vars.loader_get(LoaderVar::Default)?, conf]
            .into_iter()
            .flatten()
        {
            match slot_of_entry(&self.prefix, &id) {
                Some(slot) if self.missing_boot_file(slot)?.is_none() => {
                    return Ok(Default::Root(slot))
                }
                Some(_) => {}
                // An entry of another system that can boot is the default.
                None if target_root::exists(&self.path(ENTRIES_DIR).join(entry_conf(&id)))? => {
                    return Ok(Default::Foreign(id));
                }
                None => {}
            }
        }
        Ok(Default::None)
    }

    /// The root systemd-boot boots by default; `None` when the default names
    /// no root of this layout that can boot.
    pub fn default_slot(&self) -> Result<Option<Slot>> {
        Ok(match self.default()? {
            Default::Root(slot) => Some(slot),
            _ => None,
        })
    }

    /// The title of `slot`'s entry, as the boot menu shows it.
    pub fn title(&self, slot: Slot) -> Result<String> {
        let os = self.target.os_name()?;
        Ok(self
            .entry(Some(slot))?
            .and_then(|e| e.title())
            .unwrap_or_else(|| slot_title(&os, slot, false)))
    }

    /// Why the firmware variables cannot be written here; `None` when they can.
    pub fn firmware_unwritable(&self) -> Option<String> {
        self.vars.can_write().err()
    }

    /// The root picked for the next boot only, if any.
    pub fn one_time_pick(&self) -> Result<Option<Slot>> {
        Ok(self
            .vars
            .loader_get(LoaderVar::OneShot)?
            .as_deref()
            .and_then(|id| slot_of_entry(&self.prefix, id)))
    }

    /// Make `slot` the boot default: loader.conf first, then the firmware's
    /// default variable. When the variable cannot be written here, loader.conf
    /// decides only while the variable is unset or names `slot` already: a
    /// variable naming another entry wins over loader.conf in systemd-boot, so
    /// nothing is written and that is a partial result. When the firmware refuses the write, the
    /// variable is removed so loader.conf decides; only when neither works is
    /// the default left on the variable's old entry, again a partial result.
    pub fn set_default(&self, slot: Slot) -> Result<()> {
        let id = self.id(slot);
        // A variable that cannot be changed and names another entry wins over
        // loader.conf: nothing is written, so loader.conf and the variable
        // keep naming the same entry.
        if let Err(why) = self.vars.can_write() {
            if let Ok(Some(set)) = self.vars.loader_get(LoaderVar::Default) {
                if set != id {
                    return Err(classified(
                        ErrorClass::PartialUpdate,
                        format!(
                            "the boot default was not changed: the firmware's LoaderEntryDefault names '{set}', wins over loader.conf, and cannot be changed here ({why}), so loader.conf was left naming the same entry. \
Make efivarfs writable (`mount -o remount,rw /sys/firmware/efi/efivars`), then run 'recab keep'"
                        ),
                    ));
                }
            }
            return self.write_loader_default(&id);
        }
        self.write_loader_default(&id)?;
        let Err(write) = self.vars.loader_set(LoaderVar::Default, Some(&id)) else {
            return Ok(());
        };
        match self.vars.loader_set(LoaderVar::Default, None) {
            Ok(()) => {
                eprintln!(
                    "recab: warning: the firmware refused LoaderEntryDefault ({write:#}); it was removed, so loader.conf's default '{id}' decides"
                );
                Ok(())
            }
            Err(remove) => Err(classified(
                ErrorClass::PartialUpdate,
                format!(
                    "loader.conf now defaults to '{id}', but the firmware's LoaderEntryDefault could neither be set ({write:#}) nor removed ({remove:#}), and it still decides the default. \
Make efivarfs writable, then run 'recab keep'"
                ),
            )),
        }
    }

    /// Remove `slot`'s three boot entries, the normal one first, so the root
    /// cannot be started until they are written again.
    pub fn remove_entry(&self, slot: Slot) -> Result<()> {
        for path in [
            self.entry_path(Some(slot)),
            self.shipped_path(slot),
            self.safe_path(slot),
        ] {
            match fs::remove_file(&path) {
                Err(err) if err.kind() != std::io::ErrorKind::NotFound => {
                    return Err(
                        anyhow::Error::from(err).context(format!("removing '{}'", path.display()))
                    );
                }
                _ => {}
            }
        }
        target_root::sync_dir(&self.path(ENTRIES_DIR))?;
        Ok(())
    }

    /// All three of `slot`'s entries exist and every file they load is on
    /// the ESP: what a finished copy or update leaves.
    pub fn bootable(&self, slot: Slot) -> Result<bool> {
        if self.missing_boot_file(slot)?.is_some() {
            return Ok(false);
        }
        for entry in [self.shipped_entry(slot)?, self.safe_entry(slot)?] {
            let Some(entry) = entry else {
                return Ok(false);
            };
            let files = entry.boot_files();
            if files.is_empty() {
                return Ok(false);
            }
            for file in &files {
                if !target_root::exists(&self.path(file))? {
                    return Ok(false);
                }
            }
        }
        Ok(true)
    }

    /// The check recab runs on itself after it wrote `slot`'s entries.
    pub fn require_bootable(&self, slot: Slot) -> Result<()> {
        if self.bootable(slot)? {
            return Ok(());
        }
        Err(classified(
            ErrorClass::PartialUpdate,
            format!(
                "root {slot}'s three boot entries were written, but '{}', '{}' or '{}' is missing or loads a file the ESP lacks; run 'recab copy' again",
                self.entry_path(Some(slot)).display(),
                self.shipped_path(slot).display(),
                self.safe_path(slot).display()
            ),
        ))
    }

    /// `recab started`: the booted root gets its shipped-settings and
    /// safe-graphics entries when they lack one (a root written by an older
    /// recab), and its normal entry when only the other two are left (it
    /// started, so it is whole). A shipped-settings or safe-graphics entry
    /// of the other root whose normal entry is gone is removed: that root
    /// may be half-written. Returns what was done.
    pub fn reconcile_entries(&self, booted: Slot) -> Result<Vec<String>> {
        let os = self.target.os_name()?;
        let mut done = Vec::new();
        let normal = self.entry(Some(booted))?;
        let shipped = self.shipped_entry(booted)?;
        match (&normal, &shipped) {
            (Some(normal), None) => {
                let path = self.shipped_path(booted);
                let entry = normal.as_kind(&slot_title(&os, booted, true), &self.prefix, true);
                target_root::write_durable(&path, entry.render().as_bytes(), Some(0o644))
                    .with_context(|| format!("writing '{}'", path.display()))?;
                done.push(format!(
                    "wrote root {booted}'s shipped-settings entry {}",
                    path.display()
                ));
            }
            (None, Some(shipped)) => {
                let path = self.entry_path(Some(booted));
                let entry = shipped.as_kind(&slot_title(&os, booted, false), &self.prefix, false);
                target_root::write_durable(&path, entry.render().as_bytes(), Some(0o644))
                    .with_context(|| format!("writing '{}'", path.display()))?;
                done.push(format!(
                    "wrote root {booted}'s missing entry {} from its shipped-settings entry",
                    path.display()
                ));
            }
            _ => {}
        }
        // The safe-graphics entry follows the normal one, whatever wrote it.
        let normal = self.entry(Some(booted))?;
        if let (Some(normal), None) = (&normal, self.safe_entry(booted)?) {
            let path = self.safe_path(booted);
            let entry = normal.as_safe(&safe_title(&os, booted), &self.prefix);
            target_root::write_durable(&path, entry.render().as_bytes(), Some(0o644))
                .with_context(|| format!("writing '{}'", path.display()))?;
            done.push(format!(
                "wrote root {booted}'s safe-graphics entry {}",
                path.display()
            ));
        }
        let other = booted.other();
        if self.entry(Some(other))?.is_none() {
            for (kind, path) in [
                ("shipped-settings", self.shipped_path(other)),
                ("safe-graphics", self.safe_path(other)),
            ] {
                if target_root::exists(&path)? {
                    fs::remove_file(&path)
                        .with_context(|| format!("removing '{}'", path.display()))?;
                    done.push(format!(
                        "removed root {other}'s {kind} entry {}, whose normal entry is gone",
                        path.display()
                    ));
                }
            }
        }
        if !done.is_empty() {
            target_root::sync_dir(&self.path(ENTRIES_DIR))?;
        }
        Ok(done)
    }

    /// Pick `slot` for the next boot only, or clear the pick (`None`). A
    /// machine whose variables cannot be written is BackendUnavailable.
    pub fn set_one_time_pick(&self, slot: Option<Slot>) -> Result<()> {
        if let Err(why) = self.vars.can_write() {
            return Err(classified(ErrorClass::BackendUnavailable, why));
        }
        let id = slot.map(|slot| self.id(slot));
        self.vars
            .loader_set(LoaderVar::OneShot, id.as_deref())
            .map_err(|err| crate::error::or_class(err, ErrorClass::BackendUnavailable))
    }

    /// [`Self::default_slot`] for every account, and whether the boot files
    /// could be read. They are private to root; without them it is the root
    /// the firmware's LoaderEntryDefault variable names, which everyone may
    /// read, or `None` when that is unset or names no root here.
    pub fn default_for_everyone(&self) -> Result<(Option<Slot>, bool)> {
        match self.default_slot() {
            Err(err) if error_class(&err) == Some(ErrorClass::Permission) => {
                let id = self.vars.loader_get(LoaderVar::Default)?;
                Ok((id.and_then(|id| slot_of_entry(&self.prefix, &id)), false))
            }
            default => Ok((default?, true)),
        }
    }

    /// Point this machine's firmware at entry `id`: the default variable
    /// names it and no one-time pick is left.
    pub fn point_firmware_at(&self, id: &str) -> Result<()> {
        self.vars
            .loader_set(LoaderVar::Default, Some(id))
            .and_then(|()| self.vars.loader_set(LoaderVar::OneShot, None))
            .map_err(|err| {
                // The caller tells this one apart by its type.
                if recboot::is_unavailable(&err) {
                    err
                } else {
                    crate::error::or_class(err, ErrorClass::BackendUnavailable)
                }
            })
    }

    /// Rewrite `slot`'s three entries with or without [`TRIAL_OPTION`],
    /// durably; only an entry that differs is written. Returns whether one was.
    ///
    /// [`TRIAL_OPTION`]: crate::entry::TRIAL_OPTION
    fn set_trial(&self, slot: Slot, trial: bool) -> Result<bool> {
        let mut changed = false;
        for path in [
            self.safe_path(slot),
            self.shipped_path(slot),
            self.entry_path(Some(slot)),
        ] {
            let Some(text) = target_root::read_optional(&path)? else {
                continue;
            };
            let entry = Entry::parse(&text);
            if entry.is_trial() == trial {
                continue;
            }
            target_root::write_durable(
                &path,
                entry.with_trial(trial).render().as_bytes(),
                Some(0o644),
            )
            .with_context(|| format!("writing '{}'", path.display()))?;
            changed = true;
        }
        if changed {
            target_root::sync_dir(&self.path(ENTRIES_DIR))?;
        }
        Ok(changed)
    }

    /// Make `booted` the boot default in three durable steps: its entries
    /// lose the trial option, the default changes, the other root's entries
    /// get it. A crash between steps leaves an order the next `started`
    /// repairs (see REQUIREMENTS REQ-6).
    pub fn make_default(&self, booted: Slot) -> Result<()> {
        self.set_trial(booted, false)?;
        let changed = self.set_default(booted);
        // The other root's entries get the trial option only once the booted
        // root really is the default, or the real default would carry it.
        // Otherwise the entries are put back by the trial rule.
        if changed.is_err() || self.default_slot()? != Some(booted) {
            if let Err(err) = self.reconcile_trial() {
                eprintln!(
                    "recab: warning: the trial option could not be put back in order ({err:#})"
                );
            }
            changed?;
            return Err(classified(
                ErrorClass::PartialUpdate,
                format!(
                    "loader.conf names root {booted}, but systemd-boot's default still is not root {booted} (the default variable or the entry's boot files decide otherwise), so root {}'s entries were left as they were. Run 'recab status' to see the default, then 'recab keep'",
                    booted.other()
                ),
            ));
        }
        self.set_trial(booted.other(), true)?;
        Ok(())
    }

    /// Make the entries match the trial rule: while a root of this layout is
    /// the bootable default, its entries are plain and the other root's carry
    /// the trial option; with no bootable A/B default, both stay plain (the
    /// entry systemd-boot falls back to must keep its shell). Returns whether
    /// an entry was rewritten.
    pub fn reconcile_trial(&self) -> Result<bool> {
        let default = self.default_slot()?;
        let mut changed = false;
        for slot in Slot::ALL {
            let trial = default.is_some_and(|d| d != slot);
            changed |= self.set_trial(slot, trial)?;
        }
        Ok(changed)
    }

    /// loader.conf with `id` as its default.
    pub fn write_loader_default(&self, id: &str) -> Result<()> {
        let file = self.path(LOADER_CONF);
        let before = target_root::read_optional(&file)?;
        target_root::write_durable(
            &file,
            loader_with_default(before.as_deref(), id).as_bytes(),
            None,
        )
        .with_context(|| format!("writing '{}'", file.display()))
    }

    /// Write the kernel (and initramfs) into the layout's own directory on
    /// the ESP, then its entries: root by `uuid`, `options`. An entry names its
    /// files only once they are there. An A/B root gets three entries, the
    /// safe-graphics entry first, then the shipped-settings entry, and the
    /// normal entry as the last step.
    /// `trial`: its entries carry the trial option (the other root is the
    /// default).
    pub fn write_slot(
        &self,
        slot: Option<Slot>,
        uuid: &str,
        kernel: &Path,
        initrd: Option<&Path>,
        options: &str,
        trial: bool,
    ) -> Result<()> {
        self.write_slot_inner(slot, uuid, kernel, initrd, options, trial, true)
    }

    pub fn write_slot_pretailored(
        &self,
        slot: Option<Slot>,
        uuid: &str,
        kernel: &Path,
        initrd: Option<&Path>,
        options: &str,
        trial: bool,
    ) -> Result<()> {
        self.write_slot_inner(slot, uuid, kernel, initrd, options, trial, false)
    }

    #[allow(clippy::too_many_arguments)]
    fn write_slot_inner(
        &self,
        slot: Option<Slot>,
        uuid: &str,
        kernel: &Path,
        initrd: Option<&Path>,
        options: &str,
        trial: bool,
        tailor: bool,
    ) -> Result<()> {
        let dir_name = layout_name(&self.prefix, slot);
        let dir = self.path(&dir_name);
        fs::create_dir_all(&dir).with_context(|| format!("creating '{}'", dir.display()))?;
        let keymap = if tailor {
            // The layout these options ask the prompt for, else the settings'.
            options
                .split_whitespace()
                .filter_map(|word| word.strip_prefix("recinit.keymap="))
                .next_back()
                .map(str::to_string)
                .unwrap_or_else(|| recinit::microcode::configured_keymap(&self.target.root))
        } else {
            String::new()
        };
        for (source, name) in [(initrd, INITRD_FILE), (Some(kernel), KERNEL_FILE)] {
            let Some(source) = source else { continue };
            let dest = dir.join(name);
            // A layout that already loads this very file keeps it as it is.
            if !same_file(source, &dest) {
                if name == INITRD_FILE && tailor {
                    let tailored = dir.join(format!(".{INITRD_FILE}.tailored"));
                    match recinit::microcode::tailor_initramfs_for_host(
                        source,
                        &tailored,
                        Some(&keymap),
                    ) {
                        Ok(true) => {
                            target_root::rename_durable(&tailored, &dest).with_context(|| {
                                format!("installing tailored {}", dest.display())
                            })?;
                            continue;
                        }
                        _ => {
                            let _ = fs::remove_file(&tailored);
                        }
                    }
                }
                target_root::copy_durable(source, &dest)?;
            }
        }
        target_root::sync_dir(&dir)?;
        let os = self.target.os_name()?;
        let title = match slot {
            Some(slot) => slot_title(&os, slot, false),
            None => os.clone(),
        };
        let entry = Entry::new(
            &title,
            &dir_name,
            initrd.is_some(),
            uuid,
            slot.map(|_| self.prefix.as_str()),
            options,
            trial && slot.is_some(),
        );
        if let Some(slot) = slot {
            let path = self.safe_path(slot);
            let safe = entry.as_safe(&safe_title(&os, slot), &self.prefix);
            target_root::write_durable(&path, safe.render().as_bytes(), Some(0o644))
                .with_context(|| format!("writing '{}'", path.display()))?;
            let path = self.shipped_path(slot);
            let shipped = entry.as_kind(&slot_title(&os, slot, true), &self.prefix, true);
            target_root::write_durable(&path, shipped.render().as_bytes(), Some(0o644))
                .with_context(|| format!("writing '{}'", path.display()))?;
        }
        let path = self.entry_path(slot);
        target_root::write_durable(&path, entry.render().as_bytes(), Some(0o644))
            .with_context(|| format!("writing '{}'", path.display()))?;
        target_root::sync_dir(&dir)?;
        Ok(())
    }

    /// Refuse before one root's boot files (`needed` bytes) are replaced
    /// when the ESP lacks room: twice their size (each new file is written
    /// in full beside the old one) plus room for the entries. Nothing is
    /// changed.
    pub fn require_esp_room(&self, needed: u64) -> Result<()> {
        self.require_free(needed.saturating_mul(2).saturating_add(64 * 1024))
    }

    /// Refuse before `recab init` writes anything when the ESP lacks room
    /// for all of it: the kernel and initramfs of each of `slots`, then the
    /// `loaders` (each a file and its place on the ESP), in the order they
    /// are written. A durable write puts the new file beside the old one and
    /// then frees the old one, so a file that is there already (a retry)
    /// needs its room only while it is written. Nothing is changed.
    pub fn require_init_room(
        &self,
        slots: &[Option<Slot>],
        kernel: &Path,
        initrd: Option<&Path>,
        loaders: &[(PathBuf, String)],
    ) -> Result<()> {
        let mut writes = Vec::new();
        for slot in slots {
            let dir = self.path(&layout_name(&self.prefix, *slot));
            for (source, name) in [(initrd, INITRD_FILE), (Some(kernel), KERNEL_FILE)] {
                let Some(source) = source else { continue };
                let dest = dir.join(name);
                if !same_file(source, &dest) {
                    writes.push((source.to_path_buf(), dest));
                }
            }
        }
        for (source, place) in loaders {
            writes.push((source.clone(), self.path(place)));
        }
        // A file takes whole clusters, which is the block size FAT reports.
        let cluster = fs::metadata(&self.target.esp)
            .with_context(|| format!("reading '{}'", self.target.esp.display()))?
            .blksize()
            .max(4096);
        let round = |bytes: u64| bytes.div_ceil(cluster) * cluster;
        // What the writes so far added, and the most they ever need.
        let (mut added, mut want) = (0i64, 0i64);
        for (source, dest) in &writes {
            let new = fs::metadata(source)
                .with_context(|| format!("reading '{}'", source.display()))?
                .len();
            let old = target_root::metadata(dest)?.map_or(0, |m| m.len());
            want = want.max(added + round(new) as i64);
            added += round(new) as i64 - round(old) as i64;
        }
        // One cluster each for at most six entries, loader.conf, a temporary
        // copy of one of them, and the folders.
        self.require_free(want as u64 + 16 * cluster)
    }

    /// Refuse when the ESP has less than `want` bytes free.
    fn require_free(&self, want: u64) -> Result<()> {
        let free = recboot::esp::free_bytes(&self.target.esp)?;
        if free < want {
            return Err(refuse(format!(
                "the ESP at '{}' has {free} bytes free, but writing the boot files needs {want}; nothing was changed. \
Free space on the ESP (remove the kernel directory of a root that no longer exists, for example 'rm -r /boot/<id>-a' for a removed install), then run the command again",
                self.target.esp.display()
            )));
        }
        Ok(())
    }

    /// The size of `slot`'s boot files on the ESP, for the room check before
    /// they are replaced.
    pub fn boot_file_sizes(&self, slot: Slot) -> Result<u64> {
        let mut total = 0;
        if let Some(entry) = self.entry(Some(slot))? {
            for file in entry.boot_files() {
                total += fs::metadata(self.path(&file))
                    .with_context(|| {
                        format!(
                            "reading '{}' for the ESP room check",
                            self.path(&file).display()
                        )
                    })?
                    .len();
            }
        }
        Ok(total)
    }

    /// Give `to` the boot files `from` boots (its kernel, initramfs and
    /// options), with `to`'s own root.
    pub fn copy_slot(&self, from: Slot, to: Slot, to_uuid: &str) -> Result<()> {
        let entry = self
            .entry(Some(from))?
            .ok_or_else(|| refuse(format!("root {from} has no boot entry")))?;
        let (kernel, initrd) = entry.kernel_and_initrd();
        let kernel =
            kernel.ok_or_else(|| refuse(format!("root {from}'s entry names no kernel")))?;
        let kernel = self.path(&kernel);
        let initrd = initrd.map(|initrd| self.path(&initrd));
        self.write_slot(
            Some(to),
            to_uuid,
            &kernel,
            initrd.as_deref(),
            &entry.options(),
            true,
        )
    }

    /// Give `to` a new kernel and initramfs (an update's), booted with the
    /// kernel options `from` boots with and `to`'s own root. `from`'s entry
    /// and files are not touched; refuses when `from`'s entry loads a file
    /// from `to`'s directory.
    pub fn install_boot_files(
        &self,
        from: Slot,
        to: Slot,
        to_uuid: &str,
        kernel: &Path,
        initrd: &Path,
    ) -> Result<()> {
        let entry = self
            .entry(Some(from))?
            .ok_or_else(|| refuse(format!("root {from} has no boot entry")))?;
        let dir = format!("{}/", layout_name(&self.prefix, Some(to)));
        if let Some(shared) = entry
            .boot_files()
            .into_iter()
            .find(|file| file.to_ascii_lowercase().starts_with(&dir))
        {
            return Err(refuse(format!(
                "root {from}'s entry loads '{shared}' from root {to}'s directory on the ESP, so root {to}'s boot files cannot be replaced without changing root {from}'s"
            )));
        }
        self.write_slot(
            Some(to),
            to_uuid,
            kernel,
            Some(initrd),
            &entry.options(),
            true,
        )
    }

    /// The ESP, checked at install level (a separate vfat mount with an ESP's
    /// partition type; `type_any` skips the type), and its PARTUUID.
    pub fn partition(&self, type_any: bool) -> Result<(recboot::esp::Partition, String)> {
        let checked = recboot::esp::check(&self.target.esp, recboot::esp::Level::Install, type_any)
            .map_err(|err| {
                if recboot::is_refused(&err) {
                    refuse(format!("{err:#}"))
                } else {
                    err
                }
            })?;
        for warning in &checked.warnings {
            eprintln!("recab: warning: {warning}");
        }
        let uuid = match &checked.partition.partuuid {
            Some(uuid) => uuid.clone(),
            None => partuuid(&checked.partition.device)?,
        };
        Ok((checked.partition, uuid))
    }

    /// The PARTUUID of the booted root: the kernel command line's `root=`,
    /// or the partition mounted at an install target.
    pub fn booted_root(&self) -> Result<String> {
        match self.target.kind {
            Kind::Running => {
                let path = self.target.cmdline_path();
                let cmdline = fs::read_to_string(&path)
                    .map_err(|err| refuse(format!("cannot read '{}': {err}", path.display())))?;
                cmdline_root(&cmdline).ok_or_else(|| {
                    classified(
                        ErrorClass::StateOrDetection,
                        format!(
                            "the kernel command line names its root as '{}', not by root=PARTUUID= as recab's entries do",
                            cmdline_root_text(&cmdline).unwrap_or("nothing")
                        ),
                    )
                })
            }
            Kind::Installed => {
                let root = &self.target.root;
                let table = self.target.mount_table()?;
                let mount = table
                    .iter()
                    .rev()
                    .find(|m| m.mount_point == *root)
                    .ok_or_else(|| {
                        refuse(format!(
                            "'{}' is not a mount point; mount the installed root there",
                            root.display()
                        ))
                    })?;
                partuuid(Path::new(&mount.source))
            }
        }
    }
}

/// `source` is the very file at `dest`, so there is nothing to write.
fn same_file(source: &Path, dest: &Path) -> bool {
    fs::canonicalize(source).ok() == fs::canonicalize(dest).ok()
}

/// An entry id as its file name.
fn entry_conf(id: &str) -> String {
    if id.to_ascii_lowercase().ends_with(".conf") {
        id.to_string()
    } else {
        format!("{id}.conf")
    }
}
