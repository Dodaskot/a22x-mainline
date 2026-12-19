# GNOME phone package checks

The Debian 13 and Ubuntu 26.04 recipes build and install into **two different
disposable arm64 containers**. A successful build alone does not publish an
artifact. The second container checks the package set, architecture, expected
version suffix, dependency consistency, ELF linkage and GLib schemas. No host
installation, UI session, modem or phone is used. Debian package compatibility
does not by itself qualify an installed Mobian system.

## Inputs and reproduction

1. Run `python3 -B packaging/a22x/ui/test_backport.py -v` without privileges.
2. Use the UI job in `.github/workflows/a22x-packages.yml` for the two container
   steps. The scripts reject host execution. A fresh cache builds the entire
   chain. Only outputs whose files match a completed cache manifest for the
   current dependency prefix go into the local APT repository.
3. Review the release in `chains/` before changing a version. Verify the SHA-256
   of its `.dsc` against the appropriate Debian or Ubuntu source index and check
   the source inputs and patch order. The builder checks that pin and every
   listed source size and SHA-256 before extraction. Increment the package
   revision for changes to a shipped build. These checks do not pin every
   container layer or distribution update, or establish bit-for-bit identity.

## Compatibility decisions

* Ubuntu ships both GTK 3 and GTK 4 Evince packages. Phosh's ticket-box needs
  GTK 3, called `libevince-gtk3-dev` there and `libevince-dev` on Debian 13.
* Debian 13 provides the Gcr 3 GIR in Phosh's existing `libgcr-3-dev`
  dependency. Pair it with `gir1.2-gcr-3` for the typelib. Ubuntu provides
  the GIR development package name virtually. Debian 13 needs the fdinfo fallback
  in phoc's wlls example when building against the Linux 6.12 headers.
* Phosh 0.59 breaks older portal packages. Phosh Mobile Settings requires its
  portal and the new GTK/libadwaita versions. Keep that stack in the optional
  UI chain. The core modem package does not depend on these backports.
* Stevia 0.59 requests libsoup 3.6.6 in Meson even though its package
  metadata does not specify the minimum. The Debian UI chain builds the
  pinned Ubuntu 26.04 update from source, including its distribution patches,
  before Stevia. The install check requires that backported runtime package.
  Ubuntu uses its distribution package.
* On Debian 13 enable the official trixie-backports main suite before
  using the artifact's `install.list`. Pass its entries unchanged to APT,
  including the six explicit `/trixie-backports` selectors for Wayland
  and XKB. GTK and phoc require Wayland 1.24 or newer. Phoc also requires
  xkbcommon 1.8 or newer. Both libxkbcommon-x11-0 and
  libxkbregistry0 must match libxkbcommon0 exactly.
  The other dependencies retain the target suite's normal priorities.
* GTK 4.22.4 requires GStreamer 1.24 upstream. For the Debian backport only,
  use the available 1.26 development package in place of Ubuntu's 1.28 build
  dependency. A changed input requirement stops the build.
* The Debian 13 portal uses the distribution's GdkPixbuf 2.42 instead of
  replacing the system's image loaders to satisfy an upstream 2.44 minimum.
  Its notification backend compiles with the 2.40 API cap. Keep the patch
  scoped to this source and revalidate it on update. This retains Debian's
  image loading behavior and does not provide the newer glycin stack.
* Both Phosh File Selector 0.2.1 and the 0.59 portal ship Cargo.lock, including
  the portal's bundled PFS project. Fetch each locked graph, compile offline,
  and reject any changed lock. The graph needs Rust 1.92 or newer. Debian uses
  trixie-backports. Ubuntu 26.04 provides the toolchain. This replaces sid-only
  Rust build packages, preserving the binary package dependencies.

The UI workflow never installs on a physical device. A separate integration
window must preserve the previous package versions, settings and histories,
test the actual shell and clients with a single modem owner, and restore the
saved package set and state on regression.

## Chatty SMS ownership

The last three Chatty patches retain the original line in v4 history, display
it in the thread and notifications, and let the user prefer a particular SMS
line. A local keyed tag identifies history rows when a SIM identifier is
available. No raw SIM or modem identifier is written to that extension.
Without a subscriber identifier, the selection and display tag last only for
the current generation. A different SIM, changed owner, changed topology,
locked modem or unavailable preferred SIM cannot authorize an automatic
fallback. MMS retains its single-modem restriction.

