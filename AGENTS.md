# Agent notes

Read this file first, then `docs/README.md`.

## Project

Hesperus Novem emulates the Panasonic LUMIX DC-S9 at the hardware level. License: GPL-3.0-or-later. Rust workspace, toolchain pinned in `rust-toolchain.toml`.

Prose and titles use the full name, Hesperus Novem. Code keeps the short name: crates are `novem-*`, the CLI is `novem`, and the copyright line says "Novem contributors". Repository: https://github.com/FilipNone/hesperus-novem.

## Rules

- Never commit, print in full, or paste into issues anything from `private/`: firmware, dumps, keys, datasheets, captures. Tests use synthetic data only. See `docs/legal.md`.
- Never add GPL-2.0-only code or dependencies (QEMU, Unicorn and most of MAME's drivers are GPL-2.0-only or mixed). `cargo deny check licenses` must pass.
- Every source file starts with the SPDX header:
  ```rust
  // SPDX-License-Identifier: GPL-3.0-or-later
  // Copyright (C) 2026 Novem contributors
  ```
- Hardware behaviour comes from evidence: dumps, captures, datasheets, or tests on a real camera. Record the source in `docs/hardware.md` or the commit message. Don't guess register layouts; model unknown blocks with `StubDevice` and the bus's unmapped-access log.
- Keep comments short and add them after the code is done.
- No AI co-author trailers in commits.
- Test logins, where any are needed, are `admin` / `admin`.

## Commands

```sh
cargo fmt --all
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
cargo deny check            # licenses, advisories, sources
cargo run -p novem-gui
cargo run -p novem-cli -- private
cargo test -p novem-gui --release -- --ignored snapshots   # renders the GUI to target/snapshots; needs private/photos
cargo test -p novem-gui --release -- --ignored showcase    # README images in docs/images; plain drawing, no photos
cargo test -p novem-gui --release -- --ignored install_snapshots   # install card and SD card panel to target/snapshots
```

## Where things live

- `crates/novem-core`: machine-independent pieces. No S9 knowledge here.
- `crates/novem-firmware`: file formats. No emulation here.
- `crates/novem-s9`: everything S9-specific, including the private folder layout (`src/private.rs`).
- `crates/novem-cli`, `crates/novem-gui`: frontends. Keep emulation logic out of them.
- `crates/novem-gui/src/camera/geom.rs`: every position on the body, measured on Panasonic's product photos. The photos themselves stay in `private/photos`.
