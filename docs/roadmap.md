# Roadmap

Each phase ends with something you can run.

## Phase 0: framework (done)

Workspace, bus and devices, scheduler, CPU interface, firmware parsers, machine definition, CLI, GUI with every control wired to a test screen, CI and licence checks.

## Phase 1: identify the hardware

Needs the board photos, a flash dump and the firmware files from `private/`.

- Read the chip markings: SoC, DRAM, flash, PMIC, Wi-Fi/BT module, touch controller, LCD driver.
- Find debug ports (UART first) and log a boot.
- Parse the flash dump: partition layout, which parts are plaintext, where calibration data lives.
- Run `novem probe` on any plaintext code to settle the CPU architecture.

Done when `docs/hardware.md` has a part number or a solid guess for every block and we know the CPU instruction set.

Status: the firmware has settled the SoC (Socionext SC2006, four Cortex-A53 cores, so AArch64), its memory map, the NAND geometry, the Wi-Fi/Bluetooth chip and the sensor part. DRAM, power, touch, LCD driver, gyro, codec and sub-microcontroller parts are still open; they need board photos or console captures.

## Phase 2: CPU core

Write the CPU core(s) the SoC needs, in Rust under GPL-3.0-or-later. QEMU and Unicorn can't be used because their GPL-2.0-only licence is incompatible with GPLv3. Test against hand-written instruction sequences and, where licences allow, public conformance suites.

Done when the core passes its tests and runs the first instructions of the boot code from a dump.

## Phase 3: early boot

- Map boot ROM, SRAM and DRAM.
- Stub every peripheral the boot code touches, using the unmapped-access log to find them.
- Implement the interrupt controller, timers, UART and the storage controller.
- Get the bootloader to load and start the main program.

Done when the emulator prints the camera's boot log.

## Phase 4: the OS and the screen (done)

- Model the display controller and LCD panel so the firmware's own UI appears.
- Model the touch controller and the button/dial inputs as the firmware reads them.
- Real-time clock, power management chip, battery gauge.
- SD card controller, backed by the GUI's card folder, so MENU > Setup > Firmware Version > Firmware Update reads the update from it.

Done when the camera reaches its live-view screen (with no image) and the menus work.

Status: the application boots on three cores and draws its own screens. The GC355 OpenVG core runs galcore's command buffers and the display controller scans the result out to the LCD. The first-start screens (time zone, clock, lens focal length), live view's information screen and the menu all appear, and the cursor keys, MENU/SET, Cancel and the control dial drive them. `novem run --input` presses keys, turns dials, touches the screen and saves LCD snapshots from the command line. Touch, the front dial and the mode dial reach the firmware the way they do on the camera. The real-time clock runs with emulated time, the power ICs take loader1's setup, and the battery icon follows the charge set in the GUI or with `battery:PERCENT`. The SD card works through `sdd.ko` on Linux: the camera mounts it, counts the pictures left, writes its own folders, and Firmware Update finds the update on it. Playback opens and says there's no picture to play. Live view's picture is Phase 5. The time zone prompt appears under a second of emulated time after power-on, as on the camera, and the GUI test reaches the menu in about a minute and a half. The power lever turns the camera off the way the firmware does it, with Linux suspended and DRAM in self-refresh, and the next power-on resumes from DRAM. The camera installs Panasonic's body update from a card through its own menu, writes the flash and restarts on 2.10.

## Phase 5: imaging

- Sensor interface: feed frames from a file, a webcam or a synthetic scene.
- The image pipeline blocks the firmware uses, whichever the SoC has in hardware.
- Stabiliser and gyro, phase-detect AF data, lens communication (emulating the lens MCU from its PLF firmware).

Done when the camera takes a photo that ends up as a JPEG and RW2 on the virtual SD card.

## Phase 6: video and I/O

- Video encoders, MP4/MOV writing, audio input.
- SD card at UHS-II speeds, USB device modes (mass storage, PTP, webcam), HDMI output.
- Wi-Fi and Bluetooth, bridged to the host so LUMIX Lab can connect.

Done when every feature in the owner's manual works.

## Phase 7: accuracy

Timing, power-on and power-off behaviour, error screens, battery and heat warnings, compared against the real camera with the reference captures in `private/reference/`.