Run the upstream Chatty tests from a disposable checkout of 0.8.9 with the
Chatty series applied, including the history tests disabled by the Debian
packaging. Use a private test home, a memory settings backend and a private
bus. The additional test requires the built Meson target `tests/mm-account`,
compiled GLib schemas, Python D-Bus and GI modules, and a native checkout
with the opt-in `a22x-replay-bus` release test binary.

```sh
python3 -B packaging/a22x/ui/tests/test_chatty_private.py \
    "$CHATTY_BUILD" "$NATIVE_CHECKOUT"
```

The test links the actual Chatty MM, message queue, history and notification
code. It starts an isolated temporary bus, verifies the replay owner, and
exercises single and multiple origins, PIN, roaming, reuse of object paths,
service replacement, two identical incoming texts, separate notifications,
read withdrawal, explicit SMS selection, and SQLite integrity. A successful
run qualifies only this synthetic client path. Graphical interaction, audio,
radio delivery and on-device power remain separate tests.

Before trying the new packages, save the previous packages, Chatty database
including its WAL and settings. Stop Chatty before taking or restoring this
snapshot. Rolling back the executable leaves the additive history extension
readable by the newer client. Restore the complete snapshot for a full
rollback.

## Calls, Phosh and optional hardware adapters

Apply the files in each directory's `series` in order for generic MM support.
Both distribution recipes explicitly opt into the additional `series.a22x`
for Calls and Phosh. Omit the `adapters` entry for a generic build. The
additional series covers managed call waiting, USSD timing, optional call
audio routing and proximity. It is independent of origin discovery, voice
and SMS selection and history, and registration indicators.

Calls binds a new dial or USSD request to an available origin. It only starts
calls returned by its own CreateCall request. Its voice preference uses a
local salt and an identified subscription, separately from SMS and data.
An unidentified subscription can be preferred for the current session.
History stores a session token and the original display label. A stale
callback cannot silently select another SIM. Phosh reads the optional label
in the Calls D-Bus hints and can still show calls from older services.
Registration and roaming are visible even when the signal reading is stale.

For a headless client check, build Calls 51.1 and Phosh 0.59 with tests
enabled, compile their GLib schemas, and build the opt-in native replay
service. Use a disposable environment with the development dependencies
of both clients, Ninja, Xvfb, Python D-Bus and GI modules. Pass the directories
containing the Meson build outputs and the native source tree.

```sh
xvfb-run -a -s "-screen 0 1280x720x24 -extension GLX" \
    python3 -B packaging/a22x/ui/tests/test_calls_phosh_private.py \
    "$CALLS_BUILD" "$PHOSH_BUILD" "$NATIVE_CHECKOUT"
```

The test reuses the link commands for `tests/application` and
`tests/test-notification-frame`. It compiles temporary clients, isolates
both buses and user data, and checks each line through real GTK widgets,
D-Bus objects and SQLite. It tests incoming and outgoing calls, a draft
created by a different client, PIN, hotplug, service replacement and
roaming. CallAudio is intentionally absent. Audio routing, hardware sensor
behavior, on-device interaction and radio calls need separate verification.

Before an on-device trial, stop Calls and snapshot its settings and complete
records directory, including any WAL. The version 3 schema adds nullable
line columns. The version 2 client can read the original fields. A full
rollback restores the old packages, complete directory and settings together.

## Synthetic rollback check

Prepare a previous and current source tree for each app. For the previous
version use Calls 51.1 through patch 0008 and Chatty 0.8.9 through 0004.
For the current version apply the generic series. Build the Meson target
`tests/history` in both Chatty trees. Use a disposable environment with
the build dependencies of both applications, including GOM, Python,
Ninja, gsettings and glib-compile-schemas.

```sh
python3 -B packaging/a22x/ui/tests/test_ui_rollback.py \
    "$PREVIOUS_CALLS_SOURCE" "$CURRENT_CALLS_SOURCE" \
    "$PREVIOUS_CHATTY_BUILD" "$CURRENT_CHATTY_BUILD"
```

This stages two sets of history readers, writers and schemas under a
temporary prefix. Both versions use the applications' own history code.
The check saves both databases including committed WAL data, shared
memory and keyfile settings, opens the upgraded history with both
versions, rejects a corrupt snapshot, and verifies a byte-identical
restoration before opening it with the older clients. It keeps the
post-upgrade state separate throughout recovery. No system package
manager, real user database, desktop service or phone is involved.
The arm64 container install and the on-device rollback remain separate
checks. For a live rollback, save new records separately before restoring
a snapshot to avoid losing calls or messages received after the backup.
