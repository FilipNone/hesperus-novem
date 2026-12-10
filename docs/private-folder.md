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
| `camera/` | | Written by the GUI: the installed flash, the SD card and a note of which folder is the card |

Subfolders are fine; the scan is recursive. Add a `README.md` in any folder for your own notes; the scan ignores it.

Outside a checkout, the GUI uses `~/.local/share/hesperus-novem` on Linux (or `$XDG_DATA_HOME/hesperus-novem`), `~/Library/Application Support/Hesperus Novem` on macOS and `%APPDATA%\Hesperus Novem` on Windows, with the same layout.

## Keys

`novem fw decrypt` and `novem fw apply` read key material from plain hex text files, never from the repository and never from a command line, so a key cannot end up in a shell history or a log. Whitespace and newlines are ignored.

| File | Length | Used by |
| --- | --- | --- |
| AES payload key | 32 hex digits, 16 bytes | `--key-file` |
| Verifying public key, `X \|\| Y` little-endian | 128 hex digits, 64 bytes | `--pubkey` |

Keep both in `private/keys/`, which git ignores. See [firmware.md](firmware.md) for what they decrypt and what they verify.

The GUI looks through every file in `private/keys/` for hex or raw bytes of the right length, and only uses a key that works on the update in hand: the AES key has to decrypt a partition to the digest in the table, and the public key has to verify the signature. A key file dropped on the install card is checked the same way and saved as `update-aes.hex` or `update-pubkey.hex`, readable only by you.

## GUI photos

The GUI draws the camera from three of Panasonic's product photos of the black S9 when it finds them in `private/photos/`:

| File | View | Size |
| --- | --- | --- |
| `rear.png` | Rear, monitor closed | 1000 x 1000 |
| `top.png` | Top, lens mount up | 2000 x 2000 |
| `rear-open.png` | Rear, monitor swung out to the left | 1500 x 540 |

The GUI's measurements fit these exact images, so it checks the sizes and falls back to a plain drawing if a file is missing or different. It finds `private/` by walking up from the working directory; set `NOVEM_PRIVATE` to use another folder. The photos are Panasonic's copyright and never go in the repository.

## GUI firmware

With no firmware anywhere, the GUI covers the camera with an install card. Drop Panasonic's ZIP on it, or pick it with Choose file. The GUI unpacks it, finds the DC-S9 update by its header, runs the same checks as `novem fw apply` and writes a 256 MiB flash image to `private/camera/flash.bin`, with `firmware.json` beside it saying which version went in. It then boots that image. If the decryption key isn't in `private/keys/` yet, the card asks for it, with a row for each key that turns green once found. Choose key files accepts several files at once, and a file holding only the signature key is kept while the card waits for the decryption key. Remove firmware in the side panel deletes both files and brings the card back.

The GUI boots whatever it finds, in this order: `--program`, then `--flash`, then `private/camera/flash.bin`, then `private/dumps/flash/*.bin`, then a `program` partition in `private/extracted/`. So an install, a flash dump or the output of `novem fw extract` is enough to boot the window with no arguments.

A file passed with `--flash` is read as a full flash image first, with the `program` partition at its flash address. If no boot table is there it is read again as a standalone `program` partition, because a dump read off the board often starts at the partition rather than at address 0. `--flash-base` gives the address of the file's first byte when you know it.

## GUI SD card

The SD card is a folder that stands for the card's root, `private/camera/sd/` unless you pick another one with Change in the side panel. The choice is kept in `private/camera/card.json`. The card shows in the side panel once firmware is running; before that, the install card is the way in. Copy update to card, or dropping a file on the window, puts the DC-S9 update from Panasonic's ZIP on the card, and lens `.plf` files too. Updates for other models are refused. The panel lists what's on the card, marks body updates for this camera, and warns when there is more than one, because the camera won't update with two on the card. Open shows the folder in your file manager, so you can also copy files in by hand. The camera sees a change a moment later, when the card goes out and back in. Files the camera writes or changes reach the folder then, and when the emulator stops. A file you edit or remove in the folder stays that way unless the camera changes it too, and nothing the camera deletes is removed from the folder. Files FAT can't hold, such as names with `?` or two names that differ only in case, stay off the card, and the panel says which.

The camera installs an update from MENU > Setup > Firmware Version > Firmware Update. The emulator doesn't run the camera's menus yet, so for now the card only holds the file until it does.

## Capture tips

- Note the firmware version installed on the camera for every dump and capture.
- For bus captures, record at least 4x the bus clock and save in a format sigrok can open.
- For flash dumps, read the chip twice and compare hashes before trusting it.
