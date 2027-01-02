# recab

recab is the safety net for a computer that an AI agent administers. Give an agent
the root tasks of an operating system and it will get something wrong one day, so
its mistakes must be undoable. The installation has two root partitions, A and B.
The one that is running is locked; the agent changes the other one, and you restart
into it. If it is broken, you go back to the root you came from. Updates and changes
you make by hand use the same net.

The net covers the system, not everything on the disk. Only the root filesystem
exists twice. Both roots share `/var`, `/home` and the settings in `/etc`: a bad
setting is undone with `recab settings`, and deleted documents only with a backup.
Apps you install for yourself live in your own store in your home folder: they need
no change to a root and no restart.

recab manages the two root filesystems of an A/B installation, root A and
root B. [REQUIREMENTS.md](REQUIREMENTS.md) is the contract. It is in the base
of every LevitateOS, EmberOS and AcornOS system. On an installation with one root
its commands for two roots refuse and name `recupdate apply` instead.

- The booted root is locked: read-only, its block device read-only. Its
  `/etc` is this computer's settings, shared by both roots and kept across
  every copy and update (`/var/lib/recab/etc/upper`).
- The other root is unlocked: writable, mounted read-write at
  `/run/recab/other`. Changes are made there.
- Boot the other root and the roles swap. Nothing else decides which is which.
- The boot default is the root that last finished starting. A root that does
  not finish starting is not booted again by default: the next boot starts
  the previous root. A root that finishes starting with a service failing
  that worked on the default root is held back: it keeps running, but the
  next start goes back, unless you run `recab keep`.

## One change, from start to finish

Root A is running and is the default.

1. `recab copy` makes root B an exact copy of root A, so the change starts from the
   system you are running now. When B has something of its own, it says what would be
   lost and asks first; `recab merge` keeps it instead. You can do this at any time,
   or not at all.
2. The agent, or you, changes root B. Root A keeps running, untouched.
3. `recab boot-other` and a restart start root B, once.
4. If B does not finish starting, the computer goes back to A. If B finishes and
   nothing newly fails, B becomes the default. B is now locked and A is unlocked.
5. Root A still holds the previous system. As long as it does, it is the way back:
   `recab boot-other` and a restart.
6. You decide when to give that up: `recab copy` makes A the same as B.
   `recab update` merges B into A before it installs a release.

If the change broke B, you are back in A: `recab copy` throws the change away and
makes B exactly A again.

## Using it

```sh
recab status          # the state of both roots, and what boots next
recab changes         # what each root has that the other lacks, hand changes included
recab copy            # make the other root an exact copy of the booted one; asks before it erases something
recab copy --yes      # the same without asking, for an agent or a script
recab copy --dry-run  # only say what it would erase
recab copy --fresh    # make the other root's filesystem anew, whatever is in it; never asks
recab merge           # copy the booted root to the other, which keeps its own changes
recab merge --dry-run # only say what that would do
recab merge --take A package:kitty  # both changed it: keep root A's
recab boot-other      # start the other root at the next boot, once
recab boot-other --cancel
recab boot-other --unchecked   # pick it although its checks found a problem
recab boot-other --older       # pick it although it lacks changes of the booted root
recab keep            # make the booted root the boot default now
recab update          # install the newest release into the other root, start it once
recab settings hidden [--root booted|other]  # list /etc files hiding what a root ships (fast)
recab settings reset ssh/sshd_config      # at the next boot, back to what the root ships
recab settings restore before-3           # at the next boot, the settings from before update 3
recab settings save                       # keep the settings as they are now, to restore later
recab enter [--read-only] [--net] [-- COMMAND]  # run /bin/bash (or /bin/sh) or a command inside /run/recab/other
```

Settings are changed in `/etc` as on any system; they apply to both roots.
`recab status` says how they are this boot. Each root has a second boot entry,
"(root A, shipped settings)", that starts it with the settings it ships: the
way back when a setting stops both roots from working. `recab compare` lists
the settings that hide what the root ships.

