// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Novem contributors

use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use clap::{Parser, Subcommand};
use novem_firmware::{Format, entropy, isa, plf, upd, update};
use novem_s9::card_image::Baseline;
use novem_s9::install::FLASH_LEN as NEW_FLASH_LEN;
use novem_s9::spec::{self, Confidence};
use novem_s9::{BootOptions, ClockTime, InputEvent, Machine, RunState, private};

#[derive(Debug, Parser)]
#[command(
    name = "novem",
    version,
    about = "Tools for Hesperus Novem, the DC-S9 emulator"
)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

// Parsed once at start-up, so the size of `Run` doesn't matter.
#[allow(clippy::large_enum_variant)]
#[derive(Debug, Subcommand)]
enum Command {
    /// Firmware container tools.
    #[command(subcommand)]
    Fw(FwCommand),
    /// Entropy map and instruction-set guess for a plaintext blob.
    Probe {
        file: PathBuf,
        #[arg(long, value_parser = parse_number, default_value = "0")]
        offset: u64,
        #[arg(long, value_parser = parse_number)]
        length: Option<u64>,
        #[arg(long, value_parser = parse_number, default_value = "65536")]
        window: u64,
        #[arg(long)]
        json: bool,
    },
    /// Check what's in the private folder and what's still missing.
    Private {
        #[arg(long, default_value = "private")]
        dir: PathBuf,
        /// Create the expected folder layout.
        #[arg(long)]
        init: bool,
        #[arg(long)]
        json: bool,
    },
    /// List the S9 hardware blocks and how much we know about each.
    Hw,
    /// Power on the machine headless and run some frames.
    Run {
        /// Raw flash image to boot from.
        #[arg(long)]
        flash: Option<PathBuf>,
        /// Boot from a standalone `program` partition image instead.
        #[arg(long)]
        program: Option<PathBuf>,
        #[arg(long, default_value_t = 60)]
        frames: u64,
        /// Echo UART output to stdout while the firmware runs.
        #[arg(long)]
        console: bool,
        /// Stop once the firmware has run this many instructions.
        #[arg(long)]
        instructions: Option<u64>,
        /// Print CPU registers and the last instructions executed.
        #[arg(long)]
        state: bool,
        /// Replace the kernel command line in the device tree.
        #[arg(long)]
        cmdline: Option<String>,
        /// Dump memory after the run, as `address:length` in hex, or `address:length:file` to write raw bytes; separate several with commas.
        #[arg(long)]
        dump: Option<String>,
        /// Boot the whole camera: the application on cores 0 to 2 and
        /// Linux on core 3, instead of Linux alone.
        #[arg(long)]
        camera: bool,
        /// Translate a virtual address after the run, as `core:address`.
        #[arg(long)]
        translate: Option<String>,
        /// Input to send while running, as `instructions:event` with the
        /// instruction count in decimal; separate several with commas.
        /// Events: `press:BUTTON`, `release:BUTTON`, `tap:BUTTON[:INSTRUCTIONS]`,
        /// `rotate:DIAL:DETENTS`, `mode:POSITION` (iA, P, A, S, M, CV, S&Q,
        /// C1 to C3), `touch:X:Y` and `untouch` in LCD pixels,
        /// `battery:PERCENT`, `shutter:half|full|off`, `lcd`, which saves the
        /// LCD next to --lcd, `save`, and `eject` and `insert` for the
        /// --card card.
        /// Needs --instructions.
        #[arg(long)]
        input: Option<String>,
        /// Write the LCD to this PNG file after the run.
        #[arg(long)]
        lcd: Option<PathBuf>,
        /// Carry on from a state saved by --save-state. Boot the same image
        /// the same way as the run that saved it; instruction counts in
        /// --instructions and --input continue from the saved run.
        #[arg(long)]
        load_state: Option<PathBuf>,
        /// Save the machine to this file after the run. A `save` item in
        /// --input saves it next to this path during the run.
        #[arg(long)]
        save_state: Option<PathBuf>,
        /// Write the flash chip out as an installed flash image after the
        /// run, with everything the camera wrote to it. Needs --camera.
        #[arg(long)]
        save_flash: Option<PathBuf>,
        /// Start the camera's clock at this local time, as
        /// `2026-01-01T12:00:00`, or `now`. Runs are repeatable only with
        /// a fixed time, so the default is 2026-01-01 12:00.
        #[arg(long)]
        clock: Option<String>,
        /// Put in an SD card holding this folder's files. Files the camera
        /// writes are copied back into it after the run. A loaded state
        /// keeps the card it was saved with; one saved with an empty slot
        /// gets this card after loading.
        #[arg(long)]
        card: Option<PathBuf>,
    },
}

#[derive(Debug, Subcommand)]
enum FwCommand {
    /// Show header, partition table and integrity checks.
    Info {
        file: PathBuf,
        /// Also compute entropy per partition (slow on big images).
        #[arg(long)]
        entropy: bool,
        #[arg(long)]
        json: bool,
    },
    /// Write partitions out as separate files plus a manifest.
    Extract {
        file: PathBuf,
        /// Defaults to private/extracted/<file name>.
        #[arg(long)]
        out: Option<PathBuf>,
        /// Only these partitions. Repeat for more.
        #[arg(long = "partition")]
        partitions: Vec<String>,
    },
    /// Write every partition's plaintext out, decrypting the encrypted ones.
    Decrypt {
        file: PathBuf,
        #[arg(long)]
        out: PathBuf,
        /// Hex text file with the 16-byte AES key.
        #[arg(long)]
        key_file: Option<PathBuf>,
    },
    /// Verify an update image and write it into a raw flash image.
    Apply {
        file: PathBuf,
        /// Raw flash image. Created at 256 MiB if it does not exist.
        #[arg(long)]
        flash: PathBuf,
        /// Hex text file with the 16-byte AES key.
        #[arg(long)]
        key_file: Option<PathBuf>,
        /// Hex text file with the 64-byte verifying key, X||Y.
        #[arg(long)]
        pubkey: Option<PathBuf>,
        /// Skip the signature check. The per-partition digests still apply.
        #[arg(long)]
        no_verify_signature: bool,
        /// Check everything and report, without touching the flash file.
        #[arg(long)]
        dry_run: bool,
    },
    /// Show or change the firmware version an installed flash image
    /// reports. A lower one lets the camera install an update of the
    /// version it runs, to test the update.
    Version {
        /// Installed flash image, changed in place.
        flash: PathBuf,
        /// New version, such as 2.0.
        #[arg(long)]
        set: Option<String>,
    },
}

