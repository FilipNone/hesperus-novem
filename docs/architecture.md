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

The frontends only turn user input into `InputEvent`s and draw `Machine::lcd()`.

The GUI shows the rear view above the top view at one scale, with the x axis shared. Positions come from Panasonic's product photos, measured in pixels and converted to millimetres (`crates/novem-gui/src/camera/geom.rs`). When the photos are in `private/photos`, the GUI draws the body from them and moves only the parts that move: buttons, dials, the power lever and the monitor, which is a 3D panel projected into both views. Without the photos it draws a plain body from the same measurements.

`cargo test -p novem-gui --release -- --ignored snapshots` renders the GUI on the CPU into `target/snapshots`, in each monitor pose. In the poses the photos show (monitor closed, and swung out flat), the rendering matches the photos except where the logos were removed. `cargo test -p novem-gui --release -- --ignored showcase` renders the plain body into `docs/images` for the README; it doesn't need the photos.

## A frame

`Machine::run_frame` advances emulated time by one LCD frame (1/60 s of CPU cycles):

1. If the camera is on and a CPU is attached, step the CPU until the frame's cycle budget is spent, firing scheduler events as they come due.
2. Fire any events left in the frame, such as vblank.
3. With no CPU attached, draw the test screen: colour bars, touch crosshair, and shutter state bars.
4. On a CPU fault, the machine halts and reports why. Turning the power off and on clears it.

The CPU clock is a placeholder (1 GHz) until the real SoC clock is known.

## Adding hardware

1. Find the block's base address from the unmapped-access log or from evidence.
2. Map a `StubDevice` there with a name, run, and see what the firmware does with it.
3. Replace the stub with a real `Device` once its behaviour is understood, and write tests with synthetic register traffic.
4. Record the evidence in `docs/hardware.md`.
