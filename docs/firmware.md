# Firmware

## Body firmware (UPD)

`crates/novem-firmware/src/upd.rs` parses the container Panasonic ships as a `.bin` file. The layout below is verified against the DC-S9 v2.1 image: the outer CRC-32, the signature and all 51 non-empty partition digests check out.

### Container

| Offset | Size | Field |
| --- | --- | --- |
| `0x000` | 4 | Magic `UPD\0` |
| `0x004` | 4 | Block size, 512 |
| `0x00C` | 16 | Model ID, ASCII, zero padded (`MC8259` on the S9) |
| `0x01C` | 2 | Version, BCD, `0x0210` for 2.1; the halfword after it repeats it |
| `0x024` | 4 | Build stamp, BCD `MMDDhhmm` |
| `0x038` | 4 | Offset of the inner image, `0x200` |
| `0x03C` | 4 | Size of the inner image |
| `0x040` | 4 | CRC-32 of `file[0x200 : 0x200 + inner size]` |
| `0x200` | 32 | Vendor name, `panasonic` |
| `0x220` | 64 | ECDSA P-256 signature |
| `0x2A0` | 64 | Copy of the first 64 bytes of the outer header |
| `0x2E0` | 92 each | Partition table, terminated by an all-zero entry |
| `0x200 + boot+0x00` | | Payload |

### Partition entry, 92 bytes

| Offset | Size | Field |
| --- | --- | --- |
| `+0x00` | 4 | Payload offset from the start of the inner image, container entry only |
| `+0x04` | 4 | Payload size, container entry only |
| `+0x08` | 4 | Entry count, container entry only |
| `+0x0C` | 16 | Name, zero padded |
| `+0x1C` | 4 | Size in bytes |
| `+0x20` | 4 | Destination address in the camera's flash |
| `+0x24` | 4 | Type: 2 verbatim, 3 encrypted |
| `+0x28` | 32 | SHA-256 of the plaintext |
| `+0x48` | 16 | IV, zero for type 2 |
| `+0x58` | 4 | Zero |

The first entry is named `boot` and carries the container geometry instead of a partition. The slots follow each other in table order from the payload offset, and their sizes add up to the payload size exactly, so the last slot ends on the last byte of the file.

`+0x20` is a flash address, not a file offset. Two entries of the shipped image point past the end of the file, and the verbatim partitions hash correctly at the sequential offsets but not at their `+0x20` values.

### Encryption

Type 3 payloads are AES-128-CBC with a **five-round** key schedule and the entry's IV. `crates/novem-firmware/src/aes.rs` implements AES-128 with a configurable round count, and `update.rs` uses five rounds.

The key is not in the update file and is not derived from anything in it. It lives in the camera's own flash, so every body of this model shares it. Keep it in `private/keys/` and pass it in a key file; it must never be in the repository, in a test or in a log.

### Signature

The signature covers `file[0x2A0 : 0x16B0]`, 5136 bytes: the 64-byte header copy, the whole 55-entry table and 12 bytes past it. The payload is not covered by it; the per-entry digests are what protects the payload.

Every integer is little-endian, which is what the camera's verifier expects:

- the digest is read as a little-endian integer,
- `r` and `s` are the two 32-byte halves of the signature, little-endian,
- the public key is 64 bytes of `X || Y`, each half little-endian.

`crates/novem-firmware/src/p256.rs` verifies and signs with those conventions, deriving `k` with RFC 6979 so a key and a digest always give the same signature. It has no dependencies beyond SHA-256.

### The update path

`crates/novem-firmware/src/update.rs` does what the camera's updater does, in the same order:

1. the outer CRC-32,
2. the signature over the signed range,
3. for every partition with a size: decrypt, compare the SHA-256 of the plaintext with the entry digest, then write the plaintext at the destination address.

Nothing is written until every partition has passed, so a rejected image leaves the flash buffer untouched. A bad CRC, a bad signature, a digest mismatch and a destination that does not fit in the flash image are all typed errors. Partitions with size 0 are skipped. `apply_with_progress` reports both passes, checking then writing, so the GUI can show a progress bar.

### Panasonic's download

The download is a ZIP holding one `.bin`, named for the version: `S9___V21.zip` holds `S9___V21.bin` for version 2.1. Panasonic's procedure has you unzip it, copy the `.bin` to the root of a card formatted in the camera, then choose MENU > Setup > Firmware Version > Firmware Update. The camera won't offer the update with two or more firmware files on the card. When it's done, it turns itself off and on again ([Panasonic, procedure for update](https://av.jpn.support.panasonic.com/support/global/cs/dsc/download/ff/step1.html)).

`crates/novem-firmware/src/package.rs` reads the ZIP or a bare file and returns the firmware inside, recognised by its magic rather than its name, so a renamed file or a macOS `__MACOSX` entry doesn't fool it. `crates/novem-s9/src/install.rs` picks the update whose model ID is `MC8259`, refuses other models and lens files with a message that names them, and installs it into a fresh 256 MiB flash image filled with `0xFF`, the size `novem fw apply` creates.

### The update in the camera

