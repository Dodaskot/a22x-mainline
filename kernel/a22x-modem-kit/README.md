# A22x modem build input kit

This Python library checks local build inputs and returns an immutable map for a fresh private Kbuild source directory. It supports the tcp, events and inbox layouts. It has no device, transport or process interface.

Only the verifier, synthetic tests and two table adapters belong in this directory. The owner provides the driver sources, table, local Makefile, manifest bytes, trusted approvals and reader separately. Keep every generated input map, build tree, diagnostic and output private.

## Run the standalone checks

Use Python 3.10 or later with the standard library. Run from this directory.

```sh
python3 -IB test_kit.py
```

The tests create a small synthetic layout and write its byte map to a temporary empty directory. They also check that each production layout rejects the synthetic role set. No kernel compilation takes place. The tests cannot establish the provenance or buildability of an owner's local inputs.

## Prepare a local map

The caller supplies the approved layout tag, board contract, exact table size, Makefile hash and source approval through a trusted channel independent of the candidate tree. The kernel context is an ordered pair of printable strings. The epoch is an opaque revision digest issued by the local owner. Keep subscriber and device identifiers out of that field.

```python
import kit

active = kit.recipe(
    tag,
    board=approved_board,
    table_bytes=approved_table_size,
    makefile_sha256=approved_makefile_hash,
)
auth = active.Authority(approved_epoch, tuple(approved_kernel), approved_source_hash)
inputs = {
    "Makefile": local_makefile_bytes,
    "local-table.mk": adapter_fragment_bytes,
    "service_table.S": adapter_assembly_bytes,
}
material = active.prepare(source_manifest_bytes, auth, inputs, read_local)
```

The module function `kit.prepare(source_manifest_bytes, auth, inputs, read_local, profile=active)` accepts the same inputs. `read_local(name, exact_size)` must return immutable bytes from an approved local store. Pin the store, refuse links and aliases, check file stability and enforce the requested length. The callback is called once per approved role, in ASCII order. Extra store entries are never requested. A missing, extra or renamed manifest role fails before the callback runs.

Treat `kit.Refused` as a stop. Its message is a fixed diagnostic category. Keep exception traces and local variables private. A digest only binds the bytes to the supplied approval. Independent approval and source review remain the owner's responsibility. Never obtain a trusted pin by hashing the same unreviewed candidate being checked.

## What the verifier checks

The source manifest is UTF-8 JSON with exactly five fields.

| Field | Contract |
|---|---|
| schema | `a22x-source-v1` |
| board | Exact local board contract |
| epoch | Approved revision digest |
| kernel | Two strings in the approved order |
| files | Map from a single filename to a pair of positive byte length and lowercase SHA-256 |

Approve the exact manifest bytes before use. Duplicate keys, non-finite numbers, invalid names, non-integer sizes and unknown fields are rejected. The maximum source manifest is 2 MiB. Each local input is at most 96 MiB and the manifest total is at most 512 MiB.

| Layout | Source roles | Prepared entries |
|---|---:|---:|
| tcp | 6609 | 6611 |
| events | 6612 | 6614 |
| inbox | 6613 | 6615 |

Each layout commits to the SHA-256 of all source filenames in ASCII sort order, separated by LF and terminated by one LF. Exact membership is checked before positional references to local interfaces are resolved. Neither a filename list nor the local Makefile is bundled here. A layout digest is a set commitment and can be compared against guesses. It conveys no approval of the source contents.

The local table length and hash must agree with the source manifest and two existing source declarations. The verifier never generates declarations from the supplied table. The reviewed messaging unit must already have its test fixture removed and its test flag disabled. Direct references to the excluded header in text inputs are rejected.

For a separately reviewed migration, `kit.remove_sms_fixture(source, patch, source_sha256=approved_original, patch_sha256=approved_patch, output_sha256=approved_result)` accepts four unambiguous local replacement groups. It preserves the newline count, checks the cleaned unit, verifies the approved result and checks exact reversal in memory. Keep the patch and all versions local. The clean result still requires an independent source manifest. The helper is deliberately separate from preparation.

## Cold build boundary

Have the owner create a new empty private directory for each run. Write exactly the returned filenames and bytes once with exclusive creation. Refuse an existing file or any extra entry. Do not copy previous objects, dependency files, generated headers or prior build trees into it. Pass this fresh source directory to the owner's reviewed Kbuild process.

The prepared Makefile is the approved local Makefile followed by one newline and the checked adapter fragment. The fragment supplies the absolute path of the table under the current Kbuild source directory and declares the object dependency. The assembly file requires that definition and has no fallback path. The source path must be safe for Kbuild and assembly quoting. Use a simple owner-controlled path without spaces, quotes or shell metacharacters.

## Optional release metadata check

Supply a separate release approval to `active.Authority` as its fourth argument. Call `active.verify_release(source_manifest_bytes, release_manifest_bytes, auth, outputs=approved_output_names)` with a tuple of distinct filenames. The release manifest uses `a22x-release-v1`, the same board, epoch and kernel, an output file map and a `source` field equal to the approved digest of the source manifest. The release manifest is limited to 8 KiB.

This returns immutable output metadata. The owner must independently check the actual output bytes and runtime suitability. This library neither installs nor loads outputs and grants no permission to activate a service.
