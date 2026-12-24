# recab Requirements

**Version:** 1.4.0

**Last Updated:** 2026-12-24

recab manages the two root filesystems of an A/B installation of LevitateOS
and AcornOS: root A and root B, two ext4 partitions. `/var` is a third,
shared, writable partition. This document is the whole contract. Nothing
outside it is part of recab.

## 1. The contract

**REQ-1. The booted root is locked.** At any moment the root that booted is
mounted read-only and its block device is set read-only. Its `/etc` is the
computer's settings (REQ-8): the initramfs mounts them over the root's own
`/etc`, which stays as the root ships it. Everything else in the root is the
system and stays locked.

**REQ-2. The other root is unlocked.** Its block device is writable and it is
mounted read-write at `/run/recab/other`. Changes to the system are made
there, by anyone with root. Recipe writes its system changes into it.

**REQ-3. Which root is locked follows only from which root booted.** Boot B
and B is locked, A unlocked; boot A and it reverses. No stored state decides
this.

**REQ-4. At installation the other root starts as a copy of the installed
system.** `recab init` copies root A to root B, writes the boot entries and
makes A the boot default. Root A's entries are plain; root B's carry the
trial option (REQ-6). The finished copy is the first base (REQ-10).
- Before it saves its record or writes anything, it checks that the
  partition given as root B is root B of this install. Structure (recpart's
  shared check, which `recsetup plan` also runs): on root A's disk, GPT type
  Linux filesystem, root A's size. Content, one of: the record on `/var`
  already names it (a retried init); no signature at all; an ext4 whose top
  level holds only an empty `lost+found`; an ext4 whose slot marker names
  slot B with root A as its other root. Anything else is refused (exit 21),
  naming what is there and the partitions that would fit. A filesystem is
  created on root B only when it was blank or the empty ext4.
  `--slot-b-erase <PARTUUID>` (exactly root B's PARTUUID) uses it whatever it
  holds; a wrong PARTUUID is refused.
- `/boot` must be the ESP: mounted, vfat, GPT type
  `c12a7328-f81f-11d2-ba4b-00a0c93ec93b` (or MBR type `0xef`).
  `--esp-type-any` accepts a vfat `/boot` of another type.
- Before it writes anything there, the ESP must have room for all init puts on
  it: each root's kernel and initramfs (one root on a mutable install), the
  loader and its fallback copy, and the entries. A file that is there already
  needs its room only while it is replaced.
- On an encrypted install root A, root B and `/var` are one LUKS2 container
  each, and the ESP is never encrypted. Root A, root B and `/var` must all be
  encrypted or all plain; a mix is refused, naming what each is. When they
  are encrypted, init requires `--disk-key` (the file recpart made), checks
  that the key opens all three containers (`cryptsetup open
  --test-passphrase --key-slot 2`), and writes it to
  `usr/lib/recab/disk.key` (0400) in root A before the copy, so root B gets
  it too. It also requires the installed initramfs to carry the unlock step
  (`# recinit-luks2-v1` in its `/init` and `usr/sbin/cryptsetup` in the
  archive), unless `--allow-initramfs-without-unlock` is given. An encrypted
  root B is opened with the disk key before it is read; a header it cannot
  open is refused with the `luksAddKey` way forward, a damaged one with the
  `luksFormat` way forward. The slot marker still names the partitions, and
  fstab names an encrypted root and `/var` by their mappings
  (`/dev/mapper/luks-<partuuid>`).
- The boot loader is recboot's (section 3): systemd-boot from the installed
  root into `EFI/<ID>/`, and into the fallback `EFI/BOOT/BOOT<ARCH>.EFI` when
  that is absent or this OS's. Another system's fallback is left as it is,
  unless `--take-fallback` moves it aside (`BOOT<ARCH>.EFI.<ID>-saved`). When
  this machine's firmware variables cannot be written and the fallback is
  another system's, init refuses before writing anything: nothing would start
  this OS. With writable variables, init writes the firmware boot entries
  (`Boot####`, this OS's loader and its previous copy) and puts them first in
  `BootOrder`, unless this machine runs its own A/B installation.

**REQ-5. "Make the other root a copy of the booted root" is one standalone
action** (`recab copy`). It overwrites the other root with a fresh copy of the
booted one, including its boot files on the ESP. It works when the other root
is stale, damaged or cannot be mounted or read at all: then its filesystem is
created anew and filled. Anything written into the other root before is gone
afterwards.
- The booted root is read as it ships, at `/run/recab/booted` (a
  non-recursive, read-only bind of `/`), never at `/`, so this computer's
  settings are never copied into a root. Before every read recab checks in
  `/proc/self/mountinfo` that it is the root's own filesystem, read-only,
  with nothing mounted below it; when nothing is mounted there it binds it
  itself, and anything else mounted there is refused by name.
- First the guard: both roots are compared with the base (REQ-10), and the
  copy refuses (exit 21) before anything is planned, removed or recreated
  when the other root has changes the booted one lacks, or when that cannot
  be ruled out: there is no base and the roots differ, or the other root
  cannot be read. What `other.json` says it holds makes no difference. It
  also refuses while a `combine` (REQ-11) or a Recipe write into that root
  did not finish. `--discard-changes` overwrites it in all these cases. A
  copy that was cut off is finished without asking.
  When it holds the previous system, the copy says first that there is no previous
  system to start afterwards.
- Then everything is read and checked before anything is written. A problem
  with the booted root, or a copy that does not fit even a new filesystem on
  the other root's partition, leaves the other root as it was. A new
  filesystem is made only when the other root cannot be mounted or read, or
  what it holds stops the copy, or `--fresh` is given. It cannot be read when
  its filesystem or disk reports the damage; a stop asked while reading, a
  file that changed meanwhile or a failure of recab itself is not that: the
  copy ends and the other root is left as it was. What it holds stops
  the copy when something in it is in the way (found when planning, or when
  writing, after which the copy is made again once on the new filesystem) or
  when the copy does not fit into it as it is but fits a new filesystem. A
  filesystem that is not this installation's ext4 (a reformatted root B
  keeps its PARTUUID, so blkid may show another type there) is never
  reformatted without `--fresh`: the copy refuses, naming what it holds and
  the way forward, before anything is removed or written.
- First of all the write rule (REQ-9): while the booted root is not the boot
  default and the other root can be started, the copy refuses (exit 21).
- Before the other root's entries go, the ESP must have room for the boot
  files (twice their size plus room for the entries): otherwise the copy
  refuses with the fact and the way forward, before anything is removed or
  written.
- The other root's three boot entries are removed before the first write and
  written back as the last step, so a copy that did not finish cannot be
  started. Running `recab copy` again finishes it. After writing them recab
  checks that both exist and load files that are on the ESP. Any failure
  after the entries were removed ends with class `partial_update` (exit 22):
  "root B is half-written and has no boot entry, so it cannot be started;
  nothing on the booted root, its entry or the boot default changed; run
  'recab copy' again: <cause>". A failure before that keeps its class.
- After the copy, the runtime policy (section 3) is applied to the other
  root and recab's own services are written there; what cannot be applied is
  a warning, not a failure. Then the copy is written as the new base (REQ-10),
  and only then the boot entries.
- Only the root filesystem is copied: every mount point of the running
  system (except the settings on `/etc`) and of the other root keeps its
  folder, and nothing below it is copied or removed.
- At the end `other.json` records that the other root holds a copy.
- `recab copy-when` says when recab makes this copy without being asked:
  - `before-change` (the default): right before the next change of a
    program. Recipe runs `recab other-prepare` before it reads the other
    root for a change. When that root is only behind (after the full
    comparison) and the booted root is the boot default, it is made a copy
    first, and the answer says that the older system is gone.
  - `days N` (1 to 365): N days after the other root became the previous
    system, or after the last copy. `recab copy --if-due` makes it: once a
    day (a systemd timer, a daily script of OpenRC's crond) and after a good
    start. It does nothing, with exit 0, unless the time has come, the
    other root is only behind and the booted root is the boot default. A
    copy that was cut off is finished by the next run.
  - `other-prepare` never copies over changes of the other root. When both
    roots changed, when that cannot be told, or in mode `days`, it says so
    and the change goes on. It refuses (exit 21) only when the next run
    would replace what the change writes: a `combine` did not finish, or a
    copy did not and may not be finished here.
- On an encrypted install the other root is opened with this root's disk
  key (`usr/lib/recab/disk.key`, `--key-slot 2`) before it is read, and
  never prompts: when the key does not open it, the copy refuses with the
  `luksAddKey` way forward. Its filesystem is made inside the open mapping,
  never over the LUKS header (a container passed as a filesystem is
  refused); the header and its keyslots stay. Its fstab names it by its
  mapping.

**REQ-6. The boot default is the root that last finished starting.**
- Starting the other root is a one-time pick: the person picks it in the boot
  menu, or `recab boot-other` sets it for the next boot.
- The trial option: an A/B entry carries `rd.emergency=reboot` only while the
  other root is the bootable boot default. The default root's entries never
  carry it; with no bootable A/B default (the default names another system's
  entry, or its files are missing) both roots' entries stay plain, so the
  entry systemd-boot falls back to keeps its emergency shell. A root that
  fails inside the initramfs on a trial (root not found, fsck failure,
  kernel and initramfs releases differ, no slot marker, no init) prints its
  error, syncs and restarts; the one-time pick is used up, so the default
  starts. Without the option the initramfs stops at its emergency shell and
  says how to start the default and how to repair the root.
- When a root finishes starting (`recab started`, run once per boot by the
  `recab-started` service, which does nothing without the root marker) on
  the boot default, its failed services are recorded as the last good start
  (`/var/lib/recab/last-good.json`): the norm later trials are judged by.
- When a root finishes starting and is not the default, its failed services
  are compared with the last good start of the default root (usable when
  its slot is the default slot and its init is this one; else the start is
  judged by finishing alone). Nothing new failed: it becomes the default in
  three durable steps (its entries lose the trial option, the default
  changes, the other root's entries get it), the baseline is written, and
  `other.json` records that the other root holds the previous system.
  Something new failed (an unreadable failed list counts as one): it is held
  back. It stays running, nothing changes and nothing restarts; the next
  start goes back to the default. The line "recab: root B finished starting,
  but X failed, which started on root A. Root B stays running until the next
  start, which goes back to root A. To keep root B, run 'recab keep'." goes to
  the journal. A service that needs hardware this computer does not have can
  hold an update back; run `recab keep` if the rest works.
- When a root did not start well (it is held back, or `started` restarts the
  machine, below), `started` writes `/var/lib/recab/fell-back.json` (0644,
  durable): which root, which one it goes back to, whether at the next start
  or by restarting now, and what newly failed. It is on disk before the
  restart is asked for. A failure to write it is a warning and never stops
  the fall back. It stays, as the last such event, until the next one
  replaces it, or until `recab keep` keeps the root it names in the same
  start.
- `recab keep` makes the booted root the default now, with the same three
  steps, whatever startup said, and ends a held-back start. It writes the
  baseline when startup has finished; while startup runs it marks the boot
  kept and `started` writes the baseline when startup ends, without judging.
  For a root held back at this start it also removes `fell-back.json`.
- When startup ends in the init's emergency state or does not finish within
  30 minutes, and the booted root is not the default, `recab started`
  restarts the machine when a root or another system's entry is set to start
  by default. With no default to go to it stays, saying "no other root or
  system is set to start by default, so the machine stays here for repair.
  'recab copy' from a working root, or start the live medium." When the
  booted root is the default, it changes nothing.
- Every boot, whatever the verdict, `recab started` puts the entries in
  order: it writes the booted root's shipped-settings entry when it has none
  (and its normal entry when only that one is left), removes a
  shipped-settings entry whose normal entry is gone, sets the trial option by
  the rule above, keeps the five newest folders in the settings'
  `set-aside/`, and runs the other root's checks (REQ-9) once.
- `/run/recab/started.json` holds this boot's verdict: `starting` while
  `started` waits, then `default`, `made_default`, `held_back`, `restarting`
  or `inconclusive`. `recab status` reads it (`startup`, `new_failures`).
- A boot from a shipped-settings entry (`recab.settings=temporary` on the
  kernel command line) is a recovery boot. There `recab started` only
  reports how startup ended (`recovery: true`, and the line "This boot uses
  the shipped settings (recovery); the boot default was not changed."). It
  does not change the boot default or the baseline, record the previous
  system, write or remove boot entries, prune `set-aside/` or restart the
  machine.
- Not covered: a kernel that hangs without panicking, before the initramfs
  runs, needs a power cycle; only a hardware watchdog would cover that.

**REQ-7. An update is a copy plus a release, started once** (`recab update`).
It runs as root, on A/B only. It installs the newest release into the other
root and picks the other root for the next boot only. Mutable installs use
`recupdate apply`. Nothing in it touches the booted root, its boot entry or
the boot default; REQ-6 decides what happens after the reboot.
- Before any program is started, it finds `recupdate` and `recipe` on
  `PATH`.
- Then `recupdate check --json` names the release to install in `available`:
  a newer one, or the booted root's own while that is only partly installed
  there (`available.unfinished` names the packages still of the release
  before; a `note` says so). Without one nothing is touched and the run ends
  with exit 0, saying so (`up_to_date: true`); `--reinstall` goes on. When
  `other.json` says the other root holds that release from an update, it was
  not changed since (flag clear, fingerprint equal) and both its entries are
  there, only step 5 runs. Otherwise the write rule (REQ-9) and a guard
  apply here, before step 1 (`--discard-changes` overrides the guard,
  `recab keep` the write rule). The guard refuses (exit 21) when the other
  root was changed by hand, holds a change of a program that Recipe will not
  write again after the update, cannot be read, or has an unfinished
  `combine` or Recipe write. A release that waits there is replaced.
- After step 1 and before step 2, it saves a faithful copy of the stored
  settings (REQ-8) as `before-<serial>`; the two newest are kept, and a
  re-run for the same serial keeps the first snapshot. The
  copy is flushed to disk before it gets its name. The
  account files are copied under the account locks: glibc's
  `/etc/.pwd.lock` (shadow-utils, LevitateOS; waited for at most 15
  seconds) and busybox's `/etc/group+`, `/etc/gshadow+`, `/etc/passwd+`
  and `/etc/shadow+` (AcornOS), which recab creates with `O_EXCL` in that
  order and removes afterwards. When one of those names stays taken for 3
  seconds, the update refuses and names the file; when no passwd, adduser,
  addgroup or deluser runs, removing it is the way forward.
- Before the other root or the ESP is written, it checks that recupdate
  fetched and verified the release (signature and manifest), and that
  `boot.tar.zst` matches the manifest's SHA-256 and holds exactly `vmlinuz`
  and `initramfs.img`. These checks write only the release cache
  (`/var/cache/recupdate/<serial>/`) and `/run/recab/boot-files/`. A failure
  here leaves the other root, its entry and the boot default as they were.
  After the fetch it checks the ESP has room for the new boot files (twice
  their size plus room for the entries): without room it refuses with the
  way forward before step 2, changing nothing.
- On an encrypted install it refuses a release whose initramfs cannot
  unlock an encrypted root (no unlock step or `cryptsetup`) before anything
  is written, unless `--allow-initramfs-without-unlock` is given: the other
  root would not boot.
- Steps:
  1. fetch (`recupdate fetch`);
  2. REQ-5's copy (with `--fresh` when given), without its boot entries. The
     base (REQ-10) is written here, so the release counts as a change of the
     other root;
  3. `recipe --system apply-release <folder>`, with the recab lock passed to
     it; then recab lists the settings that hide what the new root ships
     (`hidden_settings`) and applies the runtime policy to the other root;
  4. the other root's kernel, initramfs and entry, with the booted entry's
     kernel options;
  5. the other root's checks (REQ-9), then the one-time pick. A problem found
     ends with `partial_update`. When the firmware variables cannot be
     written here, the root is not picked: the `done` line says
     `next_boot: "choose-in-menu"` with the boot-menu way in `menu`
     (otherwise `next_boot: "picked"`).
- From step 2 until step 4 the other root has no boot entry, so it cannot be
  started. A failure there ends with class `partial_update` (exit 22): the
  booted root, its boot entry and the boot default did not change; system
  accounts the release needs may already be added to this computer's
  settings. Running `recab update` or `recab copy` again overwrites it.
- After step 3 the release's own recab writes the runtime policy and its
  services into the other root (its `install-unit`), so a release with a newer
  recab brings that one's files. When it cannot, this recab writes its own and
  says so.
- After step 4 `other.json` records that the other root holds the update
  and its serial.
- The whole run holds the recab lock.
- recab reads four environment variables: `PATH`, to find `recupdate` and
  `recipe`, `RECUPDATE_CACHE_DIR`, the folder recupdate fetches into,
  `RECAB_LOCK_FD`, a lock passed down (section 3), and `RC_SVCNAME`, by which
  `recab started` knows that OpenRC's `recab-started` service runs it (not an
  argument of the script: a root updated from 1.2 still has the old script).
  It runs both programs by the paths it found, names those paths in the step 1
  and step 3 lines, and passes them its environment unchanged. No variable
  names a program for recab.

**REQ-8. `/etc` is the computer's settings, shared by both roots.** The
installed initramfs mounts an overlay on `/etc` whose upper is
`/var/lib/recab/etc/upper`, so a setting saved on one root is there on the
other and survives every copy and update. The root's own `/etc` is what it
ships; recab reads it at `/run/recab/booted/etc`.
- recab never writes the upper while it is mounted. The next boot applies
  what `recab settings reset PATH...` (set these aside, so the root's own
  files show) and `recab settings restore NAME` (bring back saved settings,
  `before-<serial>` or `saved-<UTC time>`; the saved copy stays, so it can be
  used again, and the current ones are set aside) write into
  `requests`. `restore` asks first; without a terminal it needs `--yes`.
- `recab settings save` copies the stored upper as `saved-<UTC time>` (digits
  YYYYMMDDHHMMSS), so that a change can be given up without an update. The
  copy is made as `update`'s is (REQ-7: faithful, the account files under the
  account locks), flushed to disk before it gets its name, under the recab
  lock. A second save in the same second returns the first. The 5 newest save
  points are kept; one a pending `restore` names is never removed. Removing
  save points never touches `before-<serial>`, and `update` never removes a
  save point. On a boot whose settings are `temporary` or `locked`, and
  without a stored upper, nothing is saved: it ends with exit 0, `name` null
  and a note saying why. `--json` prints `docs/settings-saved.schema.json`
  (`schema_version`, `name`, `path`, `notes`).
- Each A/B root has a second boot entry that starts it with the settings it
  ships plus the stored account files (`recab.settings=temporary`): the way
  back when a setting breaks both roots. It is never the default and never
  the one-time pick.
- `recab status` says how this boot's settings are (`shared`, `temporary`,
  `locked` with the reason), what the boot set aside (a set-aside fstab with
  the way forward), the saved settings (`settings_saved`, and the save points
  in `settings_save_points`: `name`, `path`, `saved_at`, newest first) and the
  pending requests.
- `recab compare` and `recab update` list the settings that hide what a
  root ships: files with other content, removals, opaque folders.
- Recipe brackets its writes into the other root with `recab other-check`
  (before; refuses only by the write rule of REQ-9, marks a hand change,
  records `writing` with the command in `by`, removes the cached checks) and
  `recab other-written` (after; records the fingerprint, keeps the mark,
  clears `writing`), both under the recab lock. When `other-check` finds a
  difference while `writing` names a process that is gone, it prints "A
  Recipe write into root B was interrupted (started <time>); what it wrote
  stays; this change finishes it first." and does not mark a hand change.
- When the next boot sets a path aside and its name in the set-aside folder
  is taken, the boot uses `<name>.1`, `<name>.2`, ... and lists that name;
  it never stops the boot. `recab settings reset` drops a path below
  another requested one (that request covers it).

**REQ-9. The other root is written only while the booted root is proven.**
While the booted root is not the boot default and the other root can be
started, it is the root that starts if the booted one fails, so `copy`,
`combine`, `update` and `other-check` (every Recipe system change) refuse (exit 21),
with text by state: still starting, held back (naming the services), or
another reason. `recab keep` is the one override. `boot-other` only picks
and is allowed. Every writer of the other root holds the recab lock.
- The other root's checks, cheapest first: mounted, else `e2fsck -n` on it
  (at most 30 seconds; a timeout has its own text); its slot marker names the
  other slot, this machine's `/var` and the booted root; its `/sbin/init`
  resolves inside it to an executable file; `other.json` has no `writing` and
  no `overwriting`. A hand change is a note. Only `boot-other`, update step 5 and `started` run
  them, under the lock, and cache the result for this boot in
  `/run/recab/other-health.json`; `copy`, `update` and `other-check` remove
  that file when they begin writing. `status` only reads it
  (`other_healthy`, `other_problems`, `other_notes`).
- `boot-other` refuses when a check finds a problem, listing each with the
  way forward; `--unchecked` picks anyway. A missing entry or boot file
  still refuses: there is nothing to start. When the firmware variables
  cannot be written it fails with class `backend_unavailable` (exit 20) and
  says how to pick the root in the boot menu.
- `boot-other` also refuses (exit 21) when the other root lacks changes the
  booted one has (REQ-10, after the full comparison): it lists them and names
  `recab copy`, `recab combine` and `--older`, which starts that root all the
  same. `--older` skips only this, and `--unchecked` does not cover it. While
  the booted root is not the boot default this is a note, because going back
  is what the other root is for. The automatic way back and the boot menu
  never ask.

**REQ-10. recab knows which root changed what since they were last the
same.** The last finished copy is the base. A difference from the base
belongs to the root that has it.
- The base is `/var/lib/recab/base.json` and a manifest beside it (section
  3): the receipt, the account names, and of both roots every file with its
  kind, mode, owner, size, times, content hash, link, extended attributes,
  inode number and change time, taken after the runtime policy. It names
  roots by letter, so it stays valid when the roots swap. A file whose inode
  number and change time are as recorded is not read again; every other file
  is, so a change that keeps size and modification time is found.
- `copy`, `update` (at its copy), `combine` (at its copy) and `init` write
  it. The manifest is on disk before `base.json` names it, and a copy that
  did not finish keeps the old base. A file somebody changes in the other root
  while it is copied, after the copy was verified, is in the base as it was
  copied: the copy says so, `status` does not call it checked, and the next
  check lists it as changed by hand.
- `discarded_before` in it is when changes were last dropped with
  `--discard-changes`; every later base carries it over. Recipe does not
  write again what it recorded before that time.
- The relation is `same`, `ahead` (only the other root has changes),
  `behind` (only the booted root has), `both` or `unknown`. A change both
  roots made alike is none.
- A change is a program (by the receipts), the release (the entry `base`,
  with the programs it updated counted in it) or a file changed by hand. A
  file is not changed by hand when a program that changed explains it: it is
  as that program's receipt says, or it went with that program; a line in an
  account file is explained by the account a program brought. Never listed:
  the lines recab writes itself in the root's `/etc/fstab` (a line someone
  adds is listed), the root's marker, the runtime policy, the receipt and
  Recipe's own files, `ld.so.cache`, modification times alone, and mount
  points. Programs' files in `/usr/lib/recipe/profile` are listed as any other.
