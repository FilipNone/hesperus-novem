# DC-S9 hardware

Status of each block. `novem hw` prints the same list from `crates/novem-s9/src/spec.rs`; keep the two in step.

Confidence levels: **official** means Panasonic documentation says so; **firmware** means the S9's own firmware or its service console says so (device trees, kernel configuration, driver and module names, console output) and it still needs checking on the board; **reported** means reviews, teardowns or third-party firmware research say so and it still needs checking on hardware; **unknown** means nobody has published it.

## Summary

| Block | What we know | Confidence |
| --- | --- | --- |
| SoC | Socionext Milbeaut SC2006, the "L2 Technology" Venus Engine shared with the S5II. Four Cortex-A53 cores, GICv3, 24 MHz generic timer. Core clock unknown | firmware |
| Accelerators | XM6 vision DSP with two channels, VeriSilicon VIP neural network unit, Vivante GPU | firmware |
| DRAM | LPDDR4 or LPDDR4X, mapped from `0x4_0000_0000`, at least 2.7 GiB in use, four controllers. Size and maker unknown | firmware |
| Boot storage | Raw NAND on a Cadence controller: 2 KiB pages, 64-byte spare area, 128 KiB blocks. Chip unknown | firmware |
| Image sensor | 35.6 x 23.8 mm BSI CMOS, 24.2 MP effective (6000 x 4000), 25.3 MP total, 779 phase-detect points, dual native ISO, electronic shutter only | official |
| Image sensor part | Sony IMX410, the only sensor the firmware names | firmware |
| Stabiliser | 5-axis sensor shift, 5 stops body, 6.5 stops with lens; also dust reduction | official |
| Motion sensor | Gyro and accelerometer; the driver's name points to Analog Devices | unknown |
| Body | 126 x 73.9 x 46.7 mm without protrusions | official |
| Rear LCD | 3.0 inch, 1.84M dots (960 x 640), free-angle, the only display | official |
| LCD driver | Set up over one of the SoC's clocked serial ports | unknown |
| Touch | Capacitive touch on the LCD | official |
| Touch controller | I2C address `0x24` on channel 2; its reports follow Cypress TrueTouch's layout. The firmware names only the panel model, `inx2` | firmware |
| Card slot | One SD, UHS-I and UHS-II | official |
| Card host | SDHCI 3.0 host in the SoC with ADMA2, driven by Linux's `sdd.ko`; card detect on a GPIO | firmware |
| USB | Type-C, 10 Gbps, USB-PD charging and power | official |
| USB controller | Synopsys DWC3 in the SoC, device mode; Type-C logic on an I3C bus | firmware |
| HDMI | Type D, 4:2:2 10-bit monitor-through; the transmitter is in the SoC | official / firmware |
| Audio | Stereo mic, 3.5 mm MIC/LINE input with plug-in power, mono speaker, no headphone socket | official |
| Audio codec | Probably Cirrus Logic: the firmware calls it CRUS and its registers follow the WM8994 layout | unknown |
| Wi-Fi | 2.4 GHz STA/AP 802.11b/g/n, 5 GHz STA 802.11a/n/ac, WPA3 | official |
| Bluetooth | 5.0 LE | official |
| Wi-Fi/BT chip | Qualcomm Atheros QCA9377: Wi-Fi over SDIO, Bluetooth over a UART | firmware |
| Battery | DMW-BLK22, 2200 mAh, USB charging | official |
| Power management | Power ICs at I2C addresses `0x66`, `0x68` and `0x6B` on channel 1; parts unknown | firmware |
| Sub-microcontroller | A separate MCU on a UART that keeps the real-time clock; its firmware can be updated | firmware |
| Clock backup | Button cell keeps the real-time clock running | reported |
| Temperature sensors | Three readings behind the overheat warnings | firmware |
| Lens mount | L-Mount; lenses run ARM Cortex-M firmware | official / reported |
| Indicators | Charging/network light, self-timer/AF assist light, card access light | official |

## Controls

From the owner's manual (DVQP3138, "Names of Parts"):

- Top: mode dial, on/off switch, exposure compensation button, video rec. button, front dial around the shutter button.
- Rear: LUT, AF ON, Q, Playback, control dial with cursor buttons (Up/ISO = Fn7, Right/WB = Fn8, Down/Drive = Fn9, Left/AF mode = Fn10), MENU/SET in the centre, DISP., Cancel/Delete (Fn1).
- Front: lens release button.
- Mode dial positions, clockwise seen from above: iA, P, A, S, M, Creative Video, S&Q, C1, C2, C3. The order is checked against Panasonic's top-view product photo.

The firmware's key and dial names are shared with other bodies (they include grip dials, ring dials and scene and panorama positions), so they can't settle the S9's own layout. How the SoC reads the keys and dials is still open; the six up/down counters at `0x0E00_4000` may be how it reads the dials.

## Monitor hinges

The monitor swings out to the left on a vertical hinge at the body's edge, from 0° (closed) to 180° (flat beside the body), where it clicks into place. A second, horizontal hinge turns it through 270°: 180° one way, which takes it from facing the body to facing out when closed, or to facing the subject when swung out, and 90° the other way. Swung out, the turn clicks in where the screen faces the user, between the 180° and the 90°. It can only turn once it has swung out at least 90°, and it can only swing back in while it lies flat, facing out or facing the body. `crates/novem-s9/src/monitor.rs` models this.

Panasonic's spec sheet only says "free-angle". The angles, the two clicks and the 90° rule come from the camera's owner and still need measuring. Which way the 180° turn goes is not confirmed either; the model tilts the screen to face up on the way to facing the subject.

## Teardown notes

Kolari Vision's teardown (November 2024) shows a single main PCB reached after removing the rear panel and top plate. The rear panel connects through two ribbon cables and the main board through nine. It doesn't identify the chips. Readable photos of the board are the most useful thing we're missing; see `docs/private-folder.md`.

## SoC

The kernel's device tree names the board `socionext,pvc04v-MC8259-2ND` and the chip `socionext,sc2006`; U-Boot's own tree says `socionext,milbeaut-sc2006b`. The peripheral compatibles carry the Milbeaut M20V name.

