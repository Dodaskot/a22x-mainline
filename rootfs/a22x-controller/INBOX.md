# Optional userspace bundle with one SMS collector

Use this variant only for a new, inactive A22x image with **no existing incoming queue writer**. Follow the [standard build](README.md) to review the platform, local IMS inputs, ARM64 bridge and image prerequisites. The original 25-file builder remains available. Keep that selection if the image already has a compatible writer.

Check every launch path, including differently named units, aliases, drop-ins, wrappers and transient jobs. A previous shell collector or an existing Python reader counts as an owner. If the inventory is incomplete, stop here. The owner count is a declaration from the image builder. This tool cannot discover existing services. The directory lock only coordinates cooperating readers.

Run from this directory on Linux with Python 3.11 or later. Choose an existing private `WORK` directory outside the checkout. The selection directory must be new. Set the three digest variables from the reviewed inputs and original 25-file archive. The optional `--base-sha256` check can be omitted for a first build.

```sh
python3 -IB test_bundle_inbox.py
python3 -IB bundle_inbox.py prepare "$WORK/selection" --inactive --owner-count 0 \
  --ims "$WORK/combined" --ims-sha256 "$IMS_SHA" \
  --bridge "$BRIDGE" --bridge-sha256 "$BRIDGE_SHA" --base-sha256 "$BASE_SHA"
sha256sum "$WORK/selection/a22x-userspace-inbox.tar"
```

Record the returned `base_sha256` and `sha256` outside the selection. Compare the latter with the tar digest and set `FULL_SHA` to that reviewed value. Repeat with a different new directory to confirm reproducibility.

```sh
python3 -IB bundle_inbox.py verify "$WORK/selection" --sha256 "$FULL_SHA"
```

The tar contains all 25 original members plus the two [collector](../a22x-inbox/README.md) programs and its single service unit. Only the voice worker and ARM64 bridge have executable mode. Use the private tar as the package input for the image builder. The adjacent `rootfs/` tree is an owner-only inspection copy. Preserve the archive metadata during image integration. This step does not edit an image, add enablement links, replace a previous owner or start any service. Keep the primary-SIM spool and all local state separate. Service activation and hardware qualification remain image-specific.

## Discard an unused selection

Keep concurrent writers out of the private directory. Use the same reviewed checkout and original full digest to remove just this clean selection.

```sh
python3 -IB bundle_inbox.py rollback "$WORK/selection" --inactive --sha256 "$FULL_SHA"
```

Rollback checks both the archive and tree before deleting them. Changed or incomplete selections should be set aside for review. After import into an image, use the image builder's independently tested backup to restore the previous files, unit activation and single queue owner. Never copy or replace a live spool as part of this operation.
