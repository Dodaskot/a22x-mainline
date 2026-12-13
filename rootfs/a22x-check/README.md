# Offline A22x RootFS dependency check

This is a read-only Linux host tool for the complete audio and IMS profile of controller revision `8b28bd2c5f0eb90b2b44b31456fe24291d89931a`. Run it against a stable, unpacked, inactive copy before considering a boot. It never runs target executables, starts a service, invokes a dynamic loader or edits the copy. No account name or subscriber data is required.

## Try the synthetic tests

Use Linux with Python 3.11 or later and the standard library. Run from a writable copy of this directory.

```sh
python3 -IB test_dependencies.py
```

The tests use temporary directories, synthetic ELF metadata and invented library versions. They exercise all ten catalogue IDs, resolution of absolute and relative links, and rejection of missing tools, foreign ABIs, incorrect loaders, unsatisfied version requirements and wrong kernel context. A successful test demonstrates the checker on these fixtures. It gives no boot or calling result.

## Check an offline copy

Set `SLOT` to an absolute, non-symlinked local directory and `IMAGE` to one of the catalogue IDs below. The tree must have no other mounts or concurrent writers. Supply the intended kernel release and full build string from independent records for the paired boot image. The launcher's build check uses both fields, including spacing. Using the host kernel values or inventing a build string invalidates the result.

```sh
python3 -IB check_dependencies.py --inactive --root "$SLOT" --image "$IMAGE" \
  --kernel-release "$KERNEL_RELEASE" --kernel-version "$KERNEL_VERSION" \
  --phase prerequisites

python3 -IB check_dependencies.py --inactive --root "$SLOT" --image "$IMAGE" \
  --kernel-release "$KERNEL_RELEASE" --kernel-version "$KERNEL_VERSION" \
  --phase installed --layout standard
```

Choose `--layout inbox` when the image includes the three additional SMS collector files. Standard deployments still need a separately verified sole collector. Add `--cs-multi` to require the exact non-linked Calls provider path and one of the three digests accepted by this controller. Without that flag the provider result is separate from ordinary readiness. An approved provider hash alone cannot establish that the matching application and user session work.

The command writes JSON to standard output. Exit 0 means `OFFLINE_PASS` for the requested scope. Exit 1 means `BLOCKED`. Invalid arguments return 2. A blocked check identifies a missing prerequisite or an unsupported layout requiring review. The inactive flag is the operator's declaration. It cannot prove a tree is unused.

| Catalogue IDs | Library root used for the audio bridge |
|---|---|
| `debian-13`, `ubuntu-24.04`, `ubuntu-26.04`, `mobian-phosh`, `mobian-plasma` | `/usr/lib/aarch64-linux-gnu/` |
| `fedora-45` | `/usr/lib64/` |
| `archlinuxarm`, `manjaro-minimal`, `manjaro-phosh`, `manjaro-plasma` | `/usr/lib/` |

## Scope of the checks

Both phases verify the declared kernel 166 contract, distribution metadata, systemd layout, command locations, AArch64 program headers, basic service presence, catalogue and ALSA metadata, the Python interpreter, PyGObject ABI and GLib, GObject and Gio typelib presence. The audited baseline uses a versioned CPython 3.12 or newer for IMS network namespace support. A custom backport needs separate qualification. The selector calls `/usr/bin/pw-dump` and the audio worker uses `/usr/bin/amixer`. A copy elsewhere on the search path does not satisfy those exact references.

The A22x sleep profile uses a plain `t2-powerd.service` in a supported system unit directory. The checker reads its direct foreground `ExecStart`, resolves either `/usr/local/bin/t2-powerd -f` or `/usr/bin/t2-powerd -f`, and checks that the selected executable has AArch64 program headers. It also checks for a nonempty `/etc/t2-powerd.conf` without reading that file. Custom service wrappers, links and multiline directives need separate review. Check overrides, enablement, policy, hooks and the broker socket on the target.

The board profile needs the MT6833 and MT6359 card definition, `HiFi.conf` and `init.conf` in `/usr/share/alsa/ucm2/MediaTek/mt6833/mt6359-sia8109/`. The `conf.d/mt6833_mt6359/mt6833-mt6359.conf` lookup must reach the card definition. The distribution supplies `ucm.conf`, `lib/card-init.conf` and `lib/ctl-remap.conf` under the same UCM root. The check verifies the file layout. Verify mixer routing and audio on the phone.

The prerequisite phase resolves the six reviewed shared objects of the reference bridge, their transitive dependencies and the version requirements among those libraries. The installed phase also reads the bridge's own ELF interpreter, direct dependency set and version requirements. It checks every requested version against the named library and validates the corresponding ELF version hashes. The tool records the number of direct libraries, distinct objects, dependency edges and requested version pairs.

The installed phase checks 23 public files in the standard layout or 26 with the collector. It checks the system unit enablement links, executable and session access where required, and the absence of an IMS directory shadowing the installed sibling. Two additional inputs complete the required 25 or 28 entries. The generated data profile is checked only for regular-file metadata. The locally built audio bridge is checked structurally. Verify both private inputs against independent approvals separately.

## Boundaries

* The scanner interprets absolute links inside the copy and refuses traversal above its root. It rejects unexpected resolved locations, linked public payloads, hard-linked content being read and changes of filesystem device. Keep bind mounts outside the copy.
* The supported baseline uses conventional directories, ELF executables, a fixed system search path and ordinary file modes. Cache-only library paths, custom loader search rules and nonstandard layouts need their own review. The checker rejects RPATH and RUNPATH in the audio dependency graph.
* Resolution of the full dependency graph is scoped to the audio bridge. The tool does not verify every relocation, CPU extension, runtime plugin, loader cache entry, command dependency or session permission. Typelib, provider catalogue and ALSA metadata checks cannot validate their contents.
* Keep the independent checks for image provenance, local driver resources, policy, conflicting service owners, untrusted overrides, the SMS queue owner and installation rollback. The tool never reads the local data profile, user home or subscriber state. It cannot establish the running kernel, IMS registration, audio behavior or power use. Hardware status remains `NOT_RUN`.
