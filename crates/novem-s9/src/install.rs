// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Novem contributors

//! Installing Panasonic's body update into the emulated camera: the same
//! checks and writes as the camera's updater (docs/firmware.md), into a fresh
//! flash image.
//!
//! The payload key isn't in the download; it lives in the camera's flash, so
//! users bring it. Any file holding it will do, as hex text or raw bytes. A key
//! is only kept once it decrypts a partition of the update to the digest the
//! table records, and a public key once it verifies the update's signature.

use std::fmt;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use novem_firmware::package::{self, Packed};
use novem_firmware::upd::{Image, model_name};
use novem_firmware::update::{self, KEY_LEN, PUBLIC_KEY_LEN, Progress, UpdateOptions};
use novem_firmware::{Error as FirmwareError, Format, sha256_hex};

use crate::private::CameraFiles;
use crate::spec;

/// Size of the flash image an install creates, as `novem fw apply` does.
pub const FLASH_LEN: usize = 0x1000_0000;
/// Larger files are not scanned for keys.
const KEY_FILE_MAX: u64 = 1 << 20;
const AES_FILE: &str = "update-aes.hex";
const PUBLIC_FILE: &str = "update-pubkey.hex";

#[derive(Debug, thiserror::Error)]
pub enum InstallError {
    #[error("{0} has no camera firmware in it")]
    NotFirmware(String),
    #[error("{0} is lens firmware. Lenses update from the camera's own menu.")]
    Lens(String),
    #[error("{name} is firmware for the {model}, not the {}", spec::MODEL)]
    OtherModel { name: String, model: String },
    #[error("the firmware is encrypted and its key is missing")]
    NeedsKey,
    #[error("{}", explain(.0))]
    Firmware(#[from] FirmwareError),
    #[error("{path}: {message}")]
    Io { path: PathBuf, message: String },
    #[error("no firmware version block where stage 0 keeps it")]
    NoVersion,
}

fn explain(error: &FirmwareError) -> String {
    match error {
        FirmwareError::BadCrc { .. } => {
            "the file is damaged: its checksum doesn't match. Download it again.".to_owned()
        }
        FirmwareError::BadSignature => {
            "the signature doesn't verify, so this isn't an untouched Panasonic file".to_owned()
        }
        FirmwareError::DigestMismatch { name } => {
            format!("partition '{name}' doesn't decrypt to what the file promises")
        }
        other => other.to_string(),
    }
}

fn io_error(path: &Path) -> impl Fn(io::Error) -> InstallError + '_ {
    move |error| InstallError::Io {
        path: path.to_owned(),
        message: error.to_string(),
    }
}

/// A DC-S9 body update, taken out of a download.
#[derive(Clone)]
pub struct Update {
    /// The firmware file's name, `S9___V21.bin` for version 2.1.
    pub name: String,
    pub data: Vec<u8>,
}

impl fmt::Debug for Update {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Update")
            .field("name", &self.name)
            .field("len", &self.data.len())
            .finish()
    }
}

impl Update {
    /// Reads Panasonic's ZIP or the `.bin` inside it.
    pub fn open(path: &Path) -> Result<Self, InstallError> {
        let file = fs::File::open(path).map_err(io_error(path))?;
        let name = path.file_name().map_or_else(
            || path.display().to_string(),
            |n| n.to_string_lossy().into(),
        );
        let found = package::unpack(&name, io::BufReader::new(file))?;
        Self::pick(&name, found)
    }

    /// The S9 body update among the firmware files of a download.
    pub fn pick(source: &str, found: Vec<Packed>) -> Result<Self, InstallError> {
        let mut other = None;
        let mut lens = None;
        for packed in found {
            match packed.format {
                Format::Upd => {
                    let model = Image::parse(&packed.data)
                        .map(|image| image.header.model_id)
                        .unwrap_or_default();
                    if model == spec::PLATFORM_CODE {
                        return Ok(Self {
                            name: packed.name,
                            data: packed.data,
                        });
                    }
                    let model = model_name(&model).map_or(model, str::to_owned);
                    other.get_or_insert((packed.name, model));
                }
                Format::Plf => {
                    lens.get_or_insert(packed.name);
                }
                Format::Unknown => {}
            }
        }
        if let Some((name, model)) = other {
            return Err(InstallError::OtherModel { name, model });
        }
        if let Some(name) = lens {
            return Err(InstallError::Lens(name));
        }
        Err(InstallError::NotFirmware(source.to_owned()))
    }

