<div align="center">

<img src="docs/images/logo.svg" alt="Hesperus Novem logo: the evening star seen through a nine-blade lens aperture" width="160">

# Hesperus Novem

A Panasonic LUMIX S9 emulator written in Rust. It emulates the full-frame mirrorless camera at the hardware level and boots the camera's own firmware.

[![Licence: GPL-3.0-or-later](https://img.shields.io/github/license/FilipNone/hesperus-novem)](LICENSE) [![Latest release](https://img.shields.io/github/v/release/FilipNone/hesperus-novem?include_prereleases)](https://github.com/FilipNone/hesperus-novem/releases) [![Language: Rust](https://img.shields.io/github/languages/top/FilipNone/hesperus-novem?logo=rust)](https://www.rust-lang.org)

[Showcase](#showcase) · [Features](#features) · [Installation](#installation) · [Contributing](#contributing) · [Licence](#licence)

</div>

## Showcase

<p align="center">
  <img src="docs/images/showcase-rear.png" alt="Rear and top views of the S9 body, powered on, with colour bars on the rear screen and a side panel listing the machine state, control positions and recent input events" width="800">
</p>

The camera switched on with the monitor closed and no firmware loaded, so the screen shows a test pattern. The panel on the right shows the machine state, where every control is, and the events the controls have sent.

<p align="center">
  <img src="docs/images/showcase-tilted.png" alt="The same body with the monitor swung out to the side and tilted, the test pattern drawn in perspective" width="800">
</p>

The monitor swung out and tilted. Drag it to move it, and it snaps into the same clicks as the real hinges.

These images use the plain drawing of the body. If Panasonic's product photos are in `private/photos`, the GUI draws the body from them instead. I will be adding a better solution in the future.

## Features

Hesperus Novem runs the S9's own firmware as far as live view and the menus. You bring the firmware and its decryption key from your own camera; the project ships neither. This is what works today:

- An ARMv8-A (AArch64) CPU written from scratch, with an interpreter, a translator to host code, the MMU, exceptions, the generic timer and a GICv3 interrupt controller. It runs the camera's RTOS on three cores and U-Boot and Linux 4.19 on the fourth.
- The camera's screens on the emulated monitor: the first-start prompts, live view's information screen (with no picture yet), the control panel, the quick menu and the full menu. The buttons, dials, touch screen and shutter button reach the firmware the way they do on the camera, and settings you change stick.
- The camera's clock, battery gauge and power ICs. The clock runs with emulated time, and a slider sets the battery's charge.
- An SD card, filled from a folder on your computer. The camera mounts it, counts the pictures left and writes its folders on it, and Firmware Update in the Setup menu finds an update you put there.
- Saved machine states, so `novem run` can carry on from live view instead of booting each time.
- The camera's firmware update path, in the camera's order: CRC, P-256 signature, AES decryption and a SHA-256 check of every partition, then a write into a virtual flash image. Nothing is written if a check fails.
- Firmware install in the window: drop Panasonic's ZIP on the camera, or choose it, and it unpacks, installs and boots. Later downloads go onto a virtual SD card, a folder you can pick.
- A desktop window with the S9's rear and top views. Every button, both dials, the mode dial, the power lever, the two-stage shutter button and the touch screen work with the mouse. Most of them also have a keyboard key, which you can see by hovering over the control.
- A free-angle monitor that swings out and turns on two hinges that block each other the way the real ones do. Press M to step through its positions.
- A side panel with the machine state, the position of every control, the clock, the battery, a log of input events and, once firmware is running, its serial console.
- Tools for Panasonic's UPD body firmware: header, partition table, integrity checks, extraction and decryption. Plaintext code gets an entropy map and a guess at its instruction set. PLF lens firmware is recognised but not parsed yet.
- Help for bringing up an undocumented SoC: the bus logs every access to an unmapped address, and stub devices count register reads and writes.
- `novem hw`, which lists the S9's hardware blocks and how much is known about each. Sources are in [docs/hardware.md](docs/hardware.md).

The [roadmap](docs/roadmap.md) runs from here to a camera that takes a photo and saves it to a virtual SD card.

## Installation

There are no prebuilt binaries yet, so you build from source. You need [Rust](https://rustup.rs). rustup installs the pinned toolchain on the first build. On Linux the GUI also needs the X11/Wayland and OpenGL development libraries. On Debian or Ubuntu:

```sh
sudo apt install libxcb-render0-dev libxcb-shape0-dev libxcb-xfixes0-dev libxkbcommon-dev libssl-dev
```

Build and run:

```sh
git clone https://github.com/FilipNone/hesperus-novem.git
cd hesperus-novem
cargo run --release -p novem-gui              # the camera, on screen
cargo run --release -p novem-cli -- --help    # command-line tools
```

To install both programs on your `PATH`:

```sh
cargo install --locked --path crates/novem-gui
cargo install --locked --path crates/novem-cli
```

Firmware images, flash dumps, keys, datasheets and captures go in `private/`, which git ignores. [docs/private-folder.md](docs/private-folder.md) lists what goes where.

```sh
novem private --init                         # create the private/ folder layout
novem private                                # what's there, what's missing
novem fw info private/firmware/body/<file>   # header, partitions, integrity checks
novem fw info <file> --entropy               # same, with entropy per partition
novem fw extract <file>                      # split partitions into private/extracted/
novem probe <file>                           # entropy map and CPU instruction-set guess
novem hw                                     # S9 hardware blocks and what we know about each
```

To boot the firmware, decrypt it with the key from your camera and run its `program` partition. `--console` prints the serial console:

```sh
novem fw decrypt <file> --out <dir> --key-file private/keys/<key>
novem run --program <dir>/05_program_*.bin --console
```

With a whole flash image, `--camera` boots the camera itself. This run presses its way through the first-start prompts and saves the screen and the machine at live view, with a card made from the `card` folder:

```sh
novem run --flash <flash.bin> --camera --card card --instructions 5800000000 \
  --input 1000000000:tap:menu,1700000000:tap:menu,2400000000:tap:menu,3100000000:tap:up,3800000000:tap:menu,4500000000:tap:menu,5200000000:tap:menu \
  --lcd live-view.png --save-state live-view.novem-state
```

`--load-state live-view.novem-state` carries on from there; `novem run --help` lists the other input items.

The window is simpler: start it with no firmware and drop [Panasonic's download](https://av.jpn.support.panasonic.com/support/global/cs/dsc/download/ff/dl/s9.html) on the camera, or click Choose file. The first time, it asks for the files that hold the keys: the decryption key is required, the signature key optional. On Wayland, use Choose file; dropping files needs X11, Windows or macOS for now.

It also boots an image you give it, and shows the console in its side panel:

```sh
cargo run --release -p novem-gui -- --program <dir>/05_program_*.bin
```

`--flash` takes a raw flash image instead, and `--flash-base` says where its first byte sits in flash for a dump that doesn't start at 0. With neither, the GUI boots what it installed, then looks in `private/dumps/flash` and `private/extracted`. `--cmdline` replaces the kernel command line; the default is the one that makes the shipped kernel talk to the emulated serial port.

[docs/firmware.md](docs/firmware.md) describes the update format, the key files and `novem fw apply`, which writes an update into a virtual flash image.

## Contributing

Read [CONTRIBUTING.md](CONTRIBUTING.md) and [docs/legal.md](docs/legal.md) before your first change. Nothing from `private/` may be committed, quoted in issues or used in tests, and every claim about the hardware needs a source. CI runs the same checks as these commands:

```sh
cargo fmt --all
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
cargo deny check
```

The [roadmap](docs/roadmap.md) lists the open work. Readable photos of the S9's main board or a boot log from its debug port would help most. Findings from a flash dump are welcome too, written in your own words.

| Path | Contents |
| --- | --- |
| `crates/novem-core` | Bus, memory, devices, scheduler, framebuffer, the AArch64 core |
| `crates/novem-firmware` | UPD and PLF parsers, AES, P-256, the update path, entropy, instruction-set probe |
| `crates/novem-s9` | The DC-S9: spec, controls, GIC, UARTs, boot loading, machine wiring, private folder inventory |
| `crates/novem-cli` | The `novem` command-line tool |
| `crates/novem-gui` | The `novem-gui` desktop frontend |
| `docs/` | [Architecture](docs/architecture.md), hardware and firmware notes, roadmap, legal rules |

## Licence

Hesperus Novem is free software under the GNU General Public License, version 3 or (at your option) any later version. See [LICENSE](LICENSE).

Hesperus Novem is not affiliated with or endorsed by Panasonic. LUMIX is a trademark of Panasonic Holdings Corporation, and other names belong to their owners.
