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
- `Cpu` is the interface a CPU core implements: `reset`, `step` (returns cycles), `run_for`, `pc`, `set_irq_line`. `aarch64::Aarch64` implements it as an ARMv8-A interpreter with a block translator, enough to boot the S9's U-Boot and Linux kernel and the camera's RTOS. See [Speed](#speed).
- `Scheduler` is a cycle-based event queue. Events due on the same cycle fire in the order they were scheduled, which keeps runs deterministic.
- `Framebuffer` is an RGBA8 image used for the LCD and, later, HDMI.

`novem-firmware` parses files and doesn't emulate anything: the UPD body firmware container, the PLF lens firmware container, Shannon entropy, and a heuristic that guesses an instruction set from a plaintext blob.

`novem-s9` is the DC-S9 itself. `spec` holds published facts and the component inventory, `controls` models every button and dial on the body, `monitor` models the free-angle monitor's two hinges and how they block each other, `machine` wires bus, CPU, scheduler, input and LCD together, and `private` knows the layout of the `private/` folder.

The frontends turn user input into `InputEvent`s and draw what the machine publishes. The CLI steps the machine itself. The GUI hands the machine to an emulation thread and only reads what that thread publishes, so a slow boot never freezes the window.

The GUI shows the rear view above the top view at one scale, with the x axis shared. Positions come from Panasonic's product photos, measured in pixels and converted to millimetres (`crates/novem-gui/src/camera/geom.rs`). When the photos are in `private/photos`, the GUI draws the body from them and moves only the parts that move: buttons, dials, the power lever and the monitor, which is a 3D panel projected into both views. Without the photos it draws a plain body from the same measurements. Its outlines, panel seams and printed icons are traced from the photos in photo pixels, and its paint and leather are noise textures generated at start-up (`plain.rs`, `print.rs`, `finish.rs`), so nothing from the photos ends up in the drawing.

`cargo test -p novem-gui --release -- --ignored snapshots` renders the GUI on the CPU into `target/snapshots`, in each monitor pose. In the poses the photos show (monitor closed, and swung out flat), the rendering matches the photos except where the logos were removed. `cargo test -p novem-gui --release -- --ignored showcase` renders the plain body into `docs/images` for the README; it doesn't need the photos. `cargo test -p novem-gui --release -- --ignored firmware_boot` boots a real image through the whole GUI and writes the result to `target/snapshots`. It boots what `NOVEM_FIRMWARE` points at, a flash image or a `program` partition, or else whatever the GUI would find in `private/`, and is skipped when there's nothing.

## Booting firmware in the window

With an image given on the command line or found in `private/camera`, `private/dumps/flash` or `private/extracted`, the GUI loads it, powers the camera on and starts the emulator thread. `crates/novem-gui/src/firmware.rs` tries the two layouts we know how to boot, a raw flash image and a standalone `program` partition, and reports which one it used in the panel. A file with no boot table where the flash layout puts one is tried again as a partition, because a dump read off the board often starts at the partition.

The thread owns the machine outright. Input arrives on a channel and everything drawn comes from a snapshot the thread refreshes thirty times a second: machine status, the LCD and the serial console. The window keeps its own copy of the input state, so drawing the body never waits for the machine.

A whole flash image, loader1 included, boots the whole camera (`Machine::boot_camera`): loader1 at EL3, the application on cores 0 to 2 and Linux on core 3. This is what draws the camera's own screens. A `program` partition, an image at another flash address, or an explicit `--cmdline` boots Linux alone instead.

For the Linux-only boot, the device tree's own `bootargs` leave the kernel's console silent, so the GUI patches in `novem_s9::boot::BRINGUP_CMDLINE` unless `--cmdline` says otherwise. That line also names the two RAM disks the root filesystem needs.

## The LCD

The application draws its screens with OpenVG on the GC355 (`devices::gpu`, `devices::vg`, `devices::raster`). `Gc355` runs galcore's command buffers when the driver writes their length. Pipe states go to `VgRenderer`, which draws paths, rectangles and images into the window buffer in DRAM. The display task then points DISP1's graphics channels at that buffer, and `Machine::scan_out` copies the channels to the LCD. The GUI calls it each time it refreshes; the CLI calls it for `--lcd` and for `lcd` items in `--input`.

`cargo test -p novem-gui --release -- --ignored firmware_menu` boots a whole flash image in the GUI, presses through the first-start screens to MENU > Setup and writes the LCD to `target/snapshots`. It runs about 6 billion instructions, a minute and a half on a desktop.

## Installing firmware and the SD card

`novem_s9::install` and `novem_s9::card` hold the logic; the GUI only runs them. With nothing to boot, `crates/novem-gui/src/setup.rs` covers the camera with an install card and blocks the mouse from reaching it. A dropped or chosen file goes to a worker thread, which unpacks it, finds the keys, installs and reports each partition as it goes. The window then boots `private/camera/flash.bin` and turns the camera on, like the real camera after an update. Once firmware runs, a drop goes onto the SD card instead (`crates/novem-gui/src/app/storage.rs`). The camera reads the card as a FAT32 image that `novem_s9::card_image` builds from the folder at power-on. The build records a SHA-256 of each file, so copying back can tell a file the camera changed from one the user changed or removed since, and only the camera's go back. Copies land in a temporary file that's renamed over the old one, and never through a link. When the folder changes, a worker takes the card out, copies the camera's files back to the folder and puts in a new image, the way you'd swap a card on the real camera. If the copy fails, the old card goes back in so nothing the camera wrote is lost. Stopping the emulator copies the camera's files back too. File dialogs come from the desktop through `rfd`, on their own thread so the window keeps drawing.

On Wayland, winit 0.30, which eframe 0.38 uses, doesn't deliver dropped files, so the Choose file buttons are the way in there. Dropping works on X11, Windows and macOS.

`cargo test -p novem-gui --release -- --ignored install_snapshots` renders the install card in each state, and the SD card in the panel, into `target/snapshots`. `real_install` (GUI) and `real_update` (`novem-s9`) run the whole install on Panasonic's download: set `NOVEM_UPDATE` to the ZIP and `NOVEM_KEYS` to the key file or folder. Without them both tests are skipped.

## A frame

`Machine::run_frame` advances emulated time by one LCD frame (1/60 s of CPU cycles):

1. If the camera is on and a CPU is attached, step the CPU until the frame's cycle budget is spent, firing scheduler events as they come due.
2. Fire any events left in the frame, such as vblank.
3. With no CPU attached, draw the test screen: colour bars, touch crosshair, and shutter state bars. Otherwise scan DISP1 out to the LCD.
4. On a CPU fault, the machine halts and reports why. Turning the power off and on clears it.

The lever and the power are separate. With firmware booted, turning the lever to OFF only tells the firmware, and the machine keeps running until loader1 drops the power-hold pin (see [Power on and off](hardware.md#power-on-and-off)). Power-on starts the SoC cold: devices reset, SRAM cleared, DRAM cleared unless it was left in self-refresh, translated code dropped, and loader1 copied from flash again as the boot ROM does.

`Machine::run_slice` does the same work a bounded number of instructions at a time instead of a whole frame, for frontends that share the machine with a user interface. It stops early on a halt, so the caller can come back for the next slice.

The CPU clock is a placeholder (1 GHz) until the real SoC clock is known.

## Speed

Each core interprets instructions, and a block that has run 64 times is translated to host code with Cranelift (`crates/novem-core/src/aarch64/jit`). A block covers integer, load/store and branch instructions on one guest page, SIMD register loads and stores, and the vector bitwise ops, lane-wise ADD and SUB, and SHL and USHR that the firmware's SHA-256 uses. It follows direct branches and loops inside itself, and hands anything else to the interpreter through a helper call. Each core has its own compile threads, (host threads - 2) / 4 of them, between one and four (`NOVEM_JIT_THREADS` overrides it), so the cores keep interpreting while blocks are being made, and finished blocks go into code memory together. A block never runs past the end of the slice, a timer or an interrupt poll, so the machine state after each instruction is the same as with the interpreter alone. `jit/tests.rs` checks this on random instructions and short random blocks. The bus logs which pages that held code were written, and each core drops the blocks from those pages only. A new memory map, or more writes than the log holds, drops every block.

Loads, stores and instruction fetches to RAM go through a per-core table of host page pointers (`aarch64/fast.rs`) instead of the page tables and the bus. Devices, faults and accesses that cross a page take the slow path; a misaligned access within a page doesn't. Only `fast.rs`, the translator and its code memory use `unsafe`.

Time also goes faster when nothing happens:

- A loop that comes back to the same instruction with every register unchanged and no store, device access or system register access can't make progress within a slice, so `aarch64/spin.rs` counts its iterations as run up to the slice end or the next timer. That covers the RTOS idle loop and spinlocks.
- A core only asks the interrupt controller for news after something that can change its answer: a device access that reached the controller or moved an interrupt line, a CPU interface register, an exception or a timer.
- When every core sleeps in WFI, the machine jumps straight to the earliest timer, device event (`Device::next_event`), scheduled event or queued pin change.

The emulator runs as fast as it can, with no pacing to real time. On a Ryzen 9 5900X the time zone prompt appears about 3 seconds after power-on, under half an emulated second in, while the boot runs at about a seventh of real time. Linux finishes booting behind it at about two thirds of real time, and live view then runs at about 2.4 times real time.

### Saved states

`Machine::save_state` writes the whole machine to bytes: every core's registers, the RAM pages that aren't zero, each device's registers, the NAND pages written since power-on, the pins, the input state and the SD card in the slot, blocks included. `Machine::load_state` reads them back into a machine booted from the same image. Translated code and the TLBs aren't saved; they fill again. A state at live view is about 220 MB, most of it Linux's memory, and loads in a fifth of a second, and a run continued from it ends in the same registers and LCD as one that never stopped.

The CLI saves with `--save-state FILE` at the end of a run, or at `N:save` items in `--input`, and carries on with `--load-state FILE`. `--card DIR` puts in a card built from a folder; `N:eject` and `N:insert` take it out and put it back, and the camera's files go back to the folder when the card comes out or the run ends. `--save-flash FILE` writes the flash chip out at the end, with whatever the camera wrote to it. Instruction counts in `--instructions` and `--input` count from power-on, so a script can start from a state partway through it. States hold firmware memory, so keep them under `private/`.

Switches for checking the translator against the interpreter: `NOVEM_NO_JIT` turns it off, `NOVEM_JIT_SYNC` translates each block before going on, `NOVEM_NO_SPIN_SKIP` runs idle loops instruction by instruction, `NOVEM_STATE_TRACE=N` prints a hash of every core's registers each N instructions of `novem run`, and `NOVEM_SPEED=N` prints the speed each N instructions. `NOVEM_TRACE_SD` prints every command the SD hosts send.

## Adding hardware

1. Find the block's base address from the unmapped-access log or from evidence.
2. Map a `StubDevice` there with a name, run, and see what the firmware does with it.
3. Replace the stub with a real `Device` once its behaviour is understood, and write tests with synthetic register traffic.
4. Record the evidence in `docs/hardware.md`.