- Without a base (an installation made before recab wrote one) the relation is `same`
  when nothing differs, else `unknown`. The next copy writes a base.
- recab before 0.4.0 wrote no base. After an update it made, the relation is
  `behind` all the same, once the new root became the boot default:
  - The proof: the last record (`other.json`) is an older recab's and says that
    the booted root is an update to the release it holds; and no file or folder
    of the other root has a change time after the moment that update saved the
    settings (`etc/before-<serial>/`), which was right before it copied. Until
    the restart that root was locked, so it still is what was copied. A change
    from before the update is in both roots.
  - `started` and `keep` look at this when they record the previous system, in
    the same `stat` pass that takes the fingerprint, and note it there
    (`as_copied`). From then on `status` says `behind`.
  - The base is made from the other root the first time both roots are read:
    by `started` after its verdict is written, at the lowest priority, or
    earlier by `copy`, `changes` or `other-prepare`. Only when the fingerprint
    is still the recorded one after the read. Cut off, the next one does it.
  - Without that proof the relation stays `unknown`, and nothing is called
    `behind`: the other root was written before `started` recorded it, no
    settings were saved, the clock was behind at this start, or the record is
    another one, as on a computer that already runs the update by default.
    `recab copy` then refuses, and `--discard-changes` starts the record.
