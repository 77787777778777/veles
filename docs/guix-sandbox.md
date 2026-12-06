# Goonix sandbox guest filesystems

`(veles-agent sandbox)` builds the guest filesystem used by the nspawn
backend.  `packages.nspawnRootfs` keeps the Nix package's attribute name.  Its
two logical roots are the workspace's Tcl package and goonix BusyBox;
the complete runtime closure of both is copied into the artifact's
`/gnu/store`.  No host store is shared with the guest.

The tree has `/bin -> usr/bin`, a real `/sbin`, the root account entries and
os-release metadata.  Direct package program links come from both `bin` and
`sbin`: goonix's BusyBox keeps privileged applets such as `init`, `getty` and
`ifconfig` in `sbin`, whereas the Nix package places them all in `bin`.  The
six explicit applet links `mount`, `umount`, `poweroff`, `halt`, `sync` and
`sh` are preserved.  The real `/sbin` is separate so Firecracker's init can
be installed there without following an applet link.

The name sets are otherwise the same except for two configuration choices:
Nix's BusyBox has `taskset`; goonix deliberately disables it because its
test fails in the build environment.  Goonix additionally supplies `tc`.
Neither program is used by the guest init or Tcl driver.

Store closure copying uses Guix's `populate-store`.  In-image deduplication
is not needed, so the imported module closure deliberately excludes
`(guix store deduplication)` and its Guile-Gcrypt dependency.  This removes
an unused extension from the minimal guest builder without dropping any
runtime dependency.

`checks.nspawn-rootfs` verifies the filesystem layout, metadata, every direct
program link and every reference-graph item beneath the artifact root.  It
then runs Tcl with a script path, `sh`, and each of the six applet names in a
private Bubblewrap namespace whose root is the artifact.  The host store is
not visible there.

The same checker can be built with its mutation option to remove a copied
store item.  That derivation must fail by the closure assertion naming the
missing item.  It is a mutation probe, not one of the flake's checks;
`checks.nspawn-rootfs` tests the unmutated artifact and must pass.

This does not run `systemd-nspawn` itself: that backend requires root.  A
successful check proves the copied guest programs and filesystem contract,
not a host nspawn invocation.

## Firecracker root filesystem

`packages.firecrackerRootfs` is a raw ext4 image, not a partitioned disk or
an archive.  It contains the same two-package runtime closure and guest tree,
plus the repository's `sandbox/firecracker/init.sh` as executable
`/sbin/init`.  The init mounts the volatile runtime filesystems, mounts the
per-run writable work drive, runs the safe-interp Tcl driver, and reports the
exit sentinel on the serial console.

The image follows the Nix builder's sizing policy: estimate the contents with
an inode allowance and data-block margin, round to MiB, check the filesystem,
shrink it, and add 16 MiB.  mke2fs chooses the filesystem block size.  Its
label is `veles-fc-root`; its fixed UUID is
`44444444-4444-4444-8888-888888888888`.  A Nix-specific store registration
file is not needed for the Guix runtime closure and is not fabricated.

Between two builds of the original image, the Directory Hash Seed, Last
mount time, and Last write time header fields differed.  With the directory
hash seed fixed, copied-file atime and mtime normalized, and every
e2fsprogs invocation given the same fixed UTC clock, two builds are
identical.  The fixed time is 2040-01-01, so every file in the guest image
is dated 2040, ahead of the guest clock.  `guix build --check --rounds=2`
of the image derivation must pass, twice; the shrink and slack steps are
kept.

`checks.firecracker-rootfs` runs `fsck.ext4 -n -f`, checks the label and UUID,
extracts the image with `debugfs`, verifies the complete copied closure and
init bytes/mode, checks the init's shell syntax, and runs the guest programs
with the extracted tree as a private Bubblewrap root.  A corrupted-init
mutation must be rejected by the exact-content assertion.  A closure
mutation removes the copied BusyBox item and must be rejected by the closure
assertion.  The nspawn checker retains its `#:mutate?` option; its ordinary
check derivation is unchanged by the Firecracker image-only code.

This is not a Firecracker/KVM boot test.  The separate guest kernel, virtual
block devices and serial exit protocol need their own host-scoped check.

## Firecracker guest kernel

`packages.firecrackerKernel` uses goonix's linux-libre with its standard
x86_64 configuration, not the host kernel or the Nix flake's kernel.
The ten Nix settings are forced to `y`: `VIRTIO`, `VIRTIO_PCI`,
`VIRTIO_MMIO`, `VIRTIO_MMIO_CMDLINE_DEVICES`, `VIRTIO_BLK`, `EXT4_FS`,
`SERIAL_8250`, `SERIAL_8250_CONSOLE`, `SERIO_I8042`, and `KEYBOARD_ATKBD`.
The rest of the distro-style configuration is retained.

The artifact contains the ELF `vmlinux`, stripped with `--strip-debug`, and
the built `.config` used to prove the overrides.  A missing ELF is not
replaced by `bzImage`.  `checks.firecracker-kernel` requires every option to
be `y` in that built config and checks the ELF magic.  Its mutation probe
changes the built `CONFIG_EXT4_FS=y` to `m` and must fail with the check's
`Firecracker kernel option is not built in: CONFIG_EXT4_FS` message.

These are artifact and configuration checks, not a Firecracker/KVM boot
check.  Byte identity with the Nix artifact is not expected: the linux-libre
base and the configuration differ.