    pub fn image(&self) -> Result<Image<'_>, InstallError> {
        Ok(Image::parse(&self.data)?)
    }

    /// The version in the file name, `2.1` for `S9___V21.bin`.
    pub fn version(&self) -> Option<String> {
        version_from_name(&self.name)
    }

    /// Whether any partition needs the payload key.
    pub fn needs_key(&self) -> bool {
        self.image().is_ok_and(|image| {
            image
                .partitions
                .iter()
                .any(|p| p.size > 0 && p.is_encrypted())
        })
    }
}

/// Panasonic names a file for version X.Y with `VXY` before the extension.
pub fn version_from_name(name: &str) -> Option<String> {
    let stem = name.rsplit_once('.').map_or(name, |(stem, _)| stem);
    let at = stem.rfind(['V', 'v'])?;
    let digits = &stem[at + 1..];
    if digits.len() < 2 || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    Some(format!("{}.{}", &digits[..1], &digits[1..]))
}

/// The two update keys. Their bytes are never printed.
#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub struct Keys {
    /// AES-128 payload key.
    pub aes: Option<[u8; KEY_LEN]>,
    /// Verifying key, `X || Y`.
    pub public: Option<[u8; PUBLIC_KEY_LEN]>,
}

impl fmt::Debug for Keys {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let state = |present: bool| if present { "present" } else { "missing" };
        f.debug_struct("Keys")
            .field("aes", &state(self.aes.is_some()))
            .field("public", &state(self.public.is_some()))
            .finish()
    }
}

impl Keys {
    /// The keys in a file's bytes that work on `image`.
    pub fn found_in(bytes: &[u8], image: &Image) -> Self {
        let (aes, public) = candidates(bytes);
        Self {
            aes: aes.into_iter().find(|key| aes_fits(image, key)),
            public: public.into_iter().find(|key| public_fits(image, key)),
        }
    }

    /// Takes whatever `other` has that `self` lacks. True if anything was new.
    pub fn absorb(&mut self, other: Self) -> bool {
        let before = *self;
        self.aes = self.aes.or(other.aes);
        self.public = self.public.or(other.public);
        *self != before
    }
}

/// Keys in a file: hex anywhere in text, or a file that is exactly one raw
/// key. Wrong guesses do no harm because each one is tried on the update.
fn candidates(bytes: &[u8]) -> (Vec<[u8; KEY_LEN]>, Vec<[u8; PUBLIC_KEY_LEN]>) {
    let mut aes: Vec<[u8; KEY_LEN]> = Vec::new();
    let mut public: Vec<[u8; PUBLIC_KEY_LEN]> = Vec::new();
    if let Ok(key) = <[u8; KEY_LEN]>::try_from(bytes) {
        aes.push(key);
    }
    if let Ok(key) = <[u8; PUBLIC_KEY_LEN]>::try_from(bytes) {
        public.push(key);
    }
    let Ok(text) = std::str::from_utf8(bytes) else {
        return (aes, public);
    };
    let mut push = |hex: &str| {
        let Some(bytes) = decode_hex(hex) else {
            return;
        };
        if let Ok(key) = <[u8; KEY_LEN]>::try_from(bytes.as_slice()) {
            aes.push(key);
        } else if let Ok(key) = <[u8; PUBLIC_KEY_LEN]>::try_from(bytes.as_slice()) {
            public.push(key);
        }
    };
    let compact: String = text.chars().filter(|c| !c.is_whitespace()).collect();
    push(compact.strip_prefix("0x").unwrap_or(&compact));
    let tokens: Vec<&str> = text
        .split(|c: char| !c.is_ascii_hexdigit())
        .filter(|token| !token.is_empty())
        .collect();
    for token in &tokens {
        push(token);
    }
    // A public key is often written as its two halves, X then Y.
    for pair in tokens.windows(2) {
        if pair[0].len() == 64 && pair[1].len() == 64 {
            push(&format!("{}{}", pair[0], pair[1]));
        }
    }
    (aes, public)
}