There are four Cortex-A53 cores in one cluster. Linux gets only `cpu@3`: the other three are disabled in its device tree and its command line has `nr_cpu=1`. The service console reports three PMUs, so the RTOS that runs the camera application probably owns the other three cores. That RTOS is SMP T-Kernel 1.00.01 with a µITRON 4.0 layer on top (see [Stage 0](#stage-0)).

The interrupt controller is a GICv3. Its node carries a Panasonic `black-list` property that hands every SPI to the RTOS except 185, 186, 189, 192, 194, 197, 306, 312, 315, 321, 385 to 387, and 416 up. Those are the USB, SD host, pin controller and console UART interrupts Linux actually uses.

The generic timer runs at 24 MHz. The timer node has no `clock-frequency`; U-Boot writes 24 MHz to `CNTFRQ_EL0` on entry. The 25 MHz clock in U-Boot's own tree feeds a different timer block. The kernel's tree has fixed clocks of 48, 24, 27 and 196 MHz. Nothing gives the core clock: the CPU nodes have no clocks or operating points, and the application does its own voltage and frequency scaling.

PSCI is version 0.2 over SMC in the kernel's tree, though `loader1` reports 1.0. The image has no TF-A or OP-TEE: `loader1` stays resident at EL3 and answers PSCI itself (see [loader1](#loader1)). U-Boot runs at non-secure EL2 and enters the kernel at EL2.

Accelerators, all driven by the application and invisible to Linux:

- An XM6 vision DSP with two channels, register windows at `0x1C00_0000` and `0x1C20_0000`, and a mailbox at `0x1D00_1000`.
- A VeriSilicon VIP neural network unit (the application identifies it as GCNanoVIP), on SPI 95.
- A Vivante GPU, run by the galcore driver inside the application.

The image pipeline's power domains include ISP front and back ends, Bayer and YUV compressors, a codec block called Griffon and a video codec called Tiga.

### Memory map

From the kernel's device tree, plus one block the service console dumps and the blocks only `loader1` touches (marked n/a). "Off" means disabled in the Linux tree; the RTOS may still use the block.

| Base | Size | Block | Linux |
| --- | --- | --- | --- |
| `0x0C84_0000`, `0x0C85_0000` | `0x1000` each | XDMAC DMA controllers | off |
| `0x0C85_1000` | 3 x `0x1000` | IPCU mailboxes to the RTOS | off |
| `0x0C86_C000` | `0x1000` | ARM SP805 watchdog | off |
| `0x0C86_F000` | `0x1000` | Pin controller, second window | on |
| `0x0D00_0000` | `0x1_0000` | GICv3 distributor | on |
| `0x0D08_0000` | `0x8_0000` | GICv3 redistributors | on |
| `0x0D14_0000` | | System counter control frame (CNTCR, CNTCV, CNTFID0) | n/a |
| `0x0D15_1000` | `0x1000` | Pin controller | on |
| `0x0D15_2000` | `0x3000` | Clock controller | on |
| `0x0DFF_3000`, `0x0DFF_B000` | `0x1000` each | Always-on domain: external interrupts, pins | off |
| `0x0DFF_F000` | | Always-on power controller | n/a |
| `0x0DFF_7400`, `0x0E00_7000` | `0x400` each | DesignWare I3C masters; the first has the USB-C logic at address `0x1D` | off |
| `0x0E00_0000` | 20 x `0x10` | 32-bit timers (the device tree gives `0x20`); one more at `0x0DFF_6000` | off |
| `0x0E00_1000` | 3 x `0x400` | 64-bit timers | off |
| `0x0E00_2000` | 4 x `0x400` | PWM, second windows at `0x0E18_0000` + n x `0x1_0000` | off |
| `0x0E00_4000` | 6 x `0x20` | Up/down counters | off |
| `0x0E00_5000` | 3 x `0x400` | I2C at 100 kHz, no devices listed | off |
| `0x0E10_0000` | 4 x `0x1_0000` | HDMAC DMA controllers | off |
| `0x0E20_0100` | to `0x0E20_0800` | Audio block, not in the device tree | n/a |
| `0x0E70_0000` | 8 x `0x10` | USIO UARTs; Linux has `0x0E70_0010` | one on |
| `0x0F00_0000` | 3 x `0x1000` | SPI | off |
| `0x1000_0000`, `0x1080_0000` | | Synopsys DesignWare DDR PHYs, broadcast to both at `0x1100_0000` | n/a |
| `0x1180_0000` | 4 x `0x80_0000` | DDR controllers, broadcast at `0x1380_0000` | n/a |
| `0x14C0_A000`, `0x14C0_D000`, `0x14C0_E000` | `0x80` each | Interconnect QoS | off |
| `0x1900_0000` | `0x1_0000` | NAND DMA | off |
| `0x1980_0000` | `0x1_0000` | Cadence NAND controller | off |
| `0x1981_0000` | `0x400` | eMMC host | off |
| `0x1983_0000` | `0x4000` | SDHCI 3.0 host, probably the Wi-Fi's SDIO link | on |
| `0x1984_0000` | `0x4000` | OGMA Ethernet; the S9 has no port | off |
| `0x1988_0000` | `0x1_0000` | DWC3 USB, glue registers at `0x1BA6_0000` | on |
| `0x1B00_0000`, `0x1B40_0000` | `0x40_0000` each | PCIe root ports | off |
| `0x1BA0_0200`, `0x1BB0_0E00` | `0xE00`, `0x80` | Reset controller | on |
| `0x2000_0000` | `0x1000_0000` | CFI NOR window | off |
| `0x4_0000_0000` | 4 GiB window | DRAM | |
| `0x4_0370_0000` | `0xA00_0000` | Linux's memory node, 160 MiB | on |
| `0x4_AC00_0000` | `0x200` | Header of the memory shared with the RTOS | on |

## Memory

DRAM sits in a 4 GiB window at `0x4_0000_0000`, both in U-Boot's MMU map and in the SoC bus's DMA ranges. Linux gets a 160 MiB slice. The header of the memory shared with the RTOS is at `0x4_AC00_0000`, so at least 2.7 GiB is populated. The 32-bit DMA buses see DRAM at bus address 0, except the bus with the storage controllers, which sees its first 2 GiB at `0x8000_0000`.

The application lists four SDRAM PHYs in two power domains, and its factory screen has a DRAM maker line with Samsung and Micron as the choices. `loader1` sets the type: it writes LPDDR4 mode registers (MR1, 2, 3, 11, 12, 13, 14 and 22), and MR2 = `0x1B` is the read and write latency for clocks up to 1066 MHz. The size appears nowhere in the image. The console has a memory log that prints the total in megabytes; capturing it would settle the size.

## Boot chain

1. `loader1`, the 128 KiB at the start of flash, loads at `0x0820_0000`. It sets up clocks, pins, NAND and DRAM, loads the application and stays at EL3 as the PSCI firmware ([below](#loader1)).
2. The boot table at the start of `program` lists the application at `0x4_0F92_6000`, U-Boot at `0x4_0018_0000`, the gzip kernel at `0x4_0020_0000`, the device tree at `0x4_0129_0000`, the two root file systems at the `slram` addresses, and a glyph table at 0.
3. U-Boot 2019.07 starts on core 3 at non-secure EL2 (SCR `0x531`, x0 the device tree at `0x4_0129_0000`), after the application sends PSCI CPU_ON for that core. It sets the timer frequency, unzips the kernel to `0x4_0370_0000` and boots it with the device tree. It has no environment storage and no boot delay. It leaves `bootargs` alone but compacts the device tree in place, so the tree in RAM is smaller than the copy in flash.
4. Linux 4.19.124 starts on one core. Its command line has `console=null loglevel=0`, so nothing reaches the serial port; the log has to be read from the `printk` ring in memory.

The application starts core 3 from `0x11CCE6990` on core 2: unless bit 3 of `0x0D15_4044` says core 3 is already out of reset, it issues PSCI CPU_ON (`0x8400_0003`) with U-Boot's entry and the device tree. The SMC goes to loader1's EL3 vectors, which release the core. Linux then tries CPU_ON for cores 1 to 2 itself and gets `-22`, which is expected: they belong to the RTOS.

Things the kernel and its user space rely on that the emulator had wrong at first, in the order they showed up:

- Every synchronous exception from AArch64 has ESR.IL set. Linux matches its BRK hooks on the whole ESR, so without it a `WARN()` (and the clock driver warns about several zero dividers at boot) became a fatal BRK.
- Permission faults are `0b0011xx` and table-walk aborts `0b0101xx`. With the wrong codes Linux couldn't do copy-on-write and retried a write to a read-only page forever.
- Linux keeps the ASID in TTBR1 (TCR_EL1.A1 = 1) and uses 16-bit ASIDs, so TLB entries for user pages have to be tagged with TTBR1's ASID. Tagging them with TTBR0's left stale writable entries after `fork()`, and `init` died of heap corruption in its first `syslog()` call.
- glibc and the Wi-Fi tools contain pointer authentication hints, which are NOPs on the Cortex-A53.

With those, `finit` loads the inter-CPU drivers (`iefwcpuiccdrv`, `iefwcpuicsmdrv`), the EEPROM and USB helpers, and `sdd.ko`, and the RTOS's Linux-side task (`NwabTaskMain`) moves on from the state it waits in for Linux.

`loader1` releases cores 1 and 2 by writing 6 to the reset controller's `0x0D15_4244`, and core 3 by writing 8. Cores 0 to 2 start the application at secure EL1 at `0x4_0F92_6000`. The application loads boot table entries 2 to 6 itself, which explains its error messages for failing to load Linux and its second root file system.

### loader1

`loader1` is all the code that runs before the application. It sits at flash `0x800`, is linked at `0x0820_0000`, runs with the MMU off and keeps its data and stacks in SRAM at `0x0840_0000`. Its console calls are empty in this build, so it prints nothing, and every failure ends in an endless loop.

Every core starts at `0x0820_0000`. Core 0 runs the boot sequence (`0x0820_2250`):

1. Starts the system counter at `0x0D14_0000` at 24 MHz. Every delay uses it.
2. Powers up the always-on domains through `0x0DFF_F000`, then applies a table of 122 clock, divider, PLL and reset-release writes and a table of 207 pin settings.
3. Drives GPIO 196 high to hold the power on.
4. Starts the NAND controller, mounts its flash translation layer and reads the MBR, then the boot table from the first four sectors of `program`.
5. Asks the sub-microcontroller whether DRAM was left in self-refresh at the last power-off.
6. Starts DRAM in one of three modes (below).
7. Programs the interconnect: address decoders, DRAM channel interleave and per-master priorities.
8. Sets up the GIC. A fixed list of interrupts goes to non-secure group 1, routed to core 3 for Linux; every other SPI stays secure.
9. Clears the boot-info block at `0x4_0008_0000`, writes the power ICs and fills the block from the sub-microcontroller's replies: input port, wake reason, clock, register file and ADC readings. If any command fails it resets the chip.
10. Loads boot-table entry 0, the application, then `compress_pr` from `program` sector `0x16600` to `0x4_2EC4_0000`, copying its two header words to `0x4_0008_0100`.
11. Writes the RTOS region table at `0x4_AC00_0000`, releases cores 1 and 2 and enters the application at secure EL1 (SPSR `0x3C5`).

It never reads flash between `0x2_0000` and `0x8_0000`, so it doesn't load `loader2` or `loader3`.

DRAM goes through two Synopsys DesignWare PHY blocks and four controllers (see the memory map). The training store is MBR partition 1 and starts with `MILBEAUT`.

| Mode | Chosen when | What happens |
| --- | --- | --- |
| Full training | The store is missing or invalid | Runs the PHY script in boot-table entry 7, then saves the results to the store |
| Quickboot | The store is valid | Loads the PHY firmware built into `loader1` with the saved results |
| Exit retention | The store is valid and the sub-microcontroller says DRAM stayed in self-refresh | Writes back 1215 saved PHY registers, skips the mode-register writes, reloads only the second range of entry 0 and skips `compress_pr` |

Core 3 waits for PSCI CPU_ON, then enters its target at non-secure EL2 (SCR `0x531`, SPSR `0x3C9`) with the context in x0. If the suspend magic `0xDEAD_CAFE_BEEF_0001` is at `0x4_0008_0C08`, it resumes from `0x4_0008_0C00` instead.

At EL3 only the vector for synchronous exceptions from a lower AArch64 level does anything. It handles every such exception as an SMC without reading ESR, and it overwrites x3 with the caller's core number, so CPU_ON takes its context from x4. Bit 30 of the function ID is ignored.

| ID | Call | What `loader1` does |
| --- | --- | --- |
| `0x8200_C001` | SiP masked write | 64-bit `*x1 = (*x1 & ~x4) \| (x2 & x4)` to any address, unchecked |
| `0x8400_0000` | PSCI_VERSION | 1.0 |
| `0x8400_0001` | CPU_SUSPEND | Power-down spins forever; standby returns -3 |
| `0x8400_0002` | CPU_OFF | Parks the core in WFI at EL3 |
| `0x8400_0003` | CPU_ON | Core 3 only |
| `0x8400_0004` | AFFINITY_INFO | Core 3 only |
| `0x8400_0008` | SYSTEM_OFF | With x1 non-zero, puts DRAM in self-refresh for a retention boot; then drops GPIO 196 |
| `0x8400_0009` | SYSTEM_RESET | Spins forever |
| `0x8400_000A` | PSCI_FEATURES | Mask `0x471F` |
| `0x8400_000E` | SYSTEM_SUSPEND | Saves the GIC to `0x4_0008_0400`, stores the resume entry and magic, then WFI |

The chip reset (`0x0820_24EC`) stores four reason words at `0x0D15_2200`, then sets bit 0 of `0x0D15_4024`. The words survive the reset, and reason bit 8 rules out a retention boot next time.

### Power on and off

The power lever is GPIO 197, low at ON. The sub-microcontroller plays no part in it. The application reads it as logical pin `0x89`, which has the invert flag (`0x11CAA34A0`, `ioif_utility_power_switch.c`), and loader1 reads it at boot and at power-off.

Turning the lever to OFF goes like this, as traced in the emulator with firmware 2.1:

1. The key scan on core 0 (`0x11CACB3B0`) sees the change and sends message `0x11F001` to the EVM task on core 2, which runs the power-off protothread `0x11C963E60`.
2. The camera winds down. It stops the image stabiliser's DSP: it writes 1 to its data word `0x402C`, then waits with no timeout for bit 3 of control register `0x0DF8_003C`.
3. `0x11CB57930` rebuilds bytes 2 and 3 of the sub-microcontroller's register file and sends them with bulk write `0x46`. Bulk writes `0x46`, `0x47` and `0x48` fill bytes 0-6, 7-13 and 14-19.
4. The final stage `0x11C87C8D0` asks Linux to suspend and waits up to about 2.4 s for the resume magic at `0x4_0008_0C08`. Linux answers with PSCI SYSTEM_SUSPEND, which parks core 3 in loader1.
5. The other RTOS cores get SGI 3 and park themselves with PSCI CPU_OFF. Core 2 polls `0x0C86_A010` until it reads `0xB`, every other core in WFI, for at most 100 ms.
6. Core 2 calls SYSTEM_OFF, with x1 = 1 when Linux suspended in time and register-file byte 2 bits 3-4 and byte 3 bit 7 are clear.
7. For a retention power-off loader1 sends `5D 01` and sets the sub-microcontroller's port bits 4 and 3. It then puts DRAM in self-refresh: it writes `0x100` to `0x1380_7800`, then starts operation `0x1F` with `0x1380_7468` and bit 16 of `0x1380_7458`, and waits for each controller's `+0x7458` bit 0 to drop and come back. Last it drops GPIO 196.

At the next boot loader1 takes the retention path when the register file has byte 2 bit 1 set and byte 3 bit 7 clear, and port bits 3 and 4 are both set (`0x0820_0550`). The sub-microcontroller only has to keep what it was told. Linux then resumes where it stopped and U-Boot doesn't run again; the RTOS starts over from its first task but skips unpacking the main image.

A restart is a power-off with reset reason `0x200` stored while the lever is at ON: loader1 then resets the chip instead of dropping GPIO 196. The application has no SYSTEM_RESET call.

The emulator follows this. The lever drives GPIO 197, and the machine cuts the power when the firmware drops GPIO 196, or 10 emulated seconds after the lever went to OFF if it never does. DRAM keeps its contents only if loader1 put it in self-refresh, and every power-on starts the SoC cold, with the boot ROM copying loader1 from flash again. After the camera has settled, turning it off takes about 130 million instructions. Turned off during the first seconds, it first waits for Linux to finish booting so that it can suspend it.

### Stage 0

Stage 0 is the first 1.75 MiB of boot-table entry 0, linked at VA `0x1_0F92_6000`. It holds the kernel, SMP T-Kernel 1.00.01, with a µITRON 4.0 layer over it, Panasonic's SDK drivers that must exist before the main image does, and newlib 2.5 or 3.0. Stage 0 and the main image are one link unit: each calls the other through veneers.

Cores 0 to 2 enter at PA `0x4_0F92_6000` with the MMU off; core 3, if it ever got there, would wait in WFE. Core 0 cleans the caches, builds the page tables at `0x4_0FBF_0000` and turns the MMU on, zeroes `.bss` (`0x1_14EC_92E0` to `0x1_17B5_5630`) and writes `0xBEEF_CAFE` to `0x0840_FFF0`. Cores 1 and 2 wait for that word with the MMU off, then turn theirs on with the same tables. The MMU only goes on if `ID_AA64MMFR0_EL1.PARange` is non-zero.

The tables use a 64 KiB granule and a 39-bit VA space:

- the low 4 GiB is identity-mapped as secure device memory;
- DRAM is cached and non-secure at VA = PA - `0x3_0000_0000`, and uncached at VA = PA.

The kernel starts on all three cores. Its first task reads the CPU PLL, sets up newlib's per-task state and unpacks `compress_pr`, LZ4 from `0x1_2EC4_0000` to `0x1_1C33_6000`, using the unpacked size loader1 left at `0x4_0008_0100`. A retention boot skips the unpack. The task then creates the static kernel objects (329 semaphores, 106 event flags, 69 mutexes, 53 message buffers, 127 tasks), sets the NoC priorities and starts the main image's first task at `0x1_1CA9_CC80`.

Kernel behaviour an emulator has to match:

- System calls are `svc #6` with the function code in x16, and `svc #9` for the debugger calls. All tasks run at EL1.
- The tick is TMR32 channel 12 (`0x0E00_00C0`, reload 6749 at 6.75 MHz), INTID 259, once a millisecond. The handler also clears the interrupt's pending bit in the distributor.
- The GIC is driven through the system registers with affinity routing. SGI 0 asks a core to reschedule, SGI 1 is a cross-call and SGI 2 runs timer events bound to a core. An enabled INTID with no handler sends the kernel to address 0.
- `svc #4` is the T-Monitor console: x16 = 2 prints the character in x0, 4 the string at x0. The kernel's handler does nothing, so its boot messages and errors only appear if the emulator traps the call.
- A crash stores the exception class, core and ELR at `0x0D15_2200` and `0x0D15_2208`, then resets the chip like loader1 does.
- 44 spinlocks shared with the other cores' code sit at PA `0x4_0004_0000`, `0x40` apart.
- `memset` clears with `DC ZVA` unless `DCZID_EL0.DZP` is set. The library also uses NEON, unaligned accesses and exclusive loads and stores. Four kernel delete calls read 8 bytes at PA 0.

The 32-bit timers are 20 channels at `0x0E00_0000` + n x `0x10`, plus channel 20 at `0x0DFF_6000`: a control word, the count at `+0x4` and reload values at `+0x8` and `+0xC`. The block is larger than the `0x20` bytes the device tree gives it.

## Storage

The flash is raw NAND. The camera's service interface reports 2048-byte pages with 64 spare bytes and 64 pages per 128 KiB block; the first of the six numbers it returns, 1916, isn't explained. The controller is Cadence's at `0x1980_0000`, with 1 KiB ECC sectors. The kernel has a Cadence NAND driver, but the node is disabled, so Linux never touches the flash. The application has its own NAND driver.

The eMMC host and the CFI NOR window in the tree are both disabled. The NAND's chip ID hasn't been read, and the boot area between `0x2_0000` and `0x8_0000` (`loader2` and `loader3`) isn't in any dump yet.

## Linux side

The kernel is 4.19.124, built with Linaro GCC 7.5, and carries its own configuration, which doesn't match the defconfig in Panasonic's source release. The shipping kernel has no Marvell Wi-Fi and no cpufreq, and it does have KGDB over the serial console. It has no sound, thermal, mailbox, TEE or SMMU support.

The root file system is `slram0`; `slram1` is mounted read-only at `/mnt/rfs2`. At boot `finit` loads two inter-CPU drivers, and userspace talks to the RTOS through `/dev/gcdrv`. The application starts the network, media and USB scripts itself.

Wi-Fi is a Qualcomm Atheros QCA9377, run by the qcacld driver over SDIO; the module matches SDIO vendor `0x0271`. The script that brings Wi-Fi up loads the SDHCI driver, which binds only to the host at `0x1983_0000`, so that host is probably the Wi-Fi link and not the card slot. Bluetooth loads AR3K-format firmware for the same chip, and the Bluetooth daemon opens `/dev/ttyUSI0`. Some init scripts still name MediaTek and Broadcom modules that the image doesn't contain; they're left over from older bodies.

The SD card has its own Panasonic driver, `sdd.ko`, with two channels, each with UHS-I and UHS-II register windows, exposed as `/dev/sdd0` and `/dev/sdd1`. It doesn't use the device tree: it maps channel 1's UHS-I registers at `0x1982_0000` (`0x254` bytes) and UHS-II registers at `0x1982_8000`, channel 2's at `0x1982_4000` and `0x1982_C000`, plus the debounce block at `0x1BA0_0000`, the clock selector at `0x0D15_2000` and both pin controllers. Panasonic's published device tree has the matching SDHCI 4.0 hosts at `0x1982_0000` and `0x1982_4000`, commented out. The RTOS doesn't touch the card until Linux is up: its card manager (`evm_cardmng.c`) waits for the Linux side before mounting, and the update file is opened as `%c:\%s.BIN` on the RTOS's own FAT layer.

USB is a DWC3 in device mode; the gadget enumerates as `04DA:2372`. A host mode driver and agent exist too.

`finit` opens `/dev/ttyUSI1`, which the shipped device tree doesn't create. Either that path is dead or something patches the tree before Linux starts.

## RTOS side

The application drives everything else, and the device tree doesn't describe any of it.

- Sensor: the ISO gain table is named for the Sony IMX410. The front end handles SLVS-EC, SLVS and MIPI D-PHY, and the SLVS-EC PHY has four lane register sets. The still mode list has 5984 x 4000, 16 pixels short of the published 6000 x 4000 each way.
- Display: the SoC's display controller drives parallel, MIPI DSI, LVDS and HDMI outputs, and the HDMI transmitter is built in. The LCD's driver chip gets its init tables over a clocked serial port. The captured body reports panel and picture revisions of 0.
- Audio: the codec register names match the WM8994 family, and the firmware calls the part CRUS. Linux has no sound support.
- Stabiliser: the accelerometer driver's name ends in "adi".
- Power: a power IC driver and an ADC that measures the battery voltage. The USB-C logic sits on I3C at address `0x1D`, with a Linux module of its own.
- Sub-microcontroller: on a UART, keeps the real-time clock, and its firmware can be updated. The kernel has an Epson RX-8025 RTC driver built in but no device for it.
- Lens: manual focus and zoom go out as LANC-style commands. The physical interface is unknown.
- Indicators: the firmware names power, self-timer, Wi-Fi and two SD card LEDs.
- Temperature: three readings, with separate overheat warnings for the body, the lens and Wi-Fi.

## What the application needs from the hardware

The emulator boots the application far enough to start its UI tasks. Each block below is modelled from the application's own driver code; the addresses in brackets are where to look.

- Sub-microcontroller: USIO channel 5 at `0x0E70_0050`, 4 Mbaud 8E1, no DMA. The SoC sends 8-byte frames; each answer has a fixed length per command and echoes the command in its first byte, and `0xFE` is a NAK. If a boot command fails, `loader1` resets the chip (`0x0820_24EC`). The application reads the input port only when the 0x56 poll reports bit 0, and keeps the screen dark until it has read it once. The real camera shows its first-start prompt right after power-on without a key press, so the controller must have that event pending at power-on; modelled that way, the time zone prompt appears 0.4 to 0.9 emulated seconds after power-on. Keys arrive as a port bit (MENU/SET is bit 12, active low) and as resistor ladders on its ADC channels: channel 10 has Up `0x9A0`, Down `0x2E2`, Right `0x688` and Left `0`; channel 11 has Cancel `0` and Playback `0x2E2`; channel 6 has Q.MENU `0` and DISP `0x2E2`. A ladder matches within `0xE0`. The mode dial is on channels 5 and 7, read on every key scan (`0x11CACB3B0`, channels `0x15` and `0x17` of the ADC API `0x11CAA3220`). Five ladder steps on each give ten positions: C1, C2, C3, iA and P on channel 5, S&Q, Creative Video, M, S and A on channel 7. The pairing comes from turning the emulated dial: every position changes live view's mode icon to the matching one, and C3 shows `C3-1`. The battery check (`0x11C7A01A0`) powers off below 6.43 V. Command `0x03` answers the board ID in byte 1 and the controller's firmware version in bytes 2 and 4 (`0x11CC76D90`); a firmware update needs board `0x0F` and expects version 1.05, the one in 2.1's `usbcharge` partition, so the model reports those.
- Real-time clock: the sub-microcontroller's. Command 0x44 reads it and 0x43 sets it, as hour, minute, second, day, month and year since 2000. The application reads it twice at boot and then only when the 0x56 poll reports bit 2 (`0x11CC784A0` sends 0x44 through `0x11CC79110`; `0x11CC9A4C0` keeps the reply). Bit 0 of the same poll makes it read the input port with 0x15, and bits 1, 3 and 4 go back with 0x57. `rtc_msec_ctrl.c` adds milliseconds from the 27 MHz timers, which only makes sense if the clock event comes every second, so the model raises bit 2 once a second. With that the Clock Set screen moves on with emulated time. The SoC has no RTC block of its own.
- Battery: the camera measures the two-cell battery three ways: the system controller's ADC channels 2 and 3, which the reply handler (`0x11CC75660`) scales by 25/100 and 271/1000 into hundredths of a volt, and channel 2 of the SoC's own ADC at `0x0DFF_5000`, which is in hundredths already. `bat_main.c` (`0x11C7A0CB0`) takes the lower of channel 3 and the SoC reading and counts the icon down a bar at 8.06, 7.75, 7.50, 7.14 and 6.78 V (table `0x10FA4B470`, stepped by `0x11C7A1960` after a hold time). While the camera is busy it holds the last reading, so a sudden drop shows only after the next power-on. Booted at 50, 25 and 10 percent on the emulator's curve, live view shows three, two and one bars; at 0 percent the camera powers off before the first screen.
- Power ICs: loader1 (`0x0820_0704`) writes fourteen register pairs to `0x6B` from a table at `0x0820_CF88`, then register `0x0C` (`0xE0` when bit 4 of the sub-microcontroller's register-file byte 13 is set, `0xF0` when it's clear), then six pairs to `0x66`. The application's `power_ic_v11_standard.c` (`0x11CB571E0` onwards) rewrites `0x6B` register `0x0C` and has a debug path that reads `0x66`, `0x68` and `0x6B` back. Neither checks the values, so the model is three plain register files.
- Dials and shutter are SoC pins. The control dial interrupts on pin 141 with direction on pin 198, the front dial on pins 199 and 124, and the shutter on pins 177 and 178.
- The front dial is a quadrature encoder. Pin 124 raises main EXIU input 25 (interrupt 100) and pin 199 always-on EXIU input 15 (interrupt 411); both handlers run the same routine (`0x11CAC9E40`), which reads both pins and counts one step per edge, up when A and B differ on an A edge or match on a B edge. Each step turns the menu one page, so one detent is one edge.
- The always-on pin controller's interrupt unit is at `0x0DFF_3000`, the `exiu` window of `pinctrl@dffb000` in Linux's device tree, with the same registers as the main one. Its 16 inputs raise GIC SPIs 364 to 379; the application numbers them 0 to 15 (`DD_EXIU`, `0x11CE355D0`).
- Touch: the panel's controller sits on I2C channel 2 at address `0x24` and pulls pin 0 (always-on EXIU input 0) low while a report waits. The driver (`touch_panel_inx2.c`, `0x11CCCF0E0` to `0x11CCD0B70`) reads two bytes, a little-endian report length, then reads the report again from the start, up to 27 bytes, and takes length / 10 as the number of touches. Touch records are 10 bytes at report offsets 7 and 17: ID in bits 0 to 4 of the first byte (`0x1F` for none), the event in bits 5 and 6 (1 down, 2 moved, 3 lifted), then x and y as little-endian panel pixels. The driver scales them to a 640 x 480 grid (x * 2 / 3, y * 3 / 4) and mirrors them when the monitor faces forward. This is the layout of Cypress TrueTouch reports.
- SD card: `sdd.ko`'s channel 1 drives a standard SDHCI 3.0 host at `0x1982_0000`, on GIC 221. Its registers from `0x100` up match Socionext's F_SDH30 layout in upstream Linux, and the driver only stores to them while it starts the card. There's no card-detect interrupt: the driver reads pin 176 (low with a card in) and present-state bit 16 before each transfer and every 50 ms during one, and pin 19 low means the card isn't write protected. Set-up data (CMD6, ACMD13, ACMD51) goes through the buffer port. Sectors go through 32-bit ADMA2 when capabilities bit 19 is set and byte `0xFF` isn't zero, with Auto CMD12 after multi-block transfers and the descriptor table at `0x1800_6000` in on-chip SRAM. `Sys_Addr_Get_Hw_Addr` turns a DRAM address into a bus address as `0x8000_0000 + (pa & 0x7FFF_FFFF)` and makes an `SMC 0x8200_C001` call each time to set the window. The emulated card answers ACMD41 without 1.8 V support, so the driver stays at default or high speed and never tunes. With a card in, live view shows the number of pictures left; taking it out shows dashes, and putting it back makes the driver start it again from CMD0. Firmware Update in the Setup menu says "File for firmware update cannot be found." with an empty card, and "Firmware version on the memory card is already installed." with the 2.1 update (`S9___V21.bin`) on it.
- The key scan reads its SoC-pin buttons through the GPIO API (`0x11CB52D20`) and a logical pin table (`0x11E1BB9F0`). Each is pressed while its line is low: shutter half press on pin 178 (logical `0x7A`), full press on pin 177 (`0x79`), video REC on pin 179 (`0x7B`) and exposure compensation on pin 112 (`0x4B`). With these lines left low the application sees the shutter held down. It then starts a capture when the first-start prompts close, and the capture never finishes without a sensor, so every later key is refused (key block `0x1_1655_28D6` bit 0, set through `0x11C9DDCE0`).
- The dial interrupts come through the main pin controller's interrupt unit at `0x0C86_F000`, the second `reg` of `pinctrl@d151000` in Linux's device tree. The application's driver (`DD_EXIU_*`, `0x11CE354A0` to `0x11CE360D0`) puts EIMASK at `0x00`, EIREQSTA at `0x08`, EIREQCLR at `0x10`, EILVL at `0x14` and EIEDG at `0x18`. Its inputs are numbered 16 to 31, each with two request bits (`n - 16` and `n`), and the key-scan module registers their handlers at interrupts 91 to 106 (`0x11CCD5080`). The control dial is input 24 at interrupt 99, set to fire on both edges; its handler (`0x11CCD4BE0`) counts a detent while pin 141 is low, +1 when pin 198 is low and -1 when it's high. Which way is clockwise isn't known.
- GPIO data registers: one 32-bit word per 16 pins, listed at `0x11E576A80`. Pins 0 to 47 are at `0x0DFF_B000`, `+0x4` and `+0xC`, pins 48 to 399 at `0x0D15_1010` onwards. A write sets the pins selected in the upper half to the lower half's levels. Pin 2 has to read high: the key scan (`0x11CACB3B0`) treats it low for over a second as a fault.
- SPI: three controllers at `0x0F00_0000` (driver `0x11CE3ED80`). Channel 1 carries SambaZ, the stabiliser's DSP. At boot the application downloads three blocks into it and reads back each block's checksum, the 32-bit sum of its big-endian words, with commands `0x66` and `0x67` (`0x11CBE5760`). A wrong checksum ends in a system error on screen.
- PRO, the image pipeline at `0x1600_0000`: many units with a trigger word that reads 3 while running and 2 while stopped. The sensor-top sync generators (triggers at `+0x800 + 0x100 * n`) raise vertical sync flags in `+0x164`, enabled by `+0x160`, on GIC interrupt 181. The camera's frame-driven tasks wait for them. F_B2R (`+0x22_0800`) refuses to start unless it reads idle.
- Address converters at `0x1664_0000`, sixteen instances from the table at `0x10F9D34F8`. A started port's trigger has to read 2 or 3.
- `IM_RDMA` at `0x164C_0000`: three channels whose triggers must read stopped at init.
- `IM_RSZ`, the resizer, at `0x1642_0000` (driver `im_rsz.c`, `0x11D3E4AC0` to `0x11D3EBC00`): three inputs at `+0x1000 + 0x100 * n` and five outputs at `+0x2000 + 0x100 * n`, each with its trigger at `+0x04`, interrupt enables at `+0x18` and flags at `+0x1C`, then a blend unit at `+0xC000` and two auto-kick units at `+0x1_1000 + 0x1000 * n`. Triggers read 2 in bits 1:0 while stopped, and the driver won't start or reset a unit that reads anything else. An input's trigger holds a mask of the cores it feeds in bits 12:8, and output n belongs to core n; nothing writes an output's trigger. The handler (`0x11D3E8E80`, GIC 171) reads the flags and writes back the bits it handled. Input flags are start (bit 0), end (bit 4) and two errors (bits 8 and 12); output flags are start (bit 20), end (bit 0) and two errors (bits 8 and 12). Playback stops its resize container with `ce_imgpipe_rsz_pause` (`0x11CDC04F0`), which polls the input's trigger until it reads stopped, with no time limit. The model completes a started job after 2 ms, a guess, without moving pixels. With it, Playback shows "No valid picture to play" on an empty card and returns to live view.
- Display controller at `0x1648_0000`, three instances `0x4000` apart; DISP1 drives the LCD. The interrupt handler is at `0x11D397130` on GIC 140 to 142.
- I2C at `0x0E00_5000`, `0x0E00_5400`, `0x0E00_5800` and `0x0DFF_7000`. Channel 1 has the power ICs and channel 2 the touch controller; nothing answers on channel 0, so it logs NACKs.
- The application's interrupt table (entries of `0x38` bytes, e.g. `0x10FAB5A40`) numbers interrupts one above the GIC IDs.

### The OSD is drawn by the GPU

The menu and every other on-screen display are drawn with OpenVG and EGL (`osd_trans_ovg.c`, `gmw_vg_ctrl.c`), rendered by the Vivante GPU at `0x16E0_0000` (register window `0x800`, from galcore's platform data at `0x11CE67F98`). The OSD planes themselves are 8 bits per pixel: 1024 x 640 for the LCD and 2048 x 1080 for the second plane, cleared to index 250.

galcore identifies the chip from its registers (`0x18`, `0x20`, `0x24`, `0xA8`, `0xE8`, `0x30`) and looks it up in a feature database of 199 entries covering most Vivante cores (`0x10FA78E48`). The application has no shader compiler, so OpenVG runs on a dedicated VG core and not on a 3D pipe.

The core is a GC355. Its registers were read on a running S9 (firmware 2.1) with the USB console's `dd`, where the GPU is identity mapped:

| offset | value | offset | value |
| --- | --- | --- | --- |
| `0x00` | `0x0007_0900` | `0x2C` | `0x1331_0900` |
| `0x04` | `0x7FFF_FFFF` | `0x30` | `0x0000_0408` |
| `0x14` | `0xFFFF_FFFF` | `0x34` | `0x0024_207F` |
| `0x18` | `0x0301_0000` | `0x74` | `0x0101_0104` |
| `0x1C` | `0x1E2C_7CC8` | `0x84` | `0x0010_0000` |
| `0x20` | `0x0000_0355` (model) | `0x98` | `0x0000_0015` |
| `0x24` | `0x0000_1217` (revision) | `0xA4` | `0x0011_1104` |
| `0x28` | `0x2018_0929` (date) | `0xA8` | `0x0300_3550` (product) |

`0x00` to `0xFC` reads safely. A read of `0x640` to `0x6FC` hung the camera and it had to be power cycled, so don't read past `0x100` that way.

With these values galcore accepts the chip. galcore's `irqLineVG` is 151, read from its arguments at `0x1_1775_A470 + 0x4C` on the camera.

#### Front end

The kernel half of galcore matches Vivante's MIT/GPL VG driver (6.4.11, `hal/kernel/archvg/`), so the front end follows it:

- The driver writes `0x14` = `0xFFFF_FFFF` (interrupt enable), then a GPU address to `0x500` and a length in 64-bit units to `0x504`, which starts the front end.
- Commands are FE 2.0, opcode in bits 31:28: `0` END (bits 4:0 an interrupt bit), `1`/`2` semaphore and stall, `3` STATE (count in 27:16, state index in 11:0, data follows, padded to 8 bytes), `4` DATA (count in 64-bit units, path data follows), `5` FETCH, `6` CALL, `7` RETURN, `8` NOP, `9` RESTART. Opcodes 4 and 8 aren't in the kernel driver; they come from the application's user half (`0x11CE8FCF0`, `0x11CE90690`) and the logged streams.
- A STATE write to `0x0E01` is an EVENT: its bits 4:0 set an interrupt bit. END(13) closes every submit.
- `0x10` holds the raised bits and reading it clears them.
- GPU addresses with bit 31 set are DRAM offsets (`0xA3C9_A340` is `0x4_23C9_A340`). With bits 1:0 = 2 an address goes through the MMUv1 table at `0x400`: 32-bit entries, 4 KiB pages.

#### VG pipe

The pixel pipe's states (`0x0A00` to `0x0AC2`) come from the application's closed user half (`gcoVGHARDWARE`, `0x11CE88510` to `0x11CE92A90`), the enums in the MIT/GPL headers, and a check against a frame the camera drew. The ones the menu uses:

| State | Use |
| --- | --- |
| `0A00` | Primitive (1 rectangle, 2/3 path), blend in 11:8, image mode in 14:12, paint type in 25:24 |
| `0A02` | Solid colour, bytes R, G, B, A |
| `0A10` to `0A13` | Target format, address, stride, size. Bit 16 clear means y grows upwards from the last row |
| `0A18`, `0A1C`, `0A20` | Projective image matrix, in pixels to normalised image coordinates |
| `0A24` to `0A2F` | Two sampler units (paint, image): format, swizzle, tiling, filter, address, stride, origin, size |
| `0A34` | Masked word: quality (3 = 4x4 multisampling), fill rule, path data type |
| `0A3B`, `0A3C` | Path coordinate scale and bias |
| `0A40` to `0A45` | User to surface matrix |

Path data is a byte stream: a command byte (low five bits are the OpenVG segment), then coordinates aligned to their size. Draws happen on DATA.

The camera renders the menu into 960 x 640 window buffers with 32-bit pixels in R, G, B, A order (`0x1_24C9_A100` and `0x1_24EF_2100` on the console). A buffer read on the camera with the setup menu open matches the emulator's colours and layout. Anti-aliased edges have 16 coverage levels, which fits 4x4 multisampling. Exact rounding is still open.

#### Scan-out

The display task hands the window buffer to DISP1's graphics channels through `IM_DISP_Set_OSD_Area_Addr` (`0x11D395D30`): address at channel + `0x440`, stride at + `0x580`, size at + `0x400`, channels at `0x1648_6000` and `0x1648_7000`.

The LCD's display task waits for a frame interrupt before it does any of this. `IM_DISP`'s handler (`0x11D397130`) maps interrupt flag bit 24 to cause `0x11`, whose callback (`0x11D367550`) wakes the task. The model raises it with vertical sync.


The S9 firmware's UPD header carries the platform code `MC8259` and has 55 partitions. Compared to the S5II it has a larger `lut_data` partition, no `lut2_data`, `grid_data` or `music`, and an S9-only `dsh_adj` partition. The generation before the S5II (S1, S1H, S5) ran Linux; the S5II generation's images have no kernel or root filesystem partitions. The S9 still runs Linux, though: its kernel, device tree and both root file systems sit inside `program`. Details in [firmware.md](firmware.md).

### Bringing the kernel up

The device tree in the `program` partition leaves `bootargs` without a console, so the kernel prints nothing. The line the emulator patches in is `novem_s9::boot::BRINGUP_CMDLINE`, and every part of it comes from the image itself or from what the kernel prints while it runs:

- `console=ttyUSI0 earlycon=mlb_usio,0xe700010` — the node the device tree calls `e700010.usio_uart`, which the kernel probes as `ttyUSI0` at MMIO `0xe700010`.
- `root=/dev/mtdblock0` with `slram=slram0,0x4012A0000,+0x00400000,slram1,0x4016A0000,+0x02060000` — the two RAM disks the root filesystem is built from, at the addresses the kernel's `slram` driver is given.
- `rdinit=/sbin/finit` — the camera's init, which the kernel then reports as `Run /sbin/init as init process`.

With that line the kernel mounts the squashfs root read-only on device 31:0 and starts init. The `bootargs` property is fixed length, so the line has to fit: it is 150 bytes, and a longer one has to drop a disk or shorten `earlycon`.

## Still unknown

| What | What would settle it |
| --- | --- |
| DRAM size and maker | The console's memory log and the factory screen's DRAM maker line |
| CPU clock | A live clock dump, or the application's DVFS tables |
| NAND chip | Its ID, read on the camera |
| I2C devices and addresses | A sweep with the console's register read commands |
| Touch controller part, LCD driver, gyro, power IC, codec parts | Board photos |
| What the power IC registers do | The power IC datasheets, once the parts are known |
| Sub-microcontroller part and UART | The application's UART task, or board photos |
| Lens interface | A logic analyser on the mount contacts |
| GC355 rounding, gradients, masks, the FILTER and SUBTRACT blends | More frames read off the camera's window buffers, compared pixel by pixel |
| How DISP1 blends its two graphics channels | Its blend registers, read over the console with a known frame on screen |
| `loader2` and `loader3` in flash | A service-interface read of `0x2_0000` to `0x8_0000` |

## Sources

- Panasonic DC-S9 specifications (panasonic.com spec pages) and owner's manual DVQP3138.
- Panasonic's product photos of the black DC-S9 (rear, top, rear with the monitor open): control positions, mode dial order, and the GUI's measurements.
- DPReview, "Panasonic Lumix DC-S9 in-depth review", November 2024 (LCD resolution 960 x 640).
- Kolari Vision, "Panasonic Lumix S9 Teardown and Disassembly", November 2024.
- ShaoCI-Hz/lumix-fullframe-reverse on GitHub (CC BY-NC 4.0): UPD format, cross-model partition comparison, lens firmware analysis. We use its published facts, not its code.
- DC-S9 firmware 2.1: the kernel's and U-Boot's device trees, the kernel's embedded configuration, the root file systems, and names in the application image.
- Service console captures from a DC-S9 running firmware 2.1: register dumps, the command list, and the NAND geometry from the service interface.
- Panasonic's open-source release for the DC-S9 (https://ospo.panasonic.com/oss/dsc/DC-S9.html): Linux 4.19.124 and U-Boot 2019.07 sources and configurations.
