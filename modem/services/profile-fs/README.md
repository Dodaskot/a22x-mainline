# Read-only profile files

`a22x-profile-fs` accepts a directory descriptor and a caller-owned byte
buffer. The adapter opens only fixed read-only nodes relative to that
descriptor. It stores the directory descriptor and identities needed for
revalidation. It has no record cache, decoder, logging, command interface or
write permission.

| Node | Required at open | Maximum bytes including LF |
|---|---|---:|
| `State` | yes | 8,192 |
| `Head` | yes | 128 |
| `Dual` | yes | 1,600 |
| `Home` | yes | 512 |
| `Sec` | on demand | 10,999 |

The four required records need one complete read and EOF. Their byte
alphabet is ASCII letters, digits, underscore, equals, space, minus and LF.
The optional stream can arrive in parts. Only the length, final LF and EOF
are checked for that stream. Its identity is scoped to the current read.
The adapter accepts a smaller destination only when the full record fits.
A read error clears the whole destination. Success clears the unused suffix.
Consume just the returned prefix, then clear it even on a parsing error.

## Ownership and lifetime

* The production constructor requires real and effective UID zero. The
  supplied directory must be opened read-only with `O_DIRECTORY`,
  `O_NOFOLLOW` and `O_CLOEXEC`. All objects require UID and GID zero.
  The directory must deny group and other writes. Each child must be a
  distinct regular file on the same filesystem with one link and mode 0400.
* A fresh file description is opened per read, with `O_NOFOLLOW`,
  `O_NONBLOCK` and `O_CLOEXEC`. Descriptor and directory-entry identities
  are compared before and after the read. An error permanently closes
  the store. Call `close()` on an external ownership or validation failure.
* The caller verifies the root path and all ancestors. An existing directory
  descriptor continues to refer to its original directory after a rename.
  To check the current pathname, acquire another independently trusted
  descriptor and call `verify_root(&fresh)` before accepting the bytes.
  Discard and clear the caller buffer on any failure.
* The caller separately controls which observation is authorized. Ownership
  of this reader alone grants no permission to issue a request. It cannot
  cross threads or perform concurrent reads through safe Rust.

## Offline verification

Use a private synthetic temporary directory for the tests. The public
constructor is tested under the actual process credentials. Internal tests
exercise local files with the fixture's owner without changing credentials.
The AST oracle selects only the Python reader and metadata checks, backed by
an in-memory model. It emits only admission decisions to the test process.

```bash
cargo test --locked --offline -j1
cargo clippy --locked --offline --all-targets -j1 -- -D warnings
cargo build --locked --offline --release -j1
python3 -B -I tests/differential.py --pipe-decisions |
  A22X_TEST_PROFILE_POLICY=1 cargo test --locked --offline -j1 --lib \
    tests::identity_matrix_matches_the_python_contract -- --exact
```

For ARM64, load the role's `rust_arm64` environment and use
`cargo test --locked --offline --lib --tests -j1`. The same decision stream
can be replayed through the ARM64 test executable under QEMU.