fn decode_hex(text: &str) -> Option<Vec<u8>> {
    if !text.len().is_multiple_of(2) {
        return None;
    }
    (0..text.len())
        .step_by(2)
        .map(|at| u8::from_str_radix(text.get(at..at + 2)?, 16).ok())
        .collect()
}

fn encode_hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// Decrypts the smallest encrypted partition and compares its digest.
fn aes_fits(image: &Image, key: &[u8; KEY_LEN]) -> bool {
    image
        .partitions
        .iter()
        .filter(|p| p.size > 0 && p.is_encrypted())
        .min_by_key(|p| p.size)
        .is_some_and(|partition| {
            update::decrypt_partition(image, partition, key)
                .is_ok_and(|plain| sha256_hex(&plain) == partition.digest_hex())
        })
}

fn public_fits(image: &Image, key: &[u8; PUBLIC_KEY_LEN]) -> bool {
    update::verify_signature(image, key).unwrap_or(false)
}

/// The keys folder. Keys that work are kept there as hex text, under the
/// names `novem fw apply --key-file` and `--pubkey` can be pointed at.
#[derive(Debug, Clone)]
pub struct KeyStore {
    dir: PathBuf,
}

impl KeyStore {
    pub fn new(files: &CameraFiles) -> Self {
        Self { dir: files.keys() }
    }

    /// Every key in the folder that works on `image`, whatever its file is
    /// called.
    pub fn find(&self, image: &Image) -> Keys {
        let mut keys = Keys::default();
        let Ok(entries) = fs::read_dir(&self.dir) else {
            return keys;
        };
        let mut paths: Vec<PathBuf> = entries.flatten().map(|e| e.path()).collect();
        paths.sort();
        for path in paths {
            if keys.aes.is_some() && keys.public.is_some() {
                break;
            }
            if let Some(bytes) = read_small(&path) {
                keys.absorb(Keys::found_in(&bytes, image));
            }
        }
        keys
    }

    /// Takes the keys in `path` that work on `image` and keeps them.
    pub fn learn(&self, path: &Path, image: &Image) -> Result<Keys, InstallError> {
        let bytes = read_small(path).ok_or_else(|| InstallError::Io {
            path: path.to_owned(),
            message: "not a readable key file".to_owned(),
        })?;
        let keys = Keys::found_in(&bytes, image);
        self.keep(&keys)?;
        Ok(keys)
    }

    fn keep(&self, keys: &Keys) -> Result<(), InstallError> {
        if let Some(key) = keys.aes {
            write_secret(&self.dir.join(AES_FILE), &encode_hex(&key))?;
        }
        if let Some(key) = keys.public {
            write_secret(&self.dir.join(PUBLIC_FILE), &encode_hex(&key))?;
        }
        Ok(())
    }
}

fn read_small(path: &Path) -> Option<Vec<u8>> {
    let meta = fs::metadata(path).ok()?;
    if !meta.is_file() || meta.len() > KEY_FILE_MAX {
        return None;
    }
    fs::read(path).ok()
}

/// Writes a key readable by its owner only.
fn write_secret(path: &Path, hex: &str) -> Result<(), InstallError> {
    use std::io::Write;
    let dir = path.parent().unwrap_or(Path::new("."));
    fs::create_dir_all(dir).map_err(io_error(dir))?;
    let mut options = fs::OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options.open(path).map_err(io_error(path))?;
    writeln!(file, "{hex}").map_err(io_error(path))
}

/// What an install put in the camera's flash. Kept beside the image.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Installed {
    pub file: String,
    pub version: Option<String>,
    pub model_id: String,
    /// Build stamp from the header, `MM/DD hh:mm`.
    pub build: Option<String>,
    pub signature_checked: bool,
}

impl Installed {
    pub fn load(files: &CameraFiles) -> Option<Self> {
        let bytes = fs::read(files.firmware()).ok()?;
        serde_json::from_slice(&bytes).ok()
    }

    /// The version if the file name has one, else the file name.
    pub fn label(&self) -> String {
        self.version
            .as_ref()
            .map_or_else(|| self.file.clone(), |v| format!("{} {v}", spec::MODEL))
    }
}