fn parse_number(s: &str) -> Result<u64, String> {
    let s = s.replace('_', "");
    let parsed = match s.strip_prefix("0x").or_else(|| s.strip_prefix("0X")) {
        Some(hex) => u64::from_str_radix(hex, 16),
        None => s.parse(),
    };
    parsed.map_err(|e| format!("'{s}': {e}"))
}

fn main() -> Result<()> {
    match Cli::parse().command {
        Command::Fw(FwCommand::Info {
            file,
            entropy,
            json,
        }) => fw_info(&file, entropy, json),
        Command::Fw(FwCommand::Extract {
            file,
            out,
            partitions,
        }) => fw_extract(&file, out, &partitions),
        Command::Fw(FwCommand::Decrypt {
            file,
            out,
            key_file,
        }) => fw_decrypt(&file, &out, key_file.as_deref()),
        Command::Fw(FwCommand::Apply {
            file,
            flash,
            key_file,
            pubkey,
            no_verify_signature,
            dry_run,
        }) => fw_apply(
            &file,
            &flash,
            key_file.as_deref(),
            pubkey.as_deref(),
            !no_verify_signature,
            dry_run,
        ),
        Command::Fw(FwCommand::Version { flash, set }) => fw_version(&flash, set.as_deref()),
        Command::Probe {
            file,
            offset,
            length,
            window,
            json,
        } => probe(&file, offset, length, window, json),
        Command::Private { dir, init, json } => private_report(&dir, init, json),
        Command::Hw => {
            hardware();
            Ok(())
        }
        Command::Run {
            flash,
            program,
            frames,
            console,
            instructions,
            state,
            cmdline,
            dump,
            camera,
            translate,
            input,
            lcd,
            load_state,
            save_state,
            save_flash,
            clock,
            card,
        } => run(
            frames,
            flash.as_deref(),
            program.as_deref(),
            console,
            instructions,
            state,
            cmdline.as_deref(),
            dump.as_deref(),
            camera,
            translate.as_deref(),
            input.as_deref(),
            lcd.as_deref(),
            States {
                load: load_state.as_deref(),
                save: save_state.as_deref(),
                flash: save_flash.as_deref(),
            },
            clock.as_deref(),
            card.as_deref(),
        ),
    }
}

/// Where `run` loads and saves machine states, and writes the flash.
#[derive(Debug, Clone, Copy)]
struct States<'a> {
    load: Option<&'a Path>,
    save: Option<&'a Path>,
    flash: Option<&'a Path>,
}

/// Something `--input` asks for at a point in the run.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Action {
    Send(InputEvent),
    SaveLcd,
    SaveState,
    Eject,
    Insert,
}

/// Instructions between the press and release of a `tap`.
const TAP_INSTRUCTIONS: u64 = 400_000_000;

fn fw_version(path: &Path, set: Option<&str>) -> Result<()> {
    use novem_s9::install::{installed_version, parse_version, set_installed_version};
    let show = |version: u16| format!("{}.{:02x}", version >> 8, version & 0xFF);
    let mut flash = read(path)?;
    let Some(new) = set else {
        let version = installed_version(&flash).context("no version block in this flash image")?;
        println!("Version       {}", show(version));
        return Ok(());
    };
    let version =
        parse_version(new).with_context(|| format!("'{new}' isn't a version like 2.0"))?;
    let old = set_installed_version(&mut flash, version)?;
    fs::write(path, &flash).with_context(|| format!("writing {}", path.display()))?;
    println!("Version       {} -> {}", show(old), show(version));
    Ok(())
}

/// Writes the camera's flash chip to `path` as an installed flash image.
fn save_flash(machine: &Machine, path: &Path) -> Result<()> {
    let Some(nand) = machine.flash() else {
        bail!("--save-flash needs a --camera run");
    };
    let image = nand
        .lock()
        .map_err(|_| anyhow::anyhow!("flash lock poisoned"))?
        .export_image()
        .context("the flash has no valid partition table")?;
    fs::write(path, &image).with_context(|| format!("writing {}", path.display()))?;
    println!(
        "Flash         {} ({} MiB)",
        path.display(),
        image.len() >> 20
    );
    Ok(())
}

/// A card built from `folder`, and what was on it, for [`sync_card`].
fn build_card(folder: &Path) -> Result<(novem_core::sd::SdCard, Baseline)> {
    let built = novem_s9::card_image::build(folder)
        .with_context(|| format!("building a card from {}", folder.display()))?;
    for item in &built.skipped {
        println!("Card skipped  {item}");
    }
    Ok((
        novem_core::sd::SdCard::new(Box::new(built.store)),
        built.baseline,
    ))
}

/// Copies what the camera wrote back to the card's folder.
fn sync_card(card: &mut novem_core::sd::SdCard, folder: &Path, baseline: Option<&Baseline>) {
    match novem_s9::card_image::sync_to_folder(card.store_mut(), folder, baseline) {
        Ok(synced) => {
            println!(
                "Card synced   {} file(s) to {}",
                synced.written,
                folder.display()
            );
            for item in synced.failed {
                println!("Card failed   {item}");
            }
        }
        Err(error) => println!("Card synced   failed, the card's files can't be read: {error}"),
    }
}

/// Parses `--clock`: a civil date and time, or `now` for the host's.
fn parse_clock(spec: &str) -> Result<ClockTime> {
    let time = if spec == "now" {
        jiff::ZonedDateTime::now().datetime()
    } else {
        spec.parse::<jiff::civil::DateTime>()
            .with_context(|| format!("--clock {spec}"))?
    };
    if !(2000..=2099).contains(&time.year()) {
        bail!("--clock: the camera's clock runs from 2000 to 2099");
    }
    Ok(ClockTime {
        year: time.year() as u16,
        month: time.month() as u8,
        day: time.day() as u8,
        hour: time.hour() as u8,
        minute: time.minute() as u8,
        second: time.second() as u8,
    })
}

