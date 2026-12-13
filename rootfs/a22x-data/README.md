# Local A22x mobile data catalogue

This standalone tool builds the `data_profiles_v1` table used by the A22x modem controller. It takes an existing IMS voice profile and two locally supplied Android-format APN catalogues. The output is a private build input for the IMS assembler. The tool does not read a SIM, modify a service or connect to a network.

## Offline tests

Use Linux with CPython 3.11 or newer. From a writable copy of this directory run

```sh
python3 -IB test_build_data.py
python3 -IB test_provider_services.py
```

The tests use generated labels and temporary files. They need no catalogue, stock package or handset.

## Build with the IMS component

Set `IMS` to the IMS source directory containing `build/assemble.py`. Use the stock package and the dexdump tool supported by that component. Set `WORK` to an existing private directory outside the repository. It must support hard links. Set `PROVIDERS` to the provider database's Android-format XML file and `CURRENT` to the current stock XML from the owner's system image. Verify their provenance independently. Both inputs must be regular UTF-8 files with an `apns` root and `apn` children.

```sh
python3 -IB "$IMS/build/assemble.py" --dexdump "$DEXDUMP" "$APK" "$WORK/voice"
python3 -IB build_data.py "$WORK/voice/media-stock.json" "$PROVIDERS" "$CURRENT" "$WORK/data.json"
python3 -IB "$IMS/build/assemble.py" --dexdump "$DEXDUMP" --data-profile "$WORK/data.json" "$APK" "$WORK/combined"
(cd "$WORK/combined" && sha256sum --check SHA256SUMS)
```

Use a new output name for every build. The generator rejects a base which already has a data index. The assembler checks every other field against its independently built profile. It also accepts a compatible older voice-only base. Keep all generated profiles, XML inputs and owner decisions private.

## Checking the original service roles

The Android export from mobile-broadband-provider-info can label a messaging profile as a default data choice. It can also omit information about which subscriptions qualify for that choice. If your provider export comes from this package, set `SERVICES` to its matching `serviceproviders.xml` and use the following build command.

```sh
python3 -IB build_data.py "$WORK/voice/media-stock.json" "$PROVIDERS" "$CURRENT" "$WORK/checked.json" --provider-services "$SERVICES"
```

The tool checks that the two exports agree on the first network ID, APN name, role mapping and presence of user and password fields. It compares all rows including duplicates. Mixing different exports can fail this check. Use the same package version for both files.

The extra check applies to automatic choices supported solely by the provider export. It requires an Internet role for the same network and name, usable without a group identifier, a secondary-provider match or explicit authentication. A choice must cover prepaid and postpaid plans. An entry without a plan restriction covers both. This tool cannot tell which plan a subscriber has.

A choice that lacks support remains in the index as `null` to prevent a local fallback from selecting it again. The report counts those cases under `provider_usage_withheld` when present. Existing conflicts stay unresolved. The check never adds a new home network. Current stock data and independently corroborated local choices retain their existing rules. Omitting `--provider-services` preserves the previous build.

## How selection works

Each key is a home network code made from the three-digit MCC and two- or three-digit MNC. Leading zeros are significant. The caller must determine the home network independently of the currently visited network.

The automatic mode considers enabled data records. A single compatible protocol and APN across the available records produces an entry. A missing protocol uses the controller's dual-stack default. The report counts inferred automatic decisions separately. A result supported by only one catalogue has weaker evidence. Identical input files are rejected. Different file contents alone do not prove independent sourcing.

Unknown restrictions, authentication requirements, MVNO conditions, transport restrictions, incompatible roaming protocols and conflicting choices block automatic selection for the affected home network. Blocked entries are explicit JSON nulls. This prevents the controller from treating them as missing keys and consulting an unrelated fallback. Rows with malformed network codes are counted separately.

## Optional local decisions

The default build has no exception list. If the owner has independently verified a working subscription profile, `SELECTION` can point to a local UTF-8 JSON object. Its keys are home network codes. Each value is an array containing exactly two strings, the protocol (`ip`, `ipv6` or `ipv4v6`) followed by the APN. Never include a subscriber identity, a login or a password. `PREVIOUS` must point to a separate earlier stock catalogue. Both options are required together.

```sh
python3 -IB build_data.py "$WORK/voice/media-stock.json" "$PROVIDERS" "$CURRENT" "$WORK/selected.json" --selection "$SELECTION" --previous "$PREVIOUS"
```

Pass the new output to the same IMS command with `--data-profile` and a new destination. A decision cannot replace a different unambiguous automatic choice. The provider catalogue and earlier stock catalogue must have exactly one eligible APN name in common. At least one matching record must support the requested protocol without credentials. A different explicit protocol blocks the selection. The owner remains responsible for confirming that the profile works on the current subscription. A home network code cannot distinguish every plan or virtual operator.

## Limits and rollback

The report contains counts and a digest of the whole output. No catalogue values are printed. Each input and the resulting profile is limited to 4 MiB. The generator refuses to replace an existing file or link. A failed input check leaves the original files unchanged. To reverse staging, discard only the newly created local output and keep the previous verified package.

Installation is separate. The controller reads the index once per process, and a manual global APN setting can take precedence across SIM changes. Keep the prior matched controller and voice package available for rollback. A successful build establishes compatibility of the data format. Radio attachment, roaming, address families, modem defaults and actual connectivity require independent tests.