/// Checks `update` the way the camera does, writes it into a new flash image
/// and records what went in. Without a public key the signature is skipped;
/// the per-partition digests are always checked.
pub fn install(
    update: &Update,
    keys: &Keys,
    files: &CameraFiles,
    progress: impl FnMut(Progress<'_>),
) -> Result<Installed, InstallError> {
    let image = update.image()?;
    if update.needs_key() && keys.aes.is_none() {
        return Err(InstallError::NeedsKey);
    }
    let options = UpdateOptions {
        key: keys.aes.unwrap_or_default(),
        public_key: keys.public,
        verify_signature: keys.public.is_some(),
        verify_digests: true,
    };
    let mut flash = vec![0xFF; FLASH_LEN];
    let report = update::apply_with_progress(&image, &options, &mut flash, progress)?;
    write_atomic(&files.flash(), &flash)?;
    let installed = Installed {
        file: update.name.clone(),
        version: update.version(),
        model_id: image.header.model_id.clone(),
        build: image.header.build_stamp.map(|stamp| stamp.to_string()),
        signature_checked: report.signature_ok,
    };
    let json = serde_json::to_vec_pretty(&installed).expect("plain struct");
    write_atomic(&files.firmware(), &json)?;
    Ok(installed)
}

/// Deletes the installed firmware, leaving the camera empty again.
pub fn remove(files: &CameraFiles) -> Result<(), InstallError> {
    for path in [files.flash(), files.firmware()] {
        match fs::remove_file(&path) {
            Ok(()) => {}
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(io_error(&path)(error)),
        }
    }
    Ok(())
}

/// Where stage 0, the first image in the program partition's boot table,
/// keeps the firmware version: 0x10000 bytes in (VA 0x10F936000 in 2.1).
/// The halfword at +0 is the version the menu shows and +8 the one the
/// updater compares an update's against (0x11C9F0280), both as BCD, 0x0210
/// for 2.1. Nothing checks them at boot.
const VERSION_IN_STAGE0: usize = 0x1_0000;

fn version_block(flash: &[u8]) -> Option<usize> {
    let program = crate::ftl::PROGRAM_PARTITION_SECTOR as usize * crate::ftl::SECTOR_SIZE;
    let table = crate::boot::parse_boot_table(flash.get(program..)?).ok()?;
    let at = program + usize::try_from(table.first()?.offset()).ok()? + VERSION_IN_STAGE0;
    let block = flash.get(at..at + 10)?;
    let shown = u16::from_le_bytes([block[0], block[1]]);
    let compared = u16::from_le_bytes([block[8], block[9]]);
    let bcd = |v: u16| v != 0 && (0..4).all(|digit| (v >> (4 * digit)) & 0xF <= 9);
    (shown == compared && bcd(shown)).then_some(at)
}

/// The firmware version an installed flash image reports, as BCD.
pub fn installed_version(flash: &[u8]) -> Option<u16> {
    let at = version_block(flash)?;
    Some(u16::from_le_bytes([flash[at], flash[at + 1]]))
}

/// Changes the version an installed flash image reports, so the camera
/// offers to install an update of the version it really runs. Returns the
/// version it had.
pub fn set_installed_version(flash: &mut [u8], version: u16) -> Result<u16, InstallError> {
    let at = version_block(flash).ok_or(InstallError::NoVersion)?;
    let old = u16::from_le_bytes([flash[at], flash[at + 1]]);
    for field in [at, at + 8] {
        flash[field..field + 2].copy_from_slice(&version.to_le_bytes());
    }
    Ok(old)
}

/// `2.1`, `2.10` or `1.05` as the BCD the camera stores, 0x0210 or 0x0105.
pub fn parse_version(text: &str) -> Option<u16> {
    let (major, minor) = text.trim().split_once('.')?;
    let digits = |part: &str| {
        part.chars()
            .map(|c| c.to_digit(10))
            .collect::<Option<Vec<_>>>()
    };
    let (major, mut minor) = (digits(major)?, digits(minor)?);
    if major.is_empty() || major.len() > 2 || minor.is_empty() || minor.len() > 2 {
        return None;
    }
    minor.resize(2, 0);
    let value = major.iter().chain(&minor).fold(0u32, |out, d| out << 4 | d);
    u16::try_from(value).ok()
}

/// Writes beside `path` and renames over it, so a crash never leaves half a
/// file under the real name.
pub(crate) fn write_atomic(path: &Path, bytes: &[u8]) -> Result<(), InstallError> {
    let dir = path.parent().unwrap_or(Path::new("."));
    fs::create_dir_all(dir).map_err(io_error(dir))?;
    let mut part = path.as_os_str().to_owned();
    part.push(".part");
    let part = PathBuf::from(part);
    fs::write(&part, bytes).map_err(io_error(&part))?;
    fs::rename(&part, path).map_err(io_error(path))
}

#[cfg(test)]
mod tests {
    use novem_firmware::p256;
    use novem_firmware::upd::{
        Builder, SIGNATURE_LEN, SIGNATURE_OFFSET, TYPE_ENCRYPTED, TYPE_VERBATIM, refresh_checksum,
    };
    use novem_firmware::update::{SIGNED_RANGE, signed_digest};

    use super::*;

    /// Synthetic keys made up for these tests. Not from any camera.
    const AES: [u8; 16] = *b"novem-test-key-1";
    const SIGNER: [u8; 32] = [0x5a; 32];

    fn s9_update(model: &str) -> Vec<u8> {
        let mut data = Builder::new(model)
            .key(AES)
            .partition_at("loader1", TYPE_ENCRYPTED, 0x0, vec![0x11; 4096])
            .partition_at("program", TYPE_ENCRYPTED, 0x80000, vec![0x22; 8192])
            .partition_at("lut_data", TYPE_VERBATIM, 0x100000, vec![0; 1024])
            .build();
        let image = Image::parse(&data).unwrap();
        let signature = p256::sign(&signed_digest(&image).unwrap(), &SIGNER).unwrap();
        data[SIGNATURE_OFFSET..SIGNATURE_OFFSET + SIGNATURE_LEN].copy_from_slice(&signature);
        refresh_checksum(&mut data);
        assert!(SIGNED_RANGE.end <= data.len());
        data
    }

    fn update() -> Update {
        Update {
            name: "S9___V21.bin".to_owned(),
            data: s9_update(spec::PLATFORM_CODE),
        }
    }

    fn public() -> [u8; 64] {
        p256::public_key(&SIGNER).unwrap()
    }

    fn packed(name: &str, data: Vec<u8>) -> Packed {
        Packed {
            name: name.to_owned(),
            format: novem_firmware::detect(&data),
            data,
        }
    }

    #[test]
    fn versions_come_from_panasonic_file_names() {
        assert_eq!(version_from_name("S9___V21.bin").as_deref(), Some("2.1"));
        assert_eq!(version_from_name("MP_S9__V10.BIN").as_deref(), Some("1.0"));
        assert_eq!(version_from_name("flash.bin"), None);
        assert_eq!(version_from_name("V2.bin"), None);
    }

    #[test]
    fn picks_the_s9_update_and_names_what_else_it_found() {
        let s9 = s9_update(spec::PLATFORM_CODE);
        let picked = Update::pick("dl.zip", vec![packed("S9___V21.bin", s9.clone())]).unwrap();
        assert_eq!(picked.name, "S9___V21.bin");
        assert_eq!(picked.version().as_deref(), Some("2.1"));
        assert!(picked.needs_key());

        let s5 = packed("S5M2_V30.bin", s9_update("MC8223"));
        let error = Update::pick("dl.zip", vec![s5]).unwrap_err();
        assert!(error.to_string().contains("DC-S5M2"), "{error}");

        let lens = packed("lens.plf", b"LENS-UPDATE-FILE-SOF:rest".to_vec());
        assert!(matches!(
            Update::pick("dl.zip", vec![lens]),
            Err(InstallError::Lens(_))
        ));
        assert!(matches!(
            Update::pick("notes.txt", Vec::new()),
            Err(InstallError::NotFirmware(_))
        ));
    }

    #[test]
    fn opens_a_download_from_disk() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("S9___V21.bin");
        fs::write(&path, s9_update(spec::PLATFORM_CODE)).unwrap();
        assert_eq!(Update::open(&path).unwrap().name, "S9___V21.bin");
        let error = Update::open(&dir.path().join("missing.zip")).unwrap_err();
        assert!(matches!(error, InstallError::Io { .. }));
    }

    #[test]
    fn keys_are_found_in_hex_text_raw_bytes_and_notes() {
        let update = update();
        let image = update.image().unwrap();
        let hex = encode_hex(&AES);
        let pubhex = encode_hex(&public());

        let plain = Keys::found_in(hex.as_bytes(), &image);
        assert_eq!(plain.aes, Some(AES));
        assert_eq!(plain.public, None);

        let raw = Keys::found_in(&AES, &image);
        assert_eq!(raw.aes, Some(AES));

        let notes = format!(
            "# my keys\nsome digest {}\naes = 0x{hex}\nX: {}\nY: {}\n",
            "ab".repeat(32),
            &pubhex[..64],
            &pubhex[64..]
        );
        let found = Keys::found_in(notes.as_bytes(), &image);
        assert_eq!(found.aes, Some(AES));
        assert_eq!(found.public, Some(public()));

        let wrong = Keys::found_in(encode_hex(&[0xAA; 16]).as_bytes(), &image);
        assert_eq!(wrong, Keys::default());
    }

    #[test]
    fn keys_never_show_up_in_debug_output() {
        let keys = Keys {
            aes: Some(AES),
            public: None,
        };
        let shown = format!("{keys:?}");
        assert!(
            !shown.contains(&encode_hex(&AES)) && !shown.contains("110"),
            "{shown}"
        );
        assert!(shown.contains("present") && shown.contains("missing"));
    }

    #[test]
    fn the_store_learns_keys_and_finds_them_again() {
        let dir = tempfile::tempdir().unwrap();
        let files = CameraFiles::new(dir.path());
        let store = KeyStore::new(&files);
        let update = update();
        let image = update.image().unwrap();
        assert_eq!(store.find(&image), Keys::default());

        let dropped = dir.path().join("from-my-notes.txt");
        fs::write(&dropped, format!("{}\n", encode_hex(&public()))).unwrap();
        let learned = store.learn(&dropped, &image).unwrap();
        assert_eq!(learned.public, Some(public()));
        assert!(files.keys().join(PUBLIC_FILE).is_file());

        fs::write(files.keys().join("whatever.key"), AES).unwrap();
        let found = store.find(&image);
        assert_eq!(found.aes, Some(AES));
        assert_eq!(found.public, Some(public()));
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = fs::metadata(files.keys().join(PUBLIC_FILE))
                .unwrap()
                .permissions()
                .mode();
            assert_eq!(mode & 0o077, 0, "keys are private to their owner");
        }
    }

    #[test]
    fn install_writes_the_flash_and_remembers_what_went_in() {
        let dir = tempfile::tempdir().unwrap();
        let files = CameraFiles::new(dir.path());
        let keys = Keys {
            aes: Some(AES),
            public: Some(public()),
        };
        let mut last = 0.0;
        let installed = install(&update(), &keys, &files, |p| last = p.fraction()).unwrap();
        assert_eq!(last, 1.0);
        assert_eq!(installed.version.as_deref(), Some("2.1"));
        assert_eq!(installed.label(), "DC-S9 2.1");
        assert!(installed.signature_checked);
        assert_eq!(Installed::load(&files), Some(installed));

        let flash = fs::read(files.flash()).unwrap();
        assert_eq!(flash.len(), FLASH_LEN);
        assert_eq!(&flash[0x80000..0x80000 + 8192], &[0x22; 8192][..]);
        assert!(flash[0x82000..0x100000].iter().all(|&b| b == 0xFF));
        assert!(!dir.path().join("camera/flash.bin.part").exists());

        remove(&files).unwrap();
        assert!(!files.flash().exists() && Installed::load(&files).is_none());
        remove(&files).unwrap();
    }

    #[test]
    fn install_without_the_key_asks_for_it_and_writes_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let files = CameraFiles::new(dir.path());
        let error = install(&update(), &Keys::default(), &files, |_| {}).unwrap_err();
        assert!(matches!(error, InstallError::NeedsKey));
        assert!(!files.flash().exists());
    }

    /// Installs Panasonic's download and boots the result. Set `NOVEM_UPDATE`
    /// to the ZIP or `.bin` and `NOVEM_KEYS` to a folder holding the keys;
    /// without them the test is skipped.
    #[test]
    #[ignore = "needs Panasonic's download and the update keys"]
    fn real_update() {
        let (Some(download), Some(keys)) = (
            std::env::var_os("NOVEM_UPDATE"),
            std::env::var_os("NOVEM_KEYS"),
        ) else {
            println!("skipped: set NOVEM_UPDATE and NOVEM_KEYS");
            return;
        };
        let started = std::time::Instant::now();
        let update = Update::open(Path::new(&download)).unwrap();
        let image = update.image().unwrap();
        let dir = tempfile::tempdir().unwrap();
        let files = CameraFiles::new(dir.path());
        let store = KeyStore {
            dir: PathBuf::from(keys),
        };
        let keys = store.find(&image);
        assert!(keys.aes.is_some(), "no working payload key in NOVEM_KEYS");
        let installed = install(&update, &keys, &files, |_| {}).unwrap();
        println!("{installed:?} in {:?}", started.elapsed());

        let flash = fs::read(files.flash()).unwrap();
        let mut machine = crate::Machine::default();
        let images = machine
            .boot_from_flash_at(&flash, 0, &crate::BootOptions::default())
            .unwrap();
        assert!(!images.is_empty());
    }

    #[test]
    fn a_damaged_download_is_refused_in_plain_words() {
        let dir = tempfile::tempdir().unwrap();
        let files = CameraFiles::new(dir.path());
        let mut update = update();
        let last = update.data.len() - 1;
        update.data[last] ^= 0xFF;
        let keys = Keys {
            aes: Some(AES),
            public: None,
        };
        let error = install(&update, &keys, &files, |_| {}).unwrap_err();
        assert!(error.to_string().contains("Download it again"), "{error}");
        assert!(!files.flash().exists());
    }

    /// A flash image whose boot table puts stage 0 two blocks into the
    /// program partition, with a version block for `version`.
    fn versioned_flash(version: u16) -> Vec<u8> {
        let program = 0x80000;
        let mut flash = vec![0xFF; 0xC0000];
        flash[program..program + 64].fill(0);
        flash[program..program + 8].copy_from_slice(&0x4_0000_0000u64.to_le_bytes());
        flash[program + 16..program + 20].copy_from_slice(&2u32.to_le_bytes());
        flash[program + 20..program + 24].copy_from_slice(&0x100u32.to_le_bytes());
        let block = program + 0x400 + VERSION_IN_STAGE0;
        flash[block..block + 2].copy_from_slice(&version.to_le_bytes());
        flash[block + 8..block + 10].copy_from_slice(&version.to_le_bytes());
        flash
    }

    #[test]
    fn the_installed_version_can_be_lowered() {
        let mut flash = versioned_flash(0x0210);
        assert_eq!(installed_version(&flash), Some(0x0210));
        assert_eq!(set_installed_version(&mut flash, 0x0200).unwrap(), 0x0210);
        assert_eq!(installed_version(&flash), Some(0x0200));
        let block = 0x80400 + VERSION_IN_STAGE0;
        assert_eq!(flash[block + 8..block + 10], [0x00, 0x02]);
    }

    #[test]
    fn something_else_where_the_version_goes_is_left_alone() {
        let mut flash = versioned_flash(0x0210);
        flash[0x80400 + VERSION_IN_STAGE0 + 8] = 0x11;
        assert!(installed_version(&flash).is_none());
        assert!(matches!(
            set_installed_version(&mut flash, 0x0200),
            Err(InstallError::NoVersion)
        ));
        assert!(set_installed_version(&mut [0xFF; 0x100], 0x0200).is_err());
    }

    #[test]
    fn versions_read_as_the_camera_stores_them() {
        assert_eq!(parse_version("2.1"), Some(0x0210));
        assert_eq!(parse_version("2.10"), Some(0x0210));
        assert_eq!(parse_version("2.0"), Some(0x0200));
        assert_eq!(parse_version("1.05"), Some(0x0105));
        assert_eq!(parse_version("12.34"), Some(0x1234));
        for bad in ["2", "2.", ".1", "2.100", "a.1", "123.4"] {
            assert_eq!(parse_version(bad), None, "{bad}");
        }
    }
}