To change the system: write into `/run/recab/other` (Recipe does this), then
`recab boot-other` and reboot. If the other root finishes starting, it becomes
the boot default and the root you came from is now the unlocked one. If it
does not, the machine starts the previous root again on its own: a trial
entry carries `rd.emergency=reboot`, so even a failure in the initramfs
restarts. If it finishes with a service failing that worked on the previous
root, it stays running but is not made the default; `recab status` says
"held back" and names the services, and `recab keep` keeps it.
`recab boot-other` first checks the other root (filesystem, slot marker,
init, unfinished writes) and refuses on a problem. To start over from the
running system, run `recab copy --fresh`: it works whatever is in the other
root. While a copy
runs, the other root has no boot entry; if the copy stops, `recab status`
says the other root cannot be started and `recab copy` finishes it. Mount
points inside a root are left alone. If the other root ends in the emergency
state or does not finish starting within 30 minutes, `recab started` restarts
the machine into the boot default (when there is one; otherwise it stays for
repair and says so). A boot from a "shipped settings" entry is a
recovery boot: there `recab started` only reports how startup ended and
changes nothing (not the boot default, not the boot entries).

`recab compare` shows how the two roots differ. It does not read a file again
that is as the last copy left it, and says how many it did not read;
`recab compare --read-all` reads every file, which takes minutes and can also
show damage on the disk. `recab health` shows how startup ended.

## Keeping the two roots together

recab remembers what both roots were at the last copy, so it knows which root
made a change since: a program, a release, or a file changed by hand.
`recab status` says whether the other root is the same, ahead, behind, or
whether both changed; `recab changes` reads every file and lists all of it.
After that `recab status` knows the changed files too, until something is
written to the other root; then it says that they were not looked for since.

- **The other root is open.** Change it by hand or with Recipe whenever you
  like. Nothing asks and nothing refuses.
- **A copy is exact.** `recab copy` makes the other root the same as the booted
  one. When that erases something only the other root has, it lists it and asks
  once; `--yes` copies without asking. Where nobody can be asked (no terminal,
  `--json`), it changes nothing and answers with the list.
- **A merge keeps both.** `recab merge` brings over what the booted root has and
  puts back what only the other root has. Where both changed the same thing
  differently nothing is written until you say which one stays:
  `--take A package:kitty`. Of a program both roots only updated, the newer
  version stays without a question. If it is cut off, run it again.
- **One warning.** `recab boot-other` says when the other root lacks something
  the booted one has, and lists it; `--older` starts it all the same.
- **When recab cannot tell** what the other root has of its own (no copy was
  made since recab keeps track, or its list of programs is damaged), `recab
  copy` says so and asks, and `recab merge` changes nothing.

## Updates

```sh
sudo recab update          # A/B only; mutable installs use 'recupdate apply'
sudo recab update --json   # JSON lines, docs/update.schema.json
sudo recab update --reinstall   # also when the booted root already runs the newest release
```

`recab update` asks `recupdate check` for the newest release and stops when
the booted root already runs it. A release the booted root holds only in part
(the first update from 1.0 installs the new base and leaves the programs) is
not "already": the same command finishes it in the other root. When the other root already holds it from an
update and was not changed since, it only picks it. Otherwise it fetches the
release, saves the settings (`/var/lib/recab/etc/before-<serial>`), merges as
`recab merge` does, applies the release to it with Recipe
(passing it the recab lock), lists the settings that hide what the release
ships, writes its boot files, checks the other root and picks it for the next
boot, once. When the firmware variables cannot be changed, it says how to pick
the root in the boot menu instead. The booted root, its boot entry and the boot
default are not touched. The rules are REQ-7 in
[REQUIREMENTS.md](REQUIREMENTS.md).

recab finds `recupdate` and `recipe` on `PATH` before it starts anything, and
the step 1 and step 3 lines name the paths it runs. To run other copies (for a
test), put their folder first on `PATH`:

```sh
sudo env PATH=/tmp/stand-ins:/usr/sbin:/usr/bin recab update
```

## Installing

The installer runs:

```sh
recab init --root /mnt --slot-a /dev/sda2 --slot-b /dev/sda3 \
    --kernel /mnt/boot-files/vmlinuz --initrd /mnt/boot-files/initramfs.img
recab --json verify-installation --root /mnt
```

with root A mounted at `/mnt`, its ESP at `/mnt/boot` and the shared `/var`
partition at `/mnt/var`. `init` sets root A up for the locked boot (fstab,
root marker, runtime policy), copies it to root B, writes systemd-boot (through
recboot, into `EFI/<id>/`, with firmware boot entries when this machine's
variables can be written), the boot entries and their kernels, and makes A the
default. Before anything is written it checks that `/boot` is the ESP
(`--esp-type-any` accepts a vfat partition of another type) and that root B
is blank, the empty ext4 recpart made, or an earlier copy of this install
(`--slot-b-erase <PARTUUID>` uses it whatever it holds). Another system's
fallback loader `EFI/BOOT/BOOT<ARCH>.EFI` is left alone; `--take-fallback`
moves it aside.

`recab install-unit --root <tree> --init systemd|openrc` writes the
`recab-started` service, enabled, into a system; recsetup's A/B boot step runs
it on the target, before `init`. It runs `recab started` once per boot. Later
copies and updates write it into the other root, so a newer recab brings its own.

## Building

You do not need to build recab to use it: it is on every installed LevitateOS, EmberOS and AcornOS system. It works only on an installation made by their installer.