/// Parses `--input`: `instructions:event` items, sorted by time.
fn parse_inputs(spec: &str) -> Result<Vec<(u64, Action)>> {
    use novem_s9::{Button, Dial, ShutterStage};
    let button = |name: &str| -> Result<Button> {
        Ok(match name.to_ascii_lowercase().as_str() {
            "menu" | "set" | "menuset" => Button::MenuSet,
            "up" => Button::Up,
            "down" => Button::Down,
            "left" => Button::Left,
            "right" => Button::Right,
            "cancel" | "back" => Button::CancelDelete,
            "qmenu" | "q" => Button::QuickMenu,
            "disp" => Button::Disp,
            "play" | "playback" => Button::Playback,
            "rec" => Button::VideoRec,
            "afon" => Button::AfOn,
            other => bail!("unknown button {other}"),
        })
    };
    let mut events = Vec::new();
    for item in spec.split(',').filter(|item| !item.trim().is_empty()) {
        let parts: Vec<&str> = item.trim().split(':').collect();
        let at: u64 = parts[0].parse().context("--input time")?;
        match parts.get(1..).unwrap_or_default() {
            ["lcd"] => events.push((at, Action::SaveLcd)),
            ["shutter", stage] => {
                let stage = match *stage {
                    "half" => ShutterStage::Half,
                    "full" => ShutterStage::Full,
                    "off" | "released" => ShutterStage::Released,
                    other => bail!("unknown shutter stage {other}"),
                };
                events.push((at, Action::Send(InputEvent::Shutter(stage))));
            }
            ["power", state] => {
                let on = match *state {
                    "on" => true,
                    "off" => false,
                    other => bail!("unknown power state {other}"),
                };
                events.push((at, Action::Send(InputEvent::Power(on))));
            }
            ["save"] => events.push((at, Action::SaveState)),
            ["eject"] => events.push((at, Action::Eject)),
            ["insert"] => events.push((at, Action::Insert)),
            ["press", name] => events.push((at, Action::Send(InputEvent::Press(button(name)?)))),
            ["release", name] => {
                events.push((at, Action::Send(InputEvent::Release(button(name)?))));
            }
            ["tap", name] | ["tap", name, _] => {
                let held = match parts.get(3) {
                    Some(held) => held.parse().context("--input tap length")?,
                    None => TAP_INSTRUCTIONS,
                };
                events.push((at, Action::Send(InputEvent::Press(button(name)?))));
                events.push((at + held, Action::Send(InputEvent::Release(button(name)?))));
            }
            ["touch", x, y] => events.push((
                at,
                Action::Send(InputEvent::Touch {
                    x: x.parse().context("--input touch x")?,
                    y: y.parse().context("--input touch y")?,
                }),
            )),
            ["untouch"] => events.push((at, Action::Send(InputEvent::TouchRelease))),
            ["battery", percent] => events.push((
                at,
                Action::Send(InputEvent::Battery(
                    percent.parse().context("--input battery percent")?,
                )),
            )),
            ["mode", name] => {
                let position = novem_s9::ModeDial::ALL
                    .into_iter()
                    .find(|mode| mode.short().eq_ignore_ascii_case(name))
                    .with_context(|| format!("unknown mode dial position {name}"))?;
                events.push((at, Action::Send(InputEvent::ModeDial(position))));
            }
            ["rotate", dial, detents] => {
                let dial = match *dial {
                    "front" => Dial::Front,
                    "control" | "rear" => Dial::Control,
                    other => bail!("unknown dial {other}"),
                };
                events.push((
                    at,
                    Action::Send(InputEvent::Rotate {
                        dial,
                        detents: detents.parse().context("--input detents")?,
                    }),
                ));
            }
            _ => bail!("bad --input item {item}"),
        }
    }
    events.sort_by_key(|(at, _)| *at);
    Ok(events)
}

fn save_lcd(machine: &mut Machine, path: &Path) -> Result<()> {
    if !machine.cores_empty() {
        machine.scan_out();
    }
    let screen = machine.lcd();
    image::save_buffer(
        path,
        screen.as_bytes(),
        screen.width() as u32,
        screen.height() as u32,
        image::ColorType::Rgba8,
    )
    .with_context(|| format!("writing {}", path.display()))
}

fn read(path: &Path) -> Result<Vec<u8>> {
    fs::read(path).with_context(|| format!("reading {}", path.display()))
}

fn fw_info(path: &Path, with_entropy: bool, json: bool) -> Result<()> {
    let data = read(path)?;
    match novem_firmware::detect(&data) {
        Format::Upd => upd_info(&data, with_entropy, json),
        Format::Plf => plf_info(&data, json),
        Format::Unknown => bail!(
            "{}: not a UPD or PLF file (first bytes {:02x?})",
            path.display(),
            &data[..data.len().min(8)]
        ),
    }
}

#[derive(serde::Serialize)]
struct UpdInfo<'a> {
    header: &'a upd::Header,
    geometry: Option<upd::Geometry>,
    partitions: Vec<PartitionInfo<'a>>,
    report: upd::Report,
}

#[derive(serde::Serialize)]
struct PartitionInfo<'a> {
    #[serde(flatten)]
    partition: &'a upd::Partition,
    entropy: Option<f64>,
    class: Option<entropy::Class>,
}