- An older recab that runs again (its root was started) leaves the base as it
  is. After a copy or update it makes, the base says nothing any more: it is
  marked `stale` and only its `discarded_before` counts.
- `recab changes` reads both roots and gives the whole answer. Four or more
  hand changes in one folder are one `files` entry with their number and
  paths. The answer is kept in `/run/recab/changes.json` until the next check
  or restart, with a mark of the other root: how many journal transactions its
  ext4 has committed since it was mounted. The mark is taken before the root is
  read, so what is written during the check counts as written after it.
- `copy`, `combine`, `other-prepare` before it copies, and `boot-other` from
  the default root never use the kept answer. They read both roots again.
  `other-prepare` and `copy --if-due` do without only when the receipts show
  a program or release of the other root's own, and then copy nothing;
  `copy --if-due` also takes a kept answer that still holds.
- `recab status` reads no root in full. `by_hand_checked: true` promises that
  `changes` names every file changed by hand: both roots were read in this
  boot (or the other root was just made a copy) and nothing was written to the
  other root since. Status syncs that root first, so a file saved a moment ago
  counts too. The kept answer is then given again.
- `by_hand_checked` is `false` after any write to the other root, whoever made
  it: a hand edit, Recipe, a new attribute, or a write that changed nothing in
  the end. It is `false` too when that cannot be told: no check this boot, the
  other root is not mounted, was mounted again since, has no journal, or its
  disk takes longer than 2 seconds to write what is in memory. Then `changes`
  gives the programs and the release from the receipts, plus the files the
  last check of this boot named; files changed by hand since are missing, so
  `same` then speaks of programs only. `recab changes` looks.
