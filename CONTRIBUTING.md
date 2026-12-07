# Contributing

Thanks for helping. Please read [docs/legal.md](docs/legal.md) before your first change; it decides what can go in this repository.

## Before you open a pull request

```sh
cargo fmt --all
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
cargo deny check
```

CI runs the same checks.

## Ground rules

- Contributions are licensed GPL-3.0-or-later. New files carry the SPDX header used in the rest of the tree.
- No firmware, ROM, key, dump or datasheet content in commits, tests, issues or pull requests. Describe what you found (an address, a register's behaviour, a protocol field) in your own words and say how you found it.
- Hardware claims need a source: a capture, a dump offset, a datasheet section, or a test on a real camera. Put it in the pull request description or in `docs/hardware.md`.
- Keep `novem-core` free of S9 specifics and keep emulation logic out of the frontends.
- Write tests for parsers and devices with synthetic data.

## Reporting bugs

Include the commit, your OS, the command you ran and the full output. If the bug involves a firmware file, give its file name, size and SHA-256, never the file.
