# The private folder

`private/` lives at the repository root, and git ignores it. It holds everything that can't be published: vendor firmware, dumps, keys, datasheets under NDA, and captures from your camera.

Create the layout and check what's there:

```sh
cargo run -p novem-cli -- private --init
cargo run -p novem-cli -- private
```

`novem private` lists every item, marks the ones it finds, and reads the model ID out of any UPD files. The list comes from `crates/novem-s9/src/private.rs`.

## Layout

| Folder | Priority | What to put there |
| --- | --- | --- |
| `firmware/body/` | blocker | Official DC-S9 firmware update files (`.bin`), every version you can get |
| `dumps/flash/` | blocker | Full raw dump of the boot storage chip, read off the board |
| `dumps/bootrom/` | blocker | SoC boot ROM dump, or RAM dumps of the running camera |
| `board/` | high | High-resolution photos of both sides of the main PCB and every flex board, with chip markings legible |
| `captures/uart/` | high | Serial console logs from power-on, if a debug UART is found |
| `datasheets/` | high | Datasheets for identified chips |
| `dumps/calibration/` | medium | Per-unit EEPROM or adjustment data, if it lives outside the main flash |
| `firmware/lens/` | medium | Lens firmware (`.plf`) for the lenses you own |
| `captures/lens/` | medium | Logic analyser captures of the L-mount contacts |
| `captures/usb/` | medium | USB captures (pcapng): tethering, LUMIX Lab wired, webcam, mass storage |
| `captures/wireless/` | medium | Wi-Fi and Bluetooth LE captures while pairing with LUMIX Lab or LUMIX Sync |
| `captures/display/` | medium | LCD and touch controller bus captures at power-on |
| `captures/sensor/` | medium | Image sensor control bus captures while switching modes |
| `media/` | low | JPG, RW2, MOV and MP4 files straight from the camera, and an SD card image |
| `reference/` | low | Screenshots or recordings of every menu, boot and power-off |
| `photos/` | low | Panasonic's product photos of the black S9, for the GUI (see below) |
| `manuals/` | low | Owner's manual and, if you have one, the service manual |
| `keys/` | | Any keys recovered later |
| `extracted/` | | Output of `novem fw extract` |

Subfolders are fine; the scan is recursive. Add a `README.md` in any folder for your own notes; the scan ignores it.

## Keys

`novem fw decrypt` and `novem fw apply` read key material from plain hex text files, never from the repository and never from a command line, so a key cannot end up in a shell history or a log. Whitespace and newlines are ignored.

| File | Length | Used by |
| --- | --- | --- |
| AES payload key | 32 hex digits, 16 bytes | `--key-file` |
| Verifying public key, `X \|\| Y` little-endian | 128 hex digits, 64 bytes | `--pubkey` |

Keep both in `private/keys/`, which git ignores. See [firmware.md](firmware.md) for what they decrypt and what they verify.

## GUI photos

The GUI draws the camera from three of Panasonic's product photos of the black S9 when it finds them in `private/photos/`:

| File | View | Size |
| --- | --- | --- |
| `rear.png` | Rear, monitor closed | 1000 x 1000 |
| `top.png` | Top, lens mount up | 2000 x 2000 |
| `rear-open.png` | Rear, monitor swung out to the left | 1500 x 540 |

The GUI's measurements fit these exact images, so it checks the sizes and falls back to a plain drawing if a file is missing or different. It finds `private/` by walking up from the working directory; set `NOVEM_PRIVATE` to use another folder. The photos are Panasonic's copyright and never go in the repository.

## Capture tips

- Note the firmware version installed on the camera for every dump and capture.
- For bus captures, record at least 4x the bus clock and save in a format sigrok can open.
- For flash dumps, read the chip twice and compare hashes before trusting it.