Traced in the emulator with firmware 2.1:

- Firmware Update looks in the card's root for `S9___V??.BIN`, the prefix coming from `eep_fix`, and takes the first match (`dsc_firmfile.c`, `0x11F173E50`). It reads only the first sector, checks the magic, the sizes and the model ID, and offers the version from header `+0x1C`. The card is read through Linux's `sdd.ko`, the FAT code is the RTOS's own. With two files on the card it still offered one.
- It refuses the version the camera already runs. The camera's version is a BCD halfword in stage 0, `0x10000` bytes into the first image of the program partition's boot table (flash `0x90200` in 2.1): `+0` is the one Firmware Version shows, `+8` the one the updater compares (`0x11C9F0280`). Nothing checks them at boot.
- After Yes it reads the whole file into DRAM and checks the CRC, the signature and the digests in software (`0x11CB2D090`). It asks the sub-microcontroller for its board ID and version with command `0x03` (`0x11CB2E8D0`): the board has to be `0x0F`, and a version other than the one in the `usbcharge` partition makes it update the controller first.
- It then writes everything itself. `loader1` goes to the four raw blocks, a new MBR puts partition 0 at sector `0x100` and partition 1 at `0x78000`, and the rest goes through the FTL. Settings partitions (`eep_*`, `history`, `lens_hist`, `wifi_info`, `menu_save`) are merged with what the camera holds rather than replaced, and `lut_data`, which the camera builds at run time, is left as it is.
- It ends with a chip reset with reason `{0x100, 0, 0, 0}` through stage 0's `0x10F93C8A0`, so the camera starts again without turning off.

Only 2.1 can be downloaded, and the camera won't install the version it runs, so the emulator tests the update by lowering the installed version in a copy of the flash first (`novem fw version --set`). The file and its checks stay as they are. `crates/novem-s9/tests/firmware_update.rs` boots that copy with the file on a card, goes through the first-start prompts and the menu like a user, and waits for the camera to write 2.10 back. Every partition except the ones it merges or leaves alone then matches a fresh `novem fw apply`, and the result boots. Each run takes about two minutes, a minute of it the update itself.

### What's in an S9 image

55 entries: 42 encrypted, 13 verbatim and 4 with size 0 (`boot`, `loader2`, `loader3`, `storage`). The nine non-empty verbatim partitions are filler, all zeros except `menu_save` and `mbr_dummy_d`, which are `0xFF`. The destination addresses tile `0x0` to `0xA5E0000`, with gaps for alignment; `loader1` is at `0x0` and the 44.75 MiB `program` at `0x80000`.

### Still unknown

- The outer header fields at `+0x20`, `+0x2C` and `+0x34`.
- The first entry of the boot table inside the `program` partition: its third and fourth fields do not repeat the way the other entries do.

## Lens firmware (PLF)

L-mount lens firmware starts with `LENS-UPDATE-FILE-SOF:` and has a `LENS-UPDATE-FILE-EOH:` marker at the end of the header. Panasonic, Sigma, Leica and Samyang use the same container. Unlike body firmware it is plaintext ARM Cortex-M Thumb code, loaded at `0x08000000`. That makes the lens side the easiest part of the system to emulate for real, once the body-lens protocol is captured.

`crates/novem-firmware/src/plf.rs` only finds the two markers so far. The header fields still need mapping.

## Tools

```sh
novem fw info <file> [--entropy] [--json]
novem fw extract <file> --partition boot --partition loader1
novem fw decrypt <file> --out <dir> --key-file <path>
novem fw apply <file> --flash <path> --key-file <path> --pubkey <path> [--dry-run]
novem fw version <flash> [--set 2.0]
novem run --camera --flash <flash> --card <dir> ... --save-flash <out.bin>
novem probe <file> --offset 0x80000 --length 0x100000
```

`novem fw info` prints the destination address, the type, the IV and the digest state of every partition, and reports the outer CRC and any layout problem. `--entropy` adds a per-partition entropy figure.

`novem fw decrypt` writes every partition's plaintext as `<index>_<name>_<size>.bin` plus a `manifest.json` with the SHA-256 of each file. It refuses an image with encrypted partitions unless it is given a key.

`novem fw apply` verifies an update and writes it into a raw flash image, creating the file at 256 MiB filled with `0xFF` if it does not exist. `--dry-run` runs every check and prints the report without touching the file. The signature check needs `--pubkey`; `--no-verify-signature` skips it and leaves the per-partition digests in place.

`novem fw version` prints the version an installed flash image reports, and `--set` changes it in place. `novem run --save-flash` writes the emulated flash chip out after a run as an installed flash image, with everything the camera wrote, laid out by the MBR the camera left. It can be compared with `novem fw apply`'s output or booted again.

The update test needs `private/camera/flash.bin` and the same version's file in `private/firmware/body`:

```sh
cargo test -p novem-s9 --release --test firmware_update -- --ignored --nocapture
```

It works on copies and leaves its screens in `target/firmware-update`.

Key files are plain hex text, whitespace and newlines ignored: 32 hex digits for the AES key, 128 for the public key.