fn upd_info(data: &[u8], with_entropy: bool, json: bool) -> Result<()> {
    let image = upd::Image::parse(data)?;
    let report = image.check();
    let partitions: Vec<_> = image
        .partitions
        .iter()
        .map(|p| {
            let bytes = with_entropy
                .then(|| image.partition_bytes(p).ok())
                .flatten();
            PartitionInfo {
                partition: p,
                entropy: bytes.map(entropy::shannon),
                class: bytes.map(entropy::classify),
            }
        })
        .collect();

    if json {
        let info = UpdInfo {
            header: &image.header,
            geometry: image.geometry,
            partitions,
            report,
        };
        println!("{}", serde_json::to_string_pretty(&info)?);
        return Ok(());
    }

    let h = &image.header;
    println!("Format        UPD (Panasonic body firmware)");
    println!(
        "Model ID      {} ({})",
        h.model_id,
        h.model_name.unwrap_or("unknown model")
    );
    match h.build_stamp {
        Some(stamp) => println!("Build stamp   {stamp} (raw {:#010x})", h.build_stamp_raw),
        None => println!("Build stamp   raw {:#010x}", h.build_stamp_raw),
    }
    println!("Block size    {}", h.block_size);
    println!(
        "Inner image   {:#x} + {:#x} bytes, file is {} bytes ({})",
        h.inner_offset,
        h.image_data_size,
        report.file_len,
        ok(report.size_matches_header)
    );
    println!(
        "CRC-32        {:#010x} stored, {:#010x} computed ({})",
        h.checksum,
        report.crc32_of_payload,
        ok(report.crc32_matches_checksum)
    );
    println!(
        "Signature     {}",
        if h.signature_hex.is_some() {
            format!(
                "64 bytes at {:#x}, covers {:#x}..{:#x}",
                upd::SIGNATURE_OFFSET,
                update::SIGNED_RANGE.start,
                update::SIGNED_RANGE.end
            )
        } else {
            "not present".to_owned()
        }
    );
    match image.geometry {
        Some(geometry) => println!(
            "Payload       offset {:#x}, size {:#x}, {} table entries",
            image.payload_offset().unwrap_or(0),
            geometry.payload_size,
            geometry.entry_count
        ),
        None => println!("Payload       unknown, no container entry"),
    }
    println!();
    println!(
        "{:>3}  {:<14} {:>10} {:>10}  {:<10} {:<32} {:<14} {}",
        "#",
        "name",
        "size",
        "dest addr",
        "type",
        "iv",
        "digest",
        if with_entropy { "entropy" } else { "" }
    );
    for (info, check) in partitions.iter().zip(&report.digests) {
        let p = info.partition;
        let entropy = match (info.entropy, info.class) {
            (Some(e), Some(c)) => format!("{e:.3} {}", c.label()),
            _ => String::new(),
        };
        println!(
            "{:>3}  {:<14} {:>10} {:>#10x}  {:<10} {:<32} {:<14} {}",
            p.index,
            p.name,
            p.size,
            p.dest_addr,
            p.kind.label(),
            p.iv_hex(),
            digest_label(check.result),
            entropy
        );
    }
    if !report.layout_issues.is_empty() {
        println!();
        println!("Layout notes:");
        for issue in &report.layout_issues {
            println!("  - {issue}");
        }
    }
    Ok(())
}

fn digest_label(result: upd::DigestResult) -> &'static str {
    match result {
        upd::DigestResult::Verified => "ok",
        upd::DigestResult::Mismatch => "MISMATCH",
        upd::DigestResult::NeedsDecryption => "needs key",
        upd::DigestResult::Empty => "empty",
        upd::DigestResult::OutOfBounds => "out of bounds",
    }
}

fn ok(good: bool) -> &'static str {
    if good { "ok" } else { "MISMATCH" }
}

fn plf_info(data: &[u8], json: bool) -> Result<()> {
    let image = plf::Image::parse(data)?;
    let body = image.body();
    if json {
        println!("{}", serde_json::to_string_pretty(&image)?);
        return Ok(());
    }
    println!("Format        PLF (L-mount lens firmware)");
    println!("Size          {} bytes", image.len);
    println!(
        "Header        {} bytes (end marker at {:#x})",
        image.body_offset, image.eoh_offset
    );
    println!(
        "Body entropy  {:.3} ({})",
        entropy::shannon(body),
        entropy::classify(body).label()
    );
    let probe = isa::probe(body);
    println!(
        "ISA guess     {}",
        probe
            .best
            .map_or("inconclusive".to_owned(), |i| i.to_string())
    );
    Ok(())
}

fn fw_extract(path: &Path, out: Option<PathBuf>, only: &[String]) -> Result<()> {
    let data = read(path)?;
    let image = upd::Image::parse(&data)?;
    let out = out.unwrap_or_else(|| {
        let stem = path
            .file_name()
            .map_or("firmware".into(), |n| n.to_string_lossy());
        Path::new("private/extracted").join(stem.as_ref())
    });
    for name in only {
        if image.partition(name).is_none() {
            bail!("no partition named '{name}'");
        }
    }
    fs::create_dir_all(&out).with_context(|| format!("creating {}", out.display()))?;
    let mut manifest = Vec::new();
    for p in &image.partitions {
        if p.size == 0 || (!only.is_empty() && !only.contains(&p.name)) {
            continue;
        }
        let bytes = image.partition_bytes(p)?;
        let file = out.join(format!("{:02}_{}.bin", p.index, p.name));
        fs::write(&file, bytes).with_context(|| format!("writing {}", file.display()))?;
        println!("{:>12}  {}", p.size, file.display());
        manifest.push(p);
    }
    let manifest_path = out.join("manifest.json");
    fs::write(&manifest_path, serde_json::to_vec_pretty(&manifest)?)?;
    println!("manifest      {}", manifest_path.display());
    Ok(())
}

/// Reads a hex text file, ignoring whitespace. `chars` is the expected number
/// of hex digits, so a 16-byte key wants 32 and a 64-byte public key wants 128.
fn read_hex_file(path: &Path, chars: usize) -> Result<Vec<u8>> {
    let text = fs::read_to_string(path).with_context(|| format!("reading {}", path.display()))?;
    let compact: String = text.chars().filter(|c| !c.is_whitespace()).collect();
    if compact.len() != chars {
        bail!(
            "{}: expected {chars} hex digits, found {}",
            path.display(),
            compact.len()
        );
    }
    parse_hex(&compact).with_context(|| format!("parsing {}", path.display()))
}

fn parse_hex(text: &str) -> Result<Vec<u8>> {
    if !text.len().is_multiple_of(2) {
        bail!("hex text has an odd number of digits");
    }
    let digit = |c: char| c.to_digit(16).map(|d| d as u8);
    text.chars()
        .collect::<Vec<_>>()
        .chunks(2)
        .map(|pair| {
            let (hi, lo) = (digit(pair[0]), digit(pair[1]));
            match (hi, lo) {
                (Some(hi), Some(lo)) => Ok((hi << 4) | lo),
                _ => bail!("'{}' is not a hex digit", pair.iter().collect::<String>()),
            }
        })
        .collect()
}

fn read_key_file(path: Option<&Path>) -> Result<Option<[u8; 16]>> {
    let Some(path) = path else {
        return Ok(None);
    };
    let bytes = read_hex_file(path, 32)?;
    let key: [u8; 16] = bytes
        .try_into()
        .map_err(|_| anyhow::anyhow!("{}: not a 16-byte key", path.display()))?;
    Ok(Some(key))
}

fn read_pubkey_file(path: Option<&Path>) -> Result<Option<[u8; 64]>> {
    let Some(path) = path else {
        return Ok(None);
    };
    let bytes = read_hex_file(path, 128)?;
    let key: [u8; 64] = bytes
        .try_into()
        .map_err(|_| anyhow::anyhow!("{}: not a 64-byte public key", path.display()))?;
    Ok(Some(key))
}

