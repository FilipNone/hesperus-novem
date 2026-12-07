# Architecture

## Crates

```
novem-gui ─┐
           ├─> novem-s9 ─┬─> novem-core
novem-cli ─┘             └─> novem-firmware
```

`novem-core` has the parts every machine needs and knows nothing about cameras:

- `Bus` maps address ranges to `Memory` (RAM or ROM) or to a `Device`. Regions can't overlap. Accesses are little-endian and 1, 2, 4 or 8 bytes wide.
- `UnmappedPolicy::Log` makes unmapped reads return 0 and drops unmapped writes, while recording the address, size, count and last value written. This is how we bring up an undocumented SoC: run the firmware, read the log, and work out which peripherals it touches. `UnmappedPolicy::Fault` turns the same accesses into errors once the map is known.
- `StubDevice` stands in for a peripheral we don't understand. It latches writes, returns them on read, and counts accesses per offset, which makes polling loops easy to spot.
- `Cpu` is the interface a CPU core implements: `reset`, `step` (returns cycles), `pc`, `set_irq_line`. `aarch64::Aarch64` implements it as an ARMv8-A interpreter, enough to boot the S9's U-Boot and Linux kernel.
- `Scheduler` is a cycle-based event queue. Events due on the same cycle fire in the order they were scheduled, which keeps runs deterministic.
- `Framebuffer` is an RGBA8 image used for the LCD and, later, HDMI.

`novem-firmware` parses files and doesn't emulate anything: the UPD body firmware container, the PLF lens firmware container, Shannon entropy, and a heuristic that guesses an instruction set from a plaintext blob.

`novem-s9` is the DC-S9 itself. `spec` holds published facts and the component inventory, `controls` models every button and dial on the body, `monitor` models the free-angle monitor's two hinges and how they block each other, `machine` wires bus, CPU, scheduler, input and LCD together, and `private` knows the layout of the `private/` folder.

The frontends turn user input into `InputEvent`s and draw what the machine publishes. The CLI steps the machine itself. The GUI hands the machine to an emulation thread and only reads what that thread publishes, so a slow boot never freezes the window.

The GUI shows the rear view above the top view at one scale, with the x axis shared. Positions come from Panasonic's product photos, measured in pixels and converted to millimetres (`crates/novem-gui/src/camera/geom.rs`). When the photos are in `private/photos`, the GUI draws the body from them and moves only the parts that move: buttons, dials, the power lever and the monitor, which is a 3D panel projected into both views. Without the photos it draws a plain body from the same measurements.

`cargo test -p novem-gui --release -- --ignored snapshots` renders the GUI on the CPU into `target/snapshots`, in each monitor pose. In the poses the photos show (monitor closed, and swung out flat), the rendering matches the photos except where the logos were removed. `cargo test -p novem-gui --release -- --ignored showcase` renders the plain body into `docs/images` for the README; it doesn't need the photos. `cargo test -p novem-gui --release -- --ignored firmware_boot` boots a real image through the whole GUI and writes the result to `target/snapshots`. It boots what `NOVEM_FIRMWARE` points at, a flash image or a `program` partition, or else whatever the GUI would find in `private/`, and is skipped when there's nothing.

## Booting firmware in the window

With an image given on the command line or found in `private/camera`, `private/dumps/flash` or `private/extracted`, the GUI loads it, powers the camera on and starts the emulator thread. `crates/novem-gui/src/firmware.rs` tries the two layouts we know how to boot, a raw flash image and a standalone `program` partition, and reports which one it used in the panel. A file with no boot table where the flash layout puts one is tried again as a partition, because a dump read off the board often starts at the partition.

The thread owns the machine outright. Input arrives on a channel and everything drawn comes from a snapshot the thread refreshes thirty times a second: machine status, the LCD and the serial console. The window keeps its own copy of the input state, so drawing the body never waits for the machine.

The device tree's own `bootargs` leave the kernel's console silent, so the GUI patches in `novem_s9::boot::BRINGUP_CMDLINE` unless `--cmdline` says otherwise. That line also names the two RAM disks the root filesystem needs.

## Installing firmware and the SD card

`novem_s9::install` and `novem_s9::card` hold the logic; the GUI only runs them. With nothing to boot, `crates/novem-gui/src/setup.rs` covers the camera with an install card and blocks the mouse from reaching it. A dropped or chosen file goes to a worker thread, which unpacks it, finds the keys, installs and reports each partition as it goes. The window then boots `private/camera/flash.bin` and turns the camera on, like the real camera after an update. Once firmware runs, a drop goes onto the SD card instead (`crates/novem-gui/src/app/storage.rs`). File dialogs come from the desktop through `rfd`, on their own thread so the window keeps drawing.

On Wayland, winit 0.30, which eframe 0.38 uses, doesn't deliver dropped files, so the Choose file buttons are the way in there. Dropping works on X11, Windows and macOS.

`cargo test -p novem-gui --release -- --ignored install_snapshots` renders the install card in each state, and the SD card in the panel, into `target/snapshots`. `real_install` (GUI) and `real_update` (`novem-s9`) run the whole install on Panasonic's download: set `NOVEM_UPDATE` to the ZIP and `NOVEM_KEYS` to the key file or folder. Without them both tests are skipped.

## A frame

`Machine::run_frame` advances emulated time by one LCD frame (1/60 s of CPU cycles):

1. If the camera is on and a CPU is attached, step the CPU until the frame's cycle budget is spent, firing scheduler events as they come due.
2. Fire any events left in the frame, such as vblank.
3. With no CPU attached, draw the test screen: colour bars, touch crosshair, and shutter state bars.
4. On a CPU fault, the machine halts and reports why. Turning the power off and on clears it.

`Machine::run_slice` does the same work a bounded number of instructions at a time instead of a whole frame, for frontends that share the machine with a user interface. It stops early on a halt, so the caller can come back for the next slice.

The CPU clock is a placeholder (1 GHz) until the real SoC clock is known.

## Adding hardware

1. Find the block's base address from the unmapped-access log or from evidence.
2. Map a `StubDevice` there with a name, run, and see what the firmware does with it.
3. Replace the stub with a real `Device` once its behaviour is understood, and write tests with synthetic register traffic.
4. Record the evidence in `docs/hardware.md`.
