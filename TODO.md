# TODO

[REQUIREMENTS.md](REQUIREMENTS.md) is the contract. This lists what is open.

## Not run on a real A/B system yet

- `recab copy` cut off by a power loss in each step, then run again.
- `recab update` from a published release with changes in the other root.
- A copy that merges, on OpenRC and on an encrypted installation.

## Open questions

- The boot menu cannot check anything. A "(older)" in an entry's title could
  hint at it, but it is only as fresh as its last write.
- What two roots changed in one file is never merged. Both sides are shown, and
  one is taken whole.
- `recipe apply-release` refuses to replace a file outside `/etc` that was
  changed by hand in the booted root, so an update stops there.