fn needs_key(image: &upd::Image) -> usize {
    image
        .partitions
        .iter()
        .filter(|p| p.size > 0 && p.is_encrypted())
        .count()
}

#[derive(serde::Serialize)]
struct DecryptedPartition {
    index: usize,
    name: String,
    size: u32,
    dest_addr: u32,
    encrypted: bool,
    file: String,
    sha256: String,
    digest_ok: bool,
}

fn fw_decrypt(path: &Path, out: &Path, key_file: Option<&Path>) -> Result<()> {
    let data = read(path)?;
    let image = upd::Image::parse(&data)?;
    let encrypted = needs_key(&image);
    let key = read_key_file(key_file)?;
    if encrypted > 0 && key.is_none() {
        bail!(
            "{encrypted} encrypted partition(s) in {}: pass --key-file with the 16-byte AES key",
            path.display()
        );
    }
    let key = key.unwrap_or([0u8; 16]);
    fs::create_dir_all(out).with_context(|| format!("creating {}", out.display()))?;

    let mut manifest = Vec::new();
    for partition in image.partitions.iter().filter(|p| p.size > 0) {
        let plaintext = update::decrypt_partition(&image, partition, &key)?;
        let file_name = format!(
            "{}_{}_{}.bin",
            partition.index, partition.name, partition.size
        );
        let file = out.join(&file_name);
        fs::write(&file, &plaintext).with_context(|| format!("writing {}", file.display()))?;
        let digest = sha256_hex(&plaintext);
        let digest_ok = digest == partition.digest_hex();
        println!(
            "{:>12}  {:<14} {}  {}",
            partition.size,
            partition.name,
            if digest_ok { "ok" } else { "DIGEST MISMATCH" },
            file.display()
        );
        manifest.push(DecryptedPartition {
            index: partition.index,
            name: partition.name.clone(),
            size: partition.size,
            dest_addr: partition.dest_addr,
            encrypted: partition.is_encrypted(),
            file: file_name,
            sha256: digest,
            digest_ok,
        });
    }
    let manifest_path = out.join("manifest.json");
    fs::write(&manifest_path, serde_json::to_vec_pretty(&manifest)?)?;
    println!("manifest      {}", manifest_path.display());
    Ok(())
}

fn sha256_hex(bytes: &[u8]) -> String {
    novem_firmware::sha256_hex(bytes)
}

fn fw_apply(
    path: &Path,
    flash_path: &Path,
    key_file: Option<&Path>,
    pubkey_file: Option<&Path>,
    verify_signature: bool,
    dry_run: bool,
) -> Result<()> {
    let data = read(path)?;
    let image = upd::Image::parse(&data)?;
    let encrypted = needs_key(&image);
    let key = read_key_file(key_file)?;
    if encrypted > 0 && key.is_none() {
        bail!(
            "{encrypted} encrypted partition(s) in {}: pass --key-file with the 16-byte AES key",
            path.display()
        );
    }
    let public_key = read_pubkey_file(pubkey_file)?;
    if verify_signature && public_key.is_none() {
        bail!("pass --pubkey with the 64-byte verifying key, or --no-verify-signature");
    }

    let exists = flash_path.exists();
    let mut flash = if exists {
        read(flash_path)?
    } else {
        vec![0xFFu8; NEW_FLASH_LEN]
    };

    let options = update::UpdateOptions {
        key: key.unwrap_or([0u8; 16]),
        public_key,
        verify_signature,
        verify_digests: true,
    };
    let report = update::apply(&image, &options, &mut flash)?;

    println!("Image         {}", path.display());
    println!(
        "Flash         {} ({} bytes{})",
        flash_path.display(),
        flash.len(),
        if exists { "" } else { ", new" }
    );
    println!(
        "Signature     {}",
        if report.signature_checked {
            if report.signature_ok {
                "verified"
            } else {
                "REJECTED"
            }
        } else {
            "not checked"
        }
    );
    println!();
    println!(
        "{:>3}  {:<14} {:>10} {:>10}  {:<10} digest",
        "#", "name", "size", "dest addr", "type"
    );
    for (index, partition) in report.partitions.iter().enumerate() {
        println!(
            "{:>3}  {:<14} {:>10} {:>#10x}  {:<10} {}",
            index,
            partition.name,
            partition.size,
            partition.dest_addr,
            if partition.encrypted {
                "encrypted"
            } else {
                "verbatim"
            },
            if partition.digest_ok {
                "ok"
            } else {
                "MISMATCH"
            }
        );
    }
    println!();
    if dry_run {
        println!(
            "Dry run: {} partition(s) would be written, {} was left untouched",
            report.partitions.len(),
            flash_path.display()
        );
        return Ok(());
    }
    if !exists {
        println!(
            "Created {} at {NEW_FLASH_LEN:#x} bytes, filled with 0xFF",
            flash_path.display()
        );
    }
    fs::write(flash_path, &flash).with_context(|| format!("writing {}", flash_path.display()))?;
    println!(
        "Wrote {} partition(s) into {}",
        report.partitions.len(),
        flash_path.display()
    );
    Ok(())
}

#[derive(serde::Serialize)]
struct ProbeReport {
    offset: u64,
    length: u64,
    entropy: f64,
    class: entropy::Class,
    window: u64,
    windows: Vec<f64>,
    isa: isa::Probe,
}
fn probe(path: &Path, offset: u64, length: Option<u64>, window: u64, json: bool) -> Result<()> {
    let data = read(path)?;
    let start = usize::try_from(offset)?.min(data.len());
    let end = match length {
        Some(len) => start.saturating_add(usize::try_from(len)?).min(data.len()),
        None => data.len(),
    };
    let slice = &data[start..end];
    let report = ProbeReport {
        offset,
        length: slice.len() as u64,
        entropy: entropy::shannon(slice),
        class: entropy::classify(slice),
        window,
        windows: entropy::windows(slice, usize::try_from(window)?),
        isa: isa::probe(slice),
    };
    if json {
        println!("{}", serde_json::to_string_pretty(&report)?);
        return Ok(());
    }
    println!(
        "Range         {:#x}..{:#x} ({} bytes)",
        start,
        end,
        slice.len()
    );
    println!(
        "Entropy       {:.3} ({})",
        report.entropy,
        report.class.label()
    );
    println!("Entropy map   one cell per {window} bytes, ' ' = 0 ... '#' = 8");
    let ramp = [' ', '.', ':', '-', '=', '+', '*', '%', '#'];
    for row in report.windows.chunks(64) {
        let line: String = row
            .iter()
            .map(|e| ramp[(e.round() as usize).min(ramp.len() - 1)])
            .collect();
        println!("              |{line}|");
    }
    println!();
    println!(
        "{:<22} {:>8} {:>10} {:>10}",
        "ISA", "hits", "random", "ratio"
    );
    for s in &report.isa.scores {
        println!(
            "{:<22} {:>8} {:>10.1} {:>10.1}",
            s.isa.to_string(),
            s.hits,
            s.expected,
            s.enrichment
        );
    }
    println!(
        "Best guess    {}",
        report.isa.best.map_or(
            "inconclusive (encrypted, compressed, or not code)".to_owned(),
            |i| i.to_string()
        )
    );
    Ok(())
}

