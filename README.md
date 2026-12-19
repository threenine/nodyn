# Nodyn

Nodyn (Welsh for "a note") is a Nostr client for the COSMIC desktop on Pop!_OS. It has two parts
that share one core crate:

- a **panel applet** for mentions, replies, messages and quick posts;
- a **desktop app** for feeds, threads, profiles, messages and relay settings.

Nodyn never holds your private key. It signs only through a remote signer over NIP-46.

Status: early scaffold. The applet shows an icon and an empty popup, and the app opens a single
empty window.

## Layout

| Path | Contents |
|------|----------|
| `crates/core` | `nodyn-core`: Nostr client, signer, store and settings. No UI code. |
| `crates/applet` | `nodyn-applet`: the COSMIC panel applet (built without `wgpu`). |
| `crates/app` | `nodyn-app`: the desktop app, binary `nodyn`, single instance. |
| `resources` | `.desktop` files and icon. |

libcosmic is a git dependency pinned to one commit in the root `Cargo.toml`. `Cargo.lock` is
committed. The toolchain is pinned in `rust-toolchain.toml`.

## Build

Needs Rust through rustup (not apt), [`just`](https://github.com/casey/just), and the COSMIC build
dependencies:

```bash
sudo apt install cmake just libexpat1-dev libfontconfig-dev libfreetype-dev libxkbcommon-dev pkgconf
```

```bash
just            # release build of both binaries
just check      # clippy, warnings as errors
just run-app    # run the desktop app
sudo just install
```

If Homebrew's `pkg-config` comes first on your `PATH`, it will not find the system libraries.
Use the system one: `export PKG_CONFIG=/usr/bin/pkg-config`.

After `just install`, add Nodyn in Settings → Panel → Applets.

Build the binaries with `just` (or `cargo build -p <crate>`) rather than `cargo build --workspace`
for release: building them together unifies features, which would add `wgpu` to the applet.

## Licence

MIT. See [`LICENSE`](LICENSE).

The app bundles the Open Sans typeface (`resources/fonts/`), copyright 2010-2011 Google
Corporation, under the Apache License 2.0. See
[`resources/fonts/LICENSE-Apache-2.0`](resources/fonts/LICENSE-Apache-2.0).
