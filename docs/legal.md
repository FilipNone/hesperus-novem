# Legal and clean-room rules

This is a summary of project policy, not legal advice.

## Licence

Hesperus Novem is GPL-3.0-or-later. Every dependency must have a licence that can be combined with GPLv3; `cargo deny check licenses` enforces the allow-list in `deny.toml`.

GPL-2.0-only code can't be combined with GPLv3. That rules out copying from or linking QEMU, Unicorn, and the GPL-2.0-only parts of MAME. You can read them to understand a general technique, but write our version from scratch and don't copy code or structure.

## What never goes in the repository

- Panasonic firmware, in whole or in part, encrypted or decrypted.
- Boot ROM, flash or RAM dumps.
- Cryptographic keys recovered from hardware or firmware.
- Datasheets or documents under NDA, or text copied from them.
- Disassembly or decompiled listings of Panasonic code.

Git ignores the `private/` folder and common firmware extensions. Tests build synthetic images (see `upd::Builder`).

## What can go in

- Facts about how the hardware behaves, written in your own words: register addresses and bit meanings, protocol fields, timing.
- Format descriptions and parsers for file formats.
- Code you wrote yourself after studying the hardware.

When a fact comes from a third-party project, credit it in `docs/hardware.md` and check that project's licence. ShaoCI-Hz/lumix-fullframe-reverse is CC BY-NC 4.0, so we cite its findings and don't copy its code or text.

## Firmware and users

Users supply their own firmware from their own camera or from Panasonic's update downloads. Hesperus Novem doesn't download firmware, and nobody should share firmware in project channels.

## Trademarks

LUMIX and Panasonic are trademarks of Panasonic Holdings Corporation. Hesperus Novem uses them only to say which camera it emulates.