fn private_report(dir: &Path, init: bool, json: bool) -> Result<()> {
    if init {
        private::create_layout(dir).with_context(|| format!("creating {}", dir.display()))?;
    }
    let inv = private::scan(dir)?;
    if json {
        println!("{}", serde_json::to_string_pretty(&inv)?);
        return Ok(());
    }
    if !inv.exists {
        println!(
            "{} does not exist. Run `novem private --init` to create the layout.",
            dir.display()
        );
        return Ok(());
    }
    println!("Private folder: {}", dir.display());
    println!();
    for item in &inv.items {
        let r = &item.requirement;
        let mark = if item.present() { "[x]" } else { "[ ]" };
        println!(
            "{mark} {:<8} {:<20} {} file(s)  {}",
            format!("{:?}", r.priority),
            r.dir,
            item.files.len(),
            r.what
        );
    }
    if !inv.firmware.is_empty() {
        println!();
        println!("Firmware files:");
        for f in &inv.firmware {
            println!(
                "  {:?} {} {}",
                f.format,
                f.model_id.as_deref().unwrap_or("-"),
                f.path.display()
            );
        }
    }
    let blockers = inv
        .missing()
        .filter(|i| i.requirement.priority == private::Priority::Blocker)
        .count();
    println!();
    println!(
        "{} of {} items present, {blockers} blocker(s) missing. S9 body firmware: {}.",
        inv.items.iter().filter(|i| i.present()).count(),
        inv.items.len(),
        if inv.has_s9_body_firmware() {
            "found"
        } else {
            "not found"
        }
    );
    Ok(())
}

fn hardware() {
    println!(
        "{} ({}), rear LCD {}x{}",
        spec::MODEL,
        spec::PLATFORM_CODE,
        spec::LCD.width,
        spec::LCD.height
    );
    println!();
    for c in spec::COMPONENTS {
        let tag = match c.confidence {
            Confidence::Official => "official",
            Confidence::Firmware => "firmware",
            Confidence::Reported => "reported",
            Confidence::Unknown => "UNKNOWN",
        };
        println!("{:<20} {:<9} {}", c.block, tag, c.description);
    }
}

