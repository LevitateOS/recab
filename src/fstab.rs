//! Materialize the root mount reference for a reusable system slot, and make
//! the ESP private once: a vfat line for `/boot`, `/efi` or `/boot/efi` whose
//! options hold exactly what recfstab 1.0 copied (`fmask=0022` and
//! `dmask=0022`) gets `umask=0077` in their place, so the root this copy
//! writes mounts the ESP readable by root only. Other lines stay as written.
//! An encrypted root's line names its mapping (`/dev/mapper/luks-<partuuid>`),
//! the device the initramfs mounts, not the LUKS container.
use crate::error::refuse;
use anyhow::Result;

/// The root mount reference of the root with PARTUUID `uuid`: its mapping
/// when it is a LUKS container, else `PARTUUID=<uuid>`.
pub(crate) fn root_spec(uuid: &str) -> Result<String> {
    let partition = crate::other::device(uuid)?;
    if crate::luks::is_luks(&partition)? {
        Ok(crate::luks::mapper_device(uuid).display().to_string())
    } else {
        Ok(format!("PARTUUID={uuid}"))
    }
}

pub(crate) fn for_slot(machine: &str, spec: &str, fs: &str) -> Result<String> {
    let mut found_root = false;
    let lines: Vec<String> = machine
        .lines()
        .map(|line| {
            let mut fields: Vec<&str> = line.split_whitespace().collect();
            if line.trim_start().starts_with('#') {
                return line.to_string();
            }
            if let Some(private) = private_esp(&fields) {
                return private;
            }
            if fields.get(1) != Some(&"/") {
                return line.to_string();
            }
            found_root = true;
            fields[0] = spec;
            match fields.get_mut(2) {
                Some(fstype) => *fstype = fs,
                None => fields.push(fs),
            }
            fields.join("\t")
        })
        .collect();
    if !found_root {
        return Err(refuse("the running system's fstab has no entry for /"));
    }
    Ok(lines.join("\n") + "\n")
}

/// The fstab text as both roots' copies have it in common: the root line's
/// mount reference is replaced, and the 1.0 ESP options become the private
/// ones [`for_slot`] writes into the copy.
pub(crate) fn normalized(machine: &str) -> String {
    machine
        .lines()
        .map(|line| {
            let mut fields = line.split_whitespace().collect::<Vec<_>>();
            if line.trim_start().starts_with('#') {
                return line.to_string();
            }
            if let Some(private) = private_esp(&fields) {
                return private;
            }
            if fields.get(1) == Some(&"/") {
                fields[0] = "PARTUUID=<slot>";
                fields.join("\t")
            } else {
                line.to_string()
            }
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// The fstab line `fields` with `umask=0077` for the 1.0 ESP options, or
/// `None` when it is not such a line.
fn private_esp(fields: &[&str]) -> Option<String> {
    let [spec, point, "vfat", options, rest @ ..] = fields else {
        return None;
    };
    let opts: Vec<&str> = options.split(',').collect();
    if !["/boot", "/efi", "/boot/efi"].contains(point) || !opts.contains(&"fmask=0022") || !opts.contains(&"dmask=0022") {
        return None;
    }
    let mut new: Vec<&str> = opts.into_iter().filter(|o| !o.starts_with("fmask=") && !o.starts_with("dmask=")).collect();
    new.push("umask=0077");
    let joined = new.join(",");
    let mut out = vec![*spec, *point, "vfat", joined.as_str()];
    out.extend_from_slice(rest);
    Some(out.join("\t"))
}