- Reading the other root is no write: recab's mount of it is `noatime`, and
  every check makes the mount at `/run/recab/other` so. Not seen: a write to
  the partition itself, past its filesystem.
- `relation_note` in `recab status` says why a relation cannot be told, with the way forward.
  `unfinished` says what did not finish in the other root: `copy` (or an
  update), `combine`, `recipe`, or null.
- `recab changes --json` also carries `status`, all that `recab status --json`
  prints, taken after the check: one call as root tells a front end
  everything. When the other root is not whole or cannot be mounted there is
  nothing to compare: the answer has `by_hand_checked: false`, the reason in
  `note` and in `relation_note` of `status`, and exit 0. An error while
  reading a root is still an error.

**REQ-11. `recab combine` brings the changes of both roots together in the
other root.** It makes that root a copy of the booted one and puts back what
only it had. The booted root is never written.
- What one root changed is taken. What both changed alike stays. What both
  changed differently is a clash, and recab never picks: the run refuses (exit 21)
  and lists them until each is answered with `--take A|B ID` (`package:NAME`
  or `file:/PATH`). `--dry-run` gives the plan, the clashes and, for small text
  files everyone may read, the lines that differ. It changes nothing. File contents are
  never merged.
- Recipe never writes over a program's file that was changed by hand, so that
  is a clash too: the other root updated, removed or installed a program, and
  the booted root has a file of it changed, removed or added by hand. It is one
  question, `package:NAME`, and both sides name such files. The other root's
  answer gives the booted root's files up in the copy, before Recipe runs; the
  booted root's answer drops the program's change. Not a question: a file in
  `/etc` changed by hand. Recipe keeps it, and puts the program's new
  version beside it as `.recipe-new`.