recab is part of the [LevitateOS](https://github.com/LevitateOS/LevitateOS) workspace and is built from there. You need Rust 1.93 or newer and a C compiler, on x86_64 Linux.

```sh
git clone --recurse-submodules https://github.com/LevitateOS/LevitateOS.git
cd LevitateOS
cargo build --release -p recab
./target/release/recab --help
```

## What is where

| | |
|---|---|
| `/var/lib/recab/installation.json` | the partitions of root A and root B |
| `/var/lib/recab/other.json` | what the other root holds (copy, update, previous), its fingerprint, `writing` while a Recipe write runs, and `overwriting` while a copy is unfinished, each with its process |
| `/var/lib/recab/base.json`, `base-<id>.json.zst` | what both roots were at the last copy; the second is for root only |
| `/var/lib/recab/combine/` | what an unfinished copy saved of the other root |
| `/var/lib/recab/etc/` | the settings: `upper/`, `work/`, `set-aside/`, `before-<serial>/`, `saved-<UTC time>/`, `requests` |
| `/run/recab/booted` | the booted root as it ships (read-only bind, nothing mounted in it) |
| `/run/recab/settings` | how this boot's settings are: `shared`, `temporary` or `locked` |
| `/run/lock/recab.lock` | the lock of every writer of the other root; holds `<pid> <started-at> <command>` |
| `/run/recab/boot-files/` | `update`: the release's kernel and initramfs, removed when the run ends |
| `/run/recab/started.json` | this boot's startup verdict (`starting`, `made_default`, `held_back`, ...) |
| `/run/recab/other-health.json` | the other root's checks of this boot (status reads it) |
| `/run/recab/changes.json` | the last full comparison of this boot (status reads it) |
| `/var/lib/recab/last-good.json` | the failed services of the default root's last good start |
| `/var/lib/recab/fell-back.json` | the last time a root did not start well and the machine went back to the default |
| `/var/lib/recab/fell-back-since.json` | whether that root was changed, or started well, after it |
| `/usr/lib/recab/immutable` (each root) | root marker, three fields: `<A\|B> PARTUUID=<var> PARTUUID=<other root>` |
| ESP `loader/entries/<id>-a.conf`, `<id>-b.conf` | the entry of each root, the same apart from the root and the trial option `rd.emergency=reboot` on the non-default root |
| ESP `EFI/<id>/` | systemd-boot and its previous copy, owned by recboot (`tools/recboot`) |
| ESP `loader/entries/<id>-a-shipped.conf`, `<id>-b-shipped.conf` | each root with the settings it ships (`recab.settings=temporary`) |
| ESP `<id>-a/`, `<id>-b/` | each root's kernel and initramfs |
| EFI `LoaderEntryDefault`, loader.conf `default` | the boot default |
| EFI `LoaderEntryOneShot` | the one-time pick |

## Code

| File | |
|---|---|
| `src/main.rs` | the CLI |
| `src/contract.rs`, `src/error.rs` | the JSON Schemas of `--json` output (`cargo xtask gen`), the error classes |
| `src/filesystem.rs`, `src/target.rs` | file access confined to one root, the system a run looks at, the recab lock |
| `src/booted.rs` | the bare booted root at `/run/recab/booted`, the copy boundaries |
| `src/other_record.rs` | `other.json`, the fingerprint, `other-check`, `other-written` |
| `src/base.rs`, `src/receipt.rs` | the last common state of both roots, Recipe's receipt |
| `src/changes.rs` | which root changed what: `changes`, and what `status` says of it |
| `src/copy.rs` | `copy`: what is kept, the clashes, putting it back |
| `src/version.rs` | which of two versions is certainly the newer one |
| `src/settings.rs` | the settings: status, hidden settings, saving before an update, `settings save`, `settings reset`, `settings restore` |
| `src/time.rs` | times in files (UTC) and shown to a person (local) |
| `src/ab.rs` | `status`, the plain copy, `boot-other`, `started`, `keep` |
| `src/proven.rs` | `started.json`, `last-good.json`, `fell-back.json`, the other root's checks |
| `src/states.rs`, `src/process.rs` | the one state of each root ([docs/states.md](docs/states.md)), whether a writer still runs |
| `src/slot_b.rs` | `init`'s check that root B is root B of this install |
| `src/update.rs` | `update` |
| `src/installation.rs`, `src/init.rs` | the installation record, `init`, `verify-installation` |
| `src/boot.rs`, `src/entry.rs` | the ESP, entries, loader.conf and the boot default (variables through recboot) |
| `src/other.rs` | finding, unlocking, mounting and recreating the other root |
| `src/sync.rs`, `src/inventory.rs` | the exact file-level copy |
| `src/immutable.rs`, `src/runtime.rs`, `src/fstab.rs`, `src/migrate.rs` | what a root needs for the locked boot, and built-in idempotent layout migrations |
| `src/enter.rs` | `enter`: private mount namespace inside `/run/recab/other` |
| `src/init_system.rs` | how startup ended (systemd, OpenRC) |
| `src/compare.rs` | `compare` |
| `src/stop.rs` | the safe stop and the progress lines of long runs |
| `src/package.rs`, `src/services/` | `install-unit`, the `recab-started` service |

The installed initramfs that locks and unlocks the roots at boot is recinit's
`templates/init_installed.template`.

## Known limits

- When both roots changed the same file, recab does not merge the two
  versions. It shows both and you choose which one stays.
- The boot menu does not warn when you pick a root that lacks changes of the
  other one. `recab boot-other` does.
- If a file that Recipe installed outside `/etc` was changed by hand in the
  booted root, `recab update` stops at it and names it.
- When a boot sets a path aside under a taken name (`<name>.1`, ...),
  `recab status` shows that name as if it were the path: `/etc/a.1` for
  `/etc/a`, and `/etc/upper.1` for settings moved away by a restore.

## Package

[recab.rhai](recab.rhai) is its Recipe package. The archive is the installed tree: `usr/bin/recab`, the program as LevitateOS builds it, and `usr/share/licenses/recab/` with `LICENSE-MIT`, `LICENSE-APACHE` and the build's `THIRD-PARTY-LICENSES.txt`.

## License

[MIT](LICENSE-MIT) or [Apache-2.0](LICENSE-APACHE), whichever you prefer.
