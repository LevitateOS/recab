# TODO

[REQUIREMENTS.md](REQUIREMENTS.md) is the contract. This lists what is open
around REQ-10 and REQ-11 (the last common state, and `recab combine`).

## Not run on a real A/B system yet

The comparison, the refusals, `copy-when`, `other-prepare` and `combine` were
run on folders with a stand-in for Recipe. Still to run in a virtual machine,
as `cargo xtask test` scenarios:

- Root B has change Y and is booted, root A then gets change X: `boot-other`
  refuses, `combine` keeps both, and both work after the restart.
- A clash, answered for each side.
- Hand changes in a previous system: `copy` refuses.
- `combine` cut off by a power loss in each step, then run again, with the real
  `recipe replay`.
- The daily job and the copy after a good start, on systemd and on OpenRC.
- An encrypted installation, for all of the above.

## Open questions

- An older installation has no daily job until `recab install-unit`
  runs in it again. The copy after a good start works there. Should `copy`
  write the job into the other root?
- The boot menu cannot check anything. A "(older)" in an entry's title could
  hint at it, but it is only as fresh as its last write.
- `combine` cannot put a release back. Today it names the way forward: start the
  root with the release and combine there.
- What two roots changed in one file is never merged. Both sides are shown, and
  one is taken whole.