- It refuses without a base, and when the other root holds another release:
  a release cannot be put back into a copy. It does nothing when the booted
  root has no changes of its own.
- Before the first write it saves the plan, the other root's receipt and the
  contents of its changed files in `/var/lib/recab/combine/` (0700, files
  0600), checks each against its hash, and checks that `/var` has the room.
  Then `other.json` says `overwriting: combine`: from here the plan counts.
- Then: REQ-5's copy, without boot entries, which is the new base, so what is
  put back counts as the other root's; the saved files and removals that
  belong to no returning program; `recipe replay` for the programs, without
  recab's lock (Recipe takes it itself; recab then checks that nothing else
  wrote the root); the hand-changed files of returning programs; the boot
  entries; the record. The folder is removed last.
- Until the boot entries are written nothing can start the other root. A run that
  was stopped, cut off or failed is finished by running `recab combine`
  again, from the saved plan. A program that cannot be put back is named
  (exit 22), and `--take <booted root> package:NAME` leaves it out. `copy`,
  `update` and `other-prepare` refuse until then; `--discard-changes` of
  `copy` and `update` gives the saved plan up.

## 2. Commands

| Command | What it does |
|---|---|
| `recab status [--json]` | The booted root, the other root, where it is mounted and whether it can be started, the boot default, any one-time pick, this boot's startup verdict and the other root's cached checks. `encryption` is `luks2` on an encrypted install, else `none`. |
| `recab changes` | REQ-10: what each root has of its own since the last copy, files changed by hand included; reads only. |
| `recab copy [--discard-changes] [--fresh] [--if-due]` | REQ-5. |
| `recab copy-when [before-change \| days N]` | REQ-5: print or set when the other root is made a copy without being asked. |
| `recab combine [--dry-run] [--take A\|B ID]...` | REQ-11. |
| `recab update [--reinstall] [--discard-changes] [--fresh] [--allow-initramfs-without-unlock]` | REQ-7. |
| `recab passphrase [--recovery-key] [--stdin] [--short-passphrase]` | Change the passphrase (or, with `--recovery-key`, the recovery key) of root A, root B and `/var` together, authorized by the disk key. It asks for the current passphrase or recovery key (checked against the booted root) and the new one twice; slots are killed and re-added (authorized by the disk key in slot 2), so a run that stops half way is finished by running it again. A rerun skips partitions that already take it. On a plain install it refuses. |
| `recab settings reset PATH...` | REQ-8: at the next boot, these settings (relative to `/etc`, or absolute below it) go back to what the root ships. |
| `recab settings save` | REQ-8: save the settings as they are now, as `saved-<UTC time>`. |
| `recab settings restore NAME [--yes]` | REQ-8: at the next boot, saved settings come back: `before-<serial>` (before that update) or `saved-<UTC time>`. |
| `recab other-prepare` | Recipe, before it reads the other root for a change: REQ-5's copy when `copy-when` says so. SIGTERM and SIGINT stop it at its next safe point (exit 23). |
| `recab other-check [--pid N] [--by COMMAND]` | Recipe, before its first write into the other root: refuse by REQ-9; mark it changed by hand when it differs from the record; record `writing` with pid N (default: recab's parent process, the Recipe that runs it) and `by` (default: that process's command line). |
| `recab other-written` | Recipe, after its last write into the other root: record its fingerprint. |
| `recab boot-other [--cancel] [--unchecked] [--older]` | Pick the other root for the next boot only after its checks (REQ-9), or clear the pick. |
| `recab keep` | REQ-6: make the booted root the boot default now; ends a trial or a held-back start. |
| `recab started` | REQ-6: wait for startup; finished with nothing new failing on a root that is not the default: make it the default; something new failed: hold it back; did not finish: restart into the default when there is one. On a recovery boot (shipped settings) it only reports. |
| `recab compare [--roots RUNNING OTHER]` | How alike the two roots are, and the settings that hide what the booted root ships; reads only. With `--roots`, two system trees mounted at those paths instead of this computer's two roots. |
| `recab health` | How startup ended; reads only. |
| `recab init [--slot-b-erase PARTUUID] [--take-fallback] [--esp-type-any] [--disk-key FILE] [--allow-initramfs-without-unlock]` | Set up an installed system (REQ-4), or the one entry of a mutable install. It refuses an initramfs that is not recinit's installed init for this boot protocol. |
| `recab verify-installation` | Check an installation before the installer finishes: both roots and their boot entries with A the default, each root's slot marker, and on an encrypted install that both roots hold the same disk key, the key opens `/var` and the other root, and both fstabs name their mappings. |
| `recab install-unit` | Write the `recab-started` service, enabled, the daily job of `recab copy --if-due` (`recab-copy-due`: a systemd timer and service, or a script in `etc/periodic/daily`) and the locked root's runtime policy into a package tree. |