#[allow(clippy::too_many_arguments)]
fn run(
    frames: u64,
    flash: Option<&Path>,
    program: Option<&Path>,
    console: bool,
    instructions: Option<u64>,
    state: bool,
    cmdline: Option<&str>,
    dump: Option<&str>,
    camera: bool,
    translate: Option<&str>,
    input: Option<&str>,
    lcd: Option<&Path>,
    states: States<'_>,
    clock: Option<&str>,
    card: Option<&Path>,
) -> Result<()> {
    let mut machine = Machine::default();
    if console {
        machine.console().lock().expect("console").echo = true;
    }
    machine.send(InputEvent::Power(true));
    if let Some(clock) = clock {
        machine.set_clock(parse_clock(clock)?);
    }
    // What was on the card in the slot when it was built from the folder.
    let mut baseline = None;
    if let Some(folder) = card {
        let (built, base) = build_card(folder)?;
        machine.insert_card(built);
        baseline = Some(base);
        println!("Card          {}", folder.display());
    }

    let options = BootOptions {
        cmdline: cmdline.map(str::to_owned),
    };
    let loaded = match (flash, program) {
        (Some(path), None) if camera => machine.boot_camera(&read(path)?)?,
        (None, Some(_)) if camera => bail!("--camera needs a full flash image"),
        (Some(path), None) => machine.boot_from_flash_with(&read(path)?, &options)?,
        (None, Some(path)) => machine.boot_from_program_with(&read(path)?, &options)?,
        (None, None) => Vec::new(),
        (Some(_), Some(_)) => bail!("pass either --flash or --program, not both"),
    };
    for image in &loaded {
        println!(
            "Boot image    [{:>2}] {:#014x} {:>10} bytes",
            image.index, image.load, image.size
        );
    }

    if let Some(path) = states.load {
        let started = std::time::Instant::now();
        machine
            .load_state(&read(path)?)
            .with_context(|| format!("loading {}", path.display()))?;
        println!(
            "Loaded        {} at {} instructions in {:.1}s",
            path.display(),
            machine.instructions(),
            started.elapsed().as_secs_f64()
        );
        // A state saved with an empty slot gets the --card card now. One
        // saved with a card keeps it, and nothing says what it started as.
        baseline = None;
        if let Some(folder) = card
            && !machine.status().card
        {
            let (built, base) = build_card(folder)?;
            machine.insert_card(built);
            baseline = Some(base);
            println!("Card in       {}", folder.display());
        }
    }
    let save_state = |machine: &Machine, path: &Path| -> Result<()> {
        let started = std::time::Instant::now();
        let bytes = machine.save_state()?;
        fs::write(path, &bytes).with_context(|| format!("writing {}", path.display()))?;
        println!(
            "Saved         {} ({} MiB in {:.1}s)",
            path.display(),
            bytes.len() >> 20,
            started.elapsed().as_secs_f64()
        );
        Ok(())
    };

    let mut fault = None;
    let outcome = (|| -> Result<()> {
        match instructions {
            Some(limit) => {
                // Times count every instruction the machine ran, so they carry
                // on from a loaded state.
                for (at, action) in parse_inputs(input.unwrap_or(""))? {
                    let done = machine.instructions();
                    if at > done
                        && let Err(error) =
                            machine.run_instructions(at.min(limit).saturating_sub(done))
                    {
                        fault = Some(error);
                        break;
                    }
                    let done = machine.instructions();
                    if done >= limit || at > limit {
                        break;
                    }
                    match action {
                        Action::Send(event) => {
                            println!("Input         {done} {event:?}");
                            machine.send(event);
                        }
                        Action::SaveLcd => {
                            let path = lcd
                                .context("an lcd input item needs --lcd")?
                                .with_extension(format!("{at}.png"));
                            save_lcd(&mut machine, &path)?;
                            println!("LCD           {done} {}", path.display());
                        }
                        Action::SaveState => {
                            let path = states
                                .save
                                .context("a save input item needs --save-state")?
                                .with_extension(format!("{at}.novem-state"));
                            save_state(&machine, &path)?;
                        }
                        Action::Eject => {
                            let folder = card.context("an eject input item needs --card")?;
                            if let Some(mut out) = machine.eject_card() {
                                sync_card(&mut out, folder, baseline.take().as_ref());
                            }
                            println!("Card out      {done}");
                        }
                        Action::Insert => {
                            let folder = card.context("an insert input item needs --card")?;
                            // A card already in comes out first, with its files.
                            if let Some(mut out) = machine.eject_card() {
                                sync_card(&mut out, folder, baseline.take().as_ref());
                            }
                            let (built, base) = build_card(folder)?;
                            machine.insert_card(built);
                            baseline = Some(base);
                            println!("Card in       {done}");
                        }
                    }
                }
                let done = machine.instructions();
                if fault.is_none()
                    && done < limit
                    && let Err(error) = machine.run_instructions(limit - done)
                {
                    fault = Some(error);
                }
            }
            None => {
                for _ in 0..frames {
                    if let Err(error) = machine.run_frame() {
                        fault = Some(error);
                        break;
                    }
                    if matches!(machine.run_state(), RunState::Halted(_)) {
                        break;
                    }
                }
            }
        }

        if let Some(path) = lcd {
            save_lcd(&mut machine, path)?;
        }
        if let Some(path) = states.save {
            save_state(&machine, path)?;
        }
        if let Some(path) = states.flash {
            save_flash(&machine, path)?;
        }
        Ok(())
    })();
    // The camera's files go back to the folder however the run ended.
    if let Some(folder) = card
        && let Some(mut out) = machine.eject_card()
    {
        sync_card(&mut out, folder, baseline.as_ref());
    }
    outcome?;

    let status = machine.status();
    println!("State         {:?}", status.run_state);
    println!("Frames        {}", status.frames);
    println!("Cycles        {}", status.cycles);
    println!("Instructions  {}", machine.instructions());
    println!("PC            {:?}", status.pc.map(|pc| format!("{pc:#x}")));
    println!("Mapped        {} region(s)", status.regions.len());
    println!("Unmapped log  {} address(es)", status.unmapped_accesses);
    let console_bytes = machine.console().lock().expect("console").len();
    println!("Console       {console_bytes} byte(s)");
    if !console {
        let bytes = machine.console().lock().expect("console").take();
        let text = String::from_utf8_lossy(&bytes);
        if !text.is_empty() {
            println!("--- console ---");
            print!("{text}");
            if !text.ends_with('\n') {
                println!();
            }
        }
    }

    for (name, start, reads, writes) in machine.bus().region_accesses() {
        if reads + writes > 0 {
            println!("Region        {name:12} {start:#014x} {reads} read(s) {writes} write(s)");
        }
    }

    if std::env::var_os("NOVEM_TRACE_WAITS").is_some() {
        for call in novem_core::diag::calls_pending() {
            let args: Vec<String> = call.args.iter().map(|a| format!("{a:#x}")).collect();
            println!(
                "Waiting       cpu{} fn={:#x} args=[{}] lr={:#x} sp={:#x} since={} stack:{}",
                call.core,
                call.function,
                args.join(" "),
                call.lr,
                call.sp,
                call.at,
                call.stack
            );
        }
    }

    if let Some(spec) = translate {
        let (core, addrs) = spec
            .split_once(':')
            .context("--translate wants core:address")?;
        let core: usize = core.parse()?;
        for addr in addrs.split(',') {
            let addr = u64::from_str_radix(addr.trim().trim_start_matches("0x"), 16)?;
            match machine.debug_translate(core, addr) {
                Some(paddr) => println!("Translate     core {core} {addr:#x} -> {paddr:#x}"),
                None => println!("Translate     core {core} {addr:#x} -> fault"),
            }
        }
    }

    for (addr, count, pc) in machine.bus().hot_device_registers(8) {
        if count >= 1000 {
            println!("Hot read      {addr:#014x} x{count} last pc={pc:#x}");
        }
    }

    let mut records: Vec<_> = machine.bus().unmapped_accesses().cloned().collect();
    if std::env::var_os("NOVEM_UNMAPPED_RECENT").is_some() {
        records.sort_by_key(|r| std::cmp::Reverse(r.last_at));
    } else {
        records.sort_by_key(|r| std::cmp::Reverse(r.count));
    }
    let shown = std::env::var("NOVEM_UNMAPPED")
        .ok()
        .and_then(|value| value.parse().ok())
        .unwrap_or(20);
    for record in records.iter().take(shown) {
        println!(
            "Unmapped      {:#014x} {:?} {:?} x{} last={:?} at={} pc={:#x}",
            record.addr,
            record.kind,
            record.size,
            record.count,
            record.last_value,
            record.last_at,
            record.last_pc
        );
    }

    for spec in dump.into_iter().flat_map(|specs| specs.split(',')) {
        let mut parts = spec.splitn(3, ':');
        let (Some(addr), Some(len)) = (parts.next(), parts.next()) else {
            bail!("--dump expects address:length[:file]");
        };
        let addr = u64::from_str_radix(addr.trim_start_matches("0x"), 16)?;
        let len = usize::from_str_radix(len.trim_start_matches("0x"), 16)?;
        let bytes = machine.dump_memory(addr, len);
        if let Some(path) = parts.next() {
            fs::write(path, &bytes)?;
            println!("--- memory {addr:#x} +{len:#x} -> {path} ---");
            continue;
        }
        println!("--- memory {addr:#x} +{len:#x} ---");
        for (index, chunk) in bytes.chunks(16).enumerate() {
            let mut line = format!("{:#014x}  ", addr + (index * 16) as u64);
            for byte in chunk {
                line.push_str(&format!("{byte:02x} "));
            }
            println!("{line}");
        }
    }

    if state && let Some(text) = machine.cpu_state() {
        println!("--- cpu ---");
        print!("{text}");
        for (name, text) in machine.bus().describe_devices() {
            println!("--- {name} ---");
            print!("{text}");
        }
    }

    if let Some(fault) = fault {
        println!("--- fault ---");
        println!("{fault}");
        if let Some(state) = machine.cpu_state() {
            println!("{state}");
        }
        bail!("the machine stopped on a fault");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Synthetic key, not key material from any camera.
    const TEST_KEY: [u8; 16] = [
        0x11, 0x22, 0x33, 0x44, 0x55, 0x66, 0x77, 0x88, 0x99, 0x00, 0xaa, 0xbb, 0xcc, 0xdd, 0xee,
        0xff,
    ];
    const TEST_KEY_HEX: &str = "11223344556677889900aabbccddeeff";

    fn synthetic_image() -> Vec<u8> {
        upd::Builder::new("MC8259")
            .partition("boot", upd::FLAG_PLAIN, vec![7; 32])
            .partition("program", upd::FLAG_PLAIN, vec![9; 64])
            .build()
    }

    fn keyed_image() -> Vec<u8> {
        upd::Builder::new("MC8259")
            .key(TEST_KEY)
            .partition_at("boot", upd::FLAG_PLAIN, 0, vec![7; 32])
            .partition_at("program", upd::FLAG_ENCRYPTED, 0x1000, vec![9; 64])
            .build()
    }

    #[test]
    fn parses_decimal_and_hex() {
        assert_eq!(parse_number("4096"), Ok(4096));
        assert_eq!(parse_number("0x1000"), Ok(4096));
        assert_eq!(parse_number("0x8_0000"), Ok(0x80000));
        assert!(parse_number("zz").is_err());
    }

    #[test]
    fn parses_hex_text_with_whitespace() {
        assert_eq!(parse_hex("00ff10").unwrap(), [0x00, 0xff, 0x10]);
        assert_eq!(parse_hex("").unwrap(), Vec::<u8>::new());
        assert!(parse_hex("abc").is_err());
        assert!(parse_hex("zz").is_err());

        let dir = tempfile::tempdir().unwrap();
        let key = dir.path().join("key.hex");
        fs::write(&key, "00112233445566\n778899aabbccddeeff\n").unwrap();
        assert_eq!(
            read_key_file(Some(&key)).unwrap(),
            Some([
                0x00, 0x11, 0x22, 0x33, 0x44, 0x55, 0x66, 0x77, 0x88, 0x99, 0xaa, 0xbb, 0xcc, 0xdd,
                0xee, 0xff
            ])
        );
        let short = dir.path().join("short.hex");
        fs::write(&short, "0011").unwrap();
        assert!(read_key_file(Some(&short)).is_err());
        assert!(read_pubkey_file(Some(&short)).is_err());
        assert_eq!(read_key_file(None).unwrap(), None);
    }

    #[test]
    fn cli_definition_is_valid() {
        use clap::CommandFactory;
        Cli::command().debug_assert();
    }

    #[test]
    fn extract_writes_partitions_and_manifest() {
        let dir = tempfile::tempdir().unwrap();
        let fw = dir.path().join("fw.bin");
        fs::write(&fw, synthetic_image()).unwrap();
        let out = dir.path().join("out");
        fw_extract(&fw, Some(out.clone()), &["program".to_owned()]).unwrap();
        // Entry 0 is the container entry, so the first real partition is 1.
        assert_eq!(fs::read(out.join("02_program.bin")).unwrap(), vec![9; 64]);
        assert!(!out.join("01_boot.bin").exists());
        assert!(out.join("manifest.json").exists());
        assert!(fw_extract(&fw, Some(out), &["nope".to_owned()]).is_err());
    }

    #[test]
    fn decrypt_writes_plaintext_and_a_manifest() {
        let dir = tempfile::tempdir().unwrap();
        let fw = dir.path().join("fw.bin");
        fs::write(&fw, keyed_image()).unwrap();
        let out = dir.path().join("plain");
        let key = dir.path().join("key.hex");
        fs::write(&key, format!("{TEST_KEY_HEX}\n")).unwrap();
        fw_decrypt(&fw, &out, Some(&key)).unwrap();
        assert_eq!(fs::read(out.join("1_boot_32.bin")).unwrap(), vec![7; 32]);
        assert_eq!(fs::read(out.join("2_program_64.bin")).unwrap(), vec![9; 64]);
        let manifest: serde_json::Value =
            serde_json::from_slice(&fs::read(out.join("manifest.json")).unwrap()).unwrap();
        assert_eq!(manifest.as_array().unwrap().len(), 2);
        assert_eq!(manifest[0]["name"], "boot");
        assert_eq!(manifest[1]["encrypted"], true);
        assert_eq!(manifest[1]["digest_ok"], true);
        // Without a key file an image with encrypted partitions is refused.
        assert!(fw_decrypt(&fw, &out, None).is_err());
    }

    #[test]
    fn apply_writes_a_new_flash_image() {
        let dir = tempfile::tempdir().unwrap();
        let fw = dir.path().join("fw.bin");
        fs::write(&fw, keyed_image()).unwrap();
        let key = dir.path().join("key.hex");
        fs::write(&key, format!("{TEST_KEY_HEX}\n")).unwrap();
        let flash = dir.path().join("flash.bin");

        // A dry run leaves the flash file alone.
        fw_apply(&fw, &flash, Some(&key), None, false, true).unwrap();
        assert!(!flash.exists());

        fw_apply(&fw, &flash, Some(&key), None, false, false).unwrap();
        let written = fs::read(&flash).unwrap();
        assert_eq!(written.len(), NEW_FLASH_LEN);
        assert_eq!(&written[0..32], &[7u8; 32]);
        assert_eq!(&written[0x1000..0x1040], &[9u8; 64]);

        // A flash image that is too small is refused.
        let small = dir.path().join("small.bin");
        fs::write(&small, vec![0u8; 16]).unwrap();
        assert!(fw_apply(&fw, &small, Some(&key), None, false, false).is_err());
        // Asking for the signature check without a public key is refused too.
        assert!(fw_apply(&fw, &flash, Some(&key), None, true, true).is_err());
    }
}
