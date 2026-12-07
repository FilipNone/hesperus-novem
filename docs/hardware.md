# DC-S9 hardware

Status of each block. `novem hw` prints the same list from `crates/novem-s9/src/spec.rs`; keep the two in step.

Confidence levels: **official** means Panasonic documentation says so; **reported** means reviews, teardowns or third-party firmware research say so and it still needs checking on hardware; **unknown** means nobody has published it.

## Summary

| Block | What we know | Confidence |
| --- | --- | --- |
| SoC | Venus Engine of the "L2 Technology" generation, the same engine as the S5II. Core type, clock and memory map unknown | unknown |
| DRAM | Size and type unknown | unknown |
| Boot storage | eMMC, NAND or SPI NOR, unknown | unknown |
| Image sensor | 35.6 x 23.8 mm BSI CMOS, 24.2 MP effective (6000 x 4000), 25.3 MP total, 779 phase-detect points, dual native ISO, electronic shutter only | official |
| Sensor maker | Sony Semiconductor | reported |
| Stabiliser | 5-axis sensor shift, 5 stops body, 6.5 stops with lens; also dust reduction | official |
| Body | 126 x 73.9 x 46.7 mm without protrusions | official |
| Rear LCD | 3.0 inch, 1.84M dots (960 x 640), free-angle, the only display | official |
| Touch | Capacitive touch on the LCD | official |
| Card slot | One SD, UHS-I and UHS-II | official |
| USB | Type-C, 10 Gbps, USB-PD charging and power | official |
| HDMI | Type D, 4:2:2 10-bit monitor-through | official |
| Audio | Stereo mic, 3.5 mm MIC/LINE input with plug-in power, mono speaker, no headphone socket | official |
| Wi-Fi | 2.4 GHz STA/AP 802.11b/g/n, 5 GHz STA 802.11a/n/ac, WPA3 | official |
| Bluetooth | 5.0 LE | official |
| Battery | DMW-BLK22, 2200 mAh, USB charging | official |
| Lens mount | L-Mount; lenses run ARM Cortex-M firmware | official / reported |
| Indicators | Charging/network light, self-timer/AF assist light, card access light | official |

## Controls

From the owner's manual (DVQP3138, "Names of Parts"):

- Top: mode dial, on/off switch, exposure compensation button, video rec. button, front dial around the shutter button.
- Rear: LUT, AF ON, Q, Playback, control dial with cursor buttons (Up/ISO = Fn7, Right/WB = Fn8, Down/Drive = Fn9, Left/AF mode = Fn10), MENU/SET in the centre, DISP., Cancel/Delete (Fn1).
- Front: lens release button.
- Mode dial positions, clockwise seen from above: iA, P, A, S, M, Creative Video, S&Q, C1, C2, C3. The order is checked against Panasonic's top-view product photo.

## Monitor hinges

The monitor swings out to the left on a vertical hinge at the body's edge, from 0° (closed) to 180° (flat beside the body), where it clicks into place. A second, horizontal hinge turns it through 270°: 180° one way, which takes it from facing the body to facing out when closed, or to facing the subject when swung out, and 90° the other way. Swung out, the turn clicks in where the screen faces the user, between the 180° and the 90°. It can only turn once it has swung out at least 90°, and it can only swing back in while it lies flat, facing out or facing the body. `crates/novem-s9/src/monitor.rs` models this.

Panasonic's spec sheet only says "free-angle". The angles, the two clicks and the 90° rule come from the camera's owner and still need measuring. Which way the 180° turn goes is not confirmed either; the model tilts the screen to face up on the way to facing the subject.

## Teardown notes

Kolari Vision's teardown (November 2024) shows a single main PCB reached after removing the rear panel and top plate. The rear panel connects through two ribbon cables and the main board through nine. It doesn't identify the chips. Readable photos of the board are the most useful thing we're missing; see `docs/private-folder.md`.

## Firmware side

The S9 firmware's UPD header carries the platform code `MC8259` and has 55 partitions. Compared to the S5II it has a larger `lut_data` partition, no `lut2_data`, `grid_data` or `music`, and an S9-only `dsh_adj` partition. The generation before the S5II (S1, S1H, S5) ran Linux; the S5II generation's images have no kernel or root filesystem partitions. Details in [firmware.md](firmware.md).

### Bringing the kernel up

The device tree in the `program` partition leaves `bootargs` without a console, so the kernel prints nothing. The line the emulator patches in is `novem_s9::boot::BRINGUP_CMDLINE`, and every part of it comes from the image itself or from what the kernel prints while it runs:

- `console=ttyUSI0 earlycon=mlb_usio,0xe700010` — the node the device tree calls `e700010.usio_uart`, which the kernel probes as `ttyUSI0` at MMIO `0xe700010`.
- `root=/dev/mtdblock0` with `slram=slram0,0x4012A0000,+0x00400000,slram1,0x4016A0000,+0x02060000` — the two RAM disks the root filesystem is built from, at the addresses the kernel's `slram` driver is given.
- `rdinit=/sbin/finit` — the camera's init, which the kernel then reports as `Run /sbin/init as init process`.

With that line the kernel mounts the squashfs root read-only on device 31:0 and starts init. The `bootargs` property is fixed length, so the line has to fit: it is 150 bytes, and a longer one has to drop a disk or shorten `earlycon`.

## Sources

- Panasonic DC-S9 specifications (panasonic.com spec pages) and owner's manual DVQP3138.
- Panasonic's product photos of the black DC-S9 (rear, top, rear with the monitor open): control positions, mode dial order, and the GUI's measurements.
- DPReview, "Panasonic Lumix DC-S9 in-depth review", November 2024 (LCD resolution 960 x 640).
- Kolari Vision, "Panasonic Lumix S9 Teardown and Disassembly", November 2024.
- ShaoCI-Hz/lumix-fullframe-reverse on GitHub (CC BY-NC 4.0): UPD format, cross-model partition comparison, lens firmware analysis. We use its published facts, not its code.