Global flags:

| Flag | What it does |
|---|---|
| `--json` | Print the result as JSON (below). |
| `--machine-events` | Also print `started`, `finished` and `failed` JSON lines on stderr (`docs/event.schema.json`); stdout stays the command's result. `copy`, `combine`, `changes` and `compare` add `plan`, `step`, `progress` and `output` lines. Not with `compare --roots`. |
| `--stop-on-stdin-close` | `copy`, `combine`, `update`, `changes` and `compare` stop at their next safe point when their standard input closes (how a front end stops a run through the root helper); only with `--machine-events` or `--json`. A stop fails with the `stopped` class. |

With `--json` every command prints its result as one JSON object
(`docs/*.schema.json`), except `update`, which prints JSON lines on stdout
(`docs/update.schema.json`: `step`, `note`, `hidden_settings`, `progress`
with `source`, ending in `done` or `failed` with `class` and `code`). A failure is also one JSON error on
stderr. Exit codes are stable per error class (13 permission, 20 firmware or
profile unavailable, 21 refused, 22 partly done, 23 stopped: the window that
started the change asked it to stop).

## 3. Layout

- Each root has its own `etc/fstab` (its root read-only, the shared `/var`)
  and its root marker `usr/lib/recab/immutable` (three fields):
  `<A|B> PARTUUID=<var> PARTUUID=<other root>`. `copy` writes them right for
  the root it copies into. An encrypted root's fstab names its mapping
  (`/dev/mapper/luks-<partuuid>`), never the LUKS container.
