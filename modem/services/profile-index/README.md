# A22x profile index

The library accepts one complete byte buffer and one home network code
per call. It has no dependencies, file access or shared state. Both SIMs
can use the same functions with independent inputs. The caller must pass
the complete document and detect oversize reads before truncation.

| Function | Maximum input | Result |
| --- | ---: | --- |
| `project_data(buf)` | 4 MiB | Validated UTF-8 data-only document or `None` |
| `data(buf, home)` | 4 MiB | `Indexed::Invalid`, `Absent`, `Blocked` or `Profile { kind, name }` |
| `initial(buf, home)` | 65,536 bytes | `Initial::Invalid`, `Absent` or `Pair { source, target }` |

Each home key and the query must contain five or six ASCII digits. The
parser validates every entry and rejects duplicate decoded keys at any
depth before returning a selection. APNs have 1–99 ASCII bytes. Each
dot-separated label has 1–63 alphanumeric or hyphen bytes and starts
and ends with an alphanumeric byte. Returned names use lowercase ASCII.

The data document can contain other metadata. An absent
`data_profiles_v1` object or a missing key permits local catalogue
fallback. A matching JSON null returns `Blocked`. Both `Invalid` and
`Blocked` prohibit fallback. The supported protocol strings are `ip`,
`ipv6` and `ipv4v6`, mapped to 2, 5 and 6.

An initial document must contain exactly the root key
`initial_profiles_v1`. Every entry must be a pair of different APNs,
ignoring ASCII case. A missing key in a valid map returns `Absent`.
The caller still verifies the selected source against the current data
APN and checks the target in its approved catalogue. The owner maps a
missing optional file to `Absent` and enforces no-follow and regular-file
checks. Empty documents and read errors must map to `Invalid`.

`project_data` validates the entire shared document with the same parser.
It copies only the validated top-level data object into a fresh UTF-8
wrapper. A missing section yields `{}`. Unknown fields are scanned for
syntax and duplicate decoded keys. Skipped string values require no
decoded string allocation. Wide character input uses a temporary UTF-8
buffer cleared when decoding or parsing finishes, including on errors.
The caller remains responsible for clearing its original file buffer.

## Ownership and integration

Name fields are `Cow<'a, str>`. The lifetime comes only from the input
buffer. Lowercase unescaped UTF-8 fields can be borrowed. Escaped names,
case conversion and UTF-16/32 decoding can require owned strings.
For `apn-core`, match each result by reference and pass `*kind`,
`name.as_ref()`, `source.as_ref()` and `target.as_ref()` in the
corresponding borrowed variants. Keep the results alive across the
policy call. Do not log profile names or the contents of either buffer.

## Parser boundaries

The decoder accepts UTF-8, UTF-16 and UTF-32, with or without a byte
order mark. Unknown metadata is still checked for syntax and duplicates.
The reader rejects malformed Unicode, isolated surrogate escapes and
non-JSON values such as NaN or Infinity. Its heap stack permits 32,768
levels including the root. This fixed guard replaces the Python decoder's
runtime-dependent recursion threshold. Decimal integer tokens are limited
to 4,300 digits.

## Offline verification

Run the following inside this crate with the adjacent original Python
source present.

```sh
cargo test --locked --offline -j1 -- --nocapture
cargo build --locked --offline --release --lib -j1
```

The test oracle extracts only the relevant functions and constants from
`a22x-modemd.py` and replaces their I/O with in-memory synthetic data.
It compares both results, including the distinction between absent,
blocked and invalid. Neither test code nor fixtures enter the library.