- An encrypted install keeps `usr/lib/recab/disk.key` (0400) in both roots:
  the key that opens `/var` and the other root without a passphrase. `init`
  writes it, `copy` carries it, and Recipe never touches `usr/lib/recab/`.
- The ESP is mounted private (`umask=0077`; `copy` rewrites a 1.0 root's
  `fmask=0022,dmask=0022` line). It holds systemd-boot, owned by recboot:
  `EFI/<ID>/systemd-boot<arch>.efi`, its previous copy `.previous`, and the
  fallback `EFI/BOOT/BOOT<ARCH>.EFI` when that is this OS's. recboot puts a
  newer loader from the booted root there only after a proven boot
  (`recboot refresh --after-boot`, the `recboot-refresh` service). The ESP
  further holds `loader/loader.conf`, one kernel directory per
  root (`<id>-a`, `<id>-b`) and three entries per root: `<id>-a.conf`
  (title `<OS> (root A)`, `sort-key <id>`), `<id>-a-safe.conf` (title
  `<OS> (root A, safe graphics)`, `sort-key <id>-safe`, the same kernel,
  initramfs and options plus `nomodeset` and without `quiet loglevel=3`) and `<id>-a-shipped.conf` (title
  `<OS> (root A, shipped settings)`, `sort-key <id>-shipped`, the same
  kernel, initramfs and options plus `recab.settings=temporary`). A root's
  three entries are removed together (the normal one first) and written
  together (the normal one last). The entries of A and B are the same apart
  from the root they boot, apart from the trial option `rd.emergency=reboot`
  (REQ-6).
- The boot default lives in the boot loader: loader.conf's `default` and
  systemd-boot's `LoaderEntryDefault` variable, kept naming the same entry.
  loader.conf is written first; when the firmware refuses the variable, the
  variable is removed so loader.conf decides. When the variables cannot be
  written here at all and `LoaderEntryDefault` names another entry, it still
  wins over loader.conf: changing the default then writes nothing (both keep
  naming the same entry) and ends with class `partial_update` (exit 22) and
  the way forward (make efivarfs writable,
  then `recab keep`); `started` records the start as `inconclusive`, and the
  other root's entries get the trial option only once the booted root really
  is the default. The one-time pick is
  `LoaderEntryOneShot`.
- recab's files on the shared `/var`:
  - `/var/lib/recab/installation.json`: the partitions of root A and root B.
  - `/var/lib/recab/other.json`: what the other root holds
    (`schema_version`, `slot`, `holds`: `copy`, `update`, `previous`, or
    null while it is being overwritten; `serial`, `written`, `fingerprint`,
    `changed_by_hand`, `overwriting`: `copy`, `discard` (`copy
    --discard-changes`) or `combine` from before the first write until the
    root is whole, absent otherwise; and `writing`: `{"pid": N, "since": "<RFC 3339>",
    "by": "<command>"}` while a Recipe write runs, absent otherwise; set by `other-check`,
    cleared by `other-written`, `copy`, `update` and `started`; `recorded`:
    `written` again, which an older recab does not change; and `as_copied`
    (REQ-10), absent when false). Written by recab only, under its lock, by rename, and
    read back after writing; fields it does not know are kept. The
    fingerprint is one `stat` pass over the other root's own filesystem:
    each node's path, kind, size, inode number, change time, mode and owner.
  - `/var/lib/recab/base.json` (0644): the last common state (REQ-10):
    `schema_version`, `id`, `time`, `packages` (name to `version` and
    `digest`), `release` (its serial), `discarded_before` (Unix seconds),
    and, only after an update by an older recab (REQ-10), `program` (which
    recab the updated root had) and `stale`.
    `base-<id>.json.zst` (0600) is its manifest; only the one `base.json` names
    is kept.
  - `/var/lib/recab/copy-when.json`: the setting of `recab copy-when`.
  - `/var/lib/recab/combine/` (0700): what an unfinished `combine` saved
    (REQ-11): `plan.json`, `receipt.json`, `recipe-plan.json` and `files/`.
  - `/var/lib/recab/last-good.json`: the last good start of the default
    root (`schema_version`, `slot`, `boot_id`, `init`, `failed`, `at`),
    written by `started` and `keep` under the lock.
  - `/var/lib/recab/fell-back.json` (0644): the last time a root did not
    start well (`schema_version`, `root`, `back_to`: a root, or null when the
    default is no root, `how`: `next_start` or `restarted`, `boot_id`,
    `found_at`, `failures`: the new failures, empty when none). Written by
    `started`, removed by `keep` (REQ-6), under the lock.
  - `/var/lib/recab/etc/`: the settings (REQ-8): `upper/` and `work/` (the
    overlay's), `set-aside/<boot id>/` (what a boot moved out of the upper,
    listed in `.recab-moved`), `before-<serial>/` (saved by `update`),
    `saved-<UTC time>/` (saved by `settings save`) and `requests` (lines
    `reset <path>` and `restore <name>`, applied by the next boot).
- On `/run`: `/run/recab/booted` (the bare booted root), `/run/recab/settings`
  (written by the initramfs: `shared`, `temporary` or `locked`, and a second
  line with the reason or a note), `/run/recab/boot-files/` (`update`: the
  unpacked kernel and initramfs, removed when the run ends),
`/run/recab/started.json` (this boot's startup verdict, REQ-6),
`/run/recab/other-health.json` (the other root's checks of this boot, REQ-9)
  and `/run/recab/changes.json` (the last full comparison, REQ-10). `update` reads
  the release folder recupdate fetched into (`/var/cache/recupdate/<serial>/`,
  or under `$RECUPDATE_CACHE_DIR`).
- The recab lock, `/run/lock/recab.lock`, is held by every writer of the
  other root, recab or Recipe. A holder writes `<pid> <started-at> <command>`
  into it, which a waiting process prints. It passes the lock to one child
  as descriptor 9 with `RECAB_LOCK_FD=9`; the child takes it when that
  descriptor is the lock file, closes it on exec again and never unlocks it.
- The runtime policy of a locked root, written by `install-unit` and `init`
  and applied to the other root by every `copy` and `update`: the `mtab` and
  `resolv.conf` links, the NetworkManager drop-in, and drop-ins that skip
  `systemd-remount-fs`, `systemd-update-done`, `systemd-firstboot`,
  `ldconfig` and `systemd-hwdb-update`. Files recab wrote earlier and no
  longer writes (the drop-ins for `systemd-sysusers` and `sshd-keygen@`, the
  `# recab immutable clock` block in OpenRC's `conf.d/hwclock`) are removed
  when their text is recab's, and left and named otherwise.
- recab's own services (`recab-started`, and the daily job `recab-copy-due`)
  are written by `install-unit` and, into the other root, by every `copy` and
  `update`. So a root gets a newer recab's files with the first copy or update
  after that recab arrived. No release carries them, because a mutable install
  must not have them. A root that has them beside one that does not is no
  difference: `changes` never lists what recab itself wrote there, `compare`
  lists it under `own`. A service file somebody changed is listed.
- The first root an older recab updated starts without the daily job, and it is
  locked. There `recab started`, run by its service, stays and looks once a day
  whether a copy is due (`copy-when days`) until the computer stops. In a root
  that has the job it ends when its work is done.

## 4. Boot

The installed initramfs (recinit) does REQ-1 and REQ-2 on an entry with
`recab.immutable`: it refuses `rootflags=rw`, sets the booted root's device
read-only and mounts it read-only, mounts the shared `/var` and the binds,
binds the bare root at `/run/recab/booted`, applies the settings `requests`,
sets aside or removes what always comes from the root, mounts the settings
overlay on `/etc` (only after the bind) and writes `/run/recab/settings`,
then makes the other root's device writable and mounts it read-write at
`/run/recab/other`. A problem with the settings never stops the boot: `/etc`
then stays the root's own, read-only (`locked`). Its filesystem check may take at most 60 seconds. Anything
wrong with the other root never stops the boot.

## 5. Mutable installs

A mutable install has one root and no A/B. recab is in the base of both OSes
(`/usr/bin/recab`), so a mutable install has the program too, together with
the Recab app's program; it runs nothing of it: no `recab-started` service
and no daily job (which would also do nothing without the root marker), no root marker
(`usr/lib/recab/immutable`), no `/var/lib/recab/installation.json` and no
Recab app launcher. recab decides whether a system is A/B by that marker,
never by whether `/usr/bin/recab` exists. `/etc` there is the one writable
root's, so REQ-8 does not apply.

On a mutable install every A/B command (`status`, `changes`, `copy`,
`copy-when`, `combine`, `update`, `boot-other`, `keep`, `started`, `compare` without `--roots`, `settings`,
`other-prepare`, `other-check`, `other-written`) refuses (exit 21): it says this is not an
A/B system and names the way forward: change `/etc` directly, update with
`recupdate apply`. `recab init --mode mutable` is what the installer runs to
write that root's one entry. The `update` scenario checks both modes after an
update from a published release.
