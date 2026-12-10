// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Novem contributors

//! The card folder as the camera reads it: a 4 GiB SDHC card with one FAT32
//! partition, laid out the way the SD Association's formatter lays out
//! cards of that size (partition at sector 8192, 32 KiB clusters). The
//! image is built from the folder when the card goes in, and files the
//! camera writes go back to the folder with [`sync_to_folder`].

use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::fs;
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::{Component, Path};

use novem_core::sd::{BLOCK, BlockStore, SparseStore};
use sha2::{Digest, Sha256};

/// 4 GiB in 512-byte blocks.
pub const CARD_BLOCKS: u64 = 8 * 1024 * 1024;
/// Where the partition starts.
const PARTITION_START: u64 = 8192;
const CLUSTER: u32 = 32 * 1024;
/// FAT32 with LBA addressing.
const PARTITION_TYPE: u8 = 0x0C;

/// What was on a card when it was built, by path from the card's root, so
/// a sync can tell what the camera changed from what changed in the
/// folder since.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Baseline {
    files: BTreeMap<String, [u8; 32]>,
    dirs: BTreeSet<String>,
}

/// A card image built from a folder.
#[derive(Debug)]
pub struct Built {
    pub store: SparseStore,
    pub baseline: Baseline,
    /// What couldn't go on the card, and why.
    pub skipped: Vec<String>,
}

/// What [`sync_to_folder`] did.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Synced {
    /// Files written to the folder.
    pub written: usize,
    /// What couldn't be copied, and why.
    pub failed: Vec<String>,
}

/// Builds the card image from `folder`. A missing folder is an empty
/// card. Files the card can't hold, such as names FAT doesn't allow or a
/// second name that differs only in case, are left out and listed.
pub fn build(folder: &Path) -> io::Result<Built> {
    let mut store = SparseStore::new(CARD_BLOCKS);
    write_mbr(&mut store);
    let partition_blocks = CARD_BLOCKS - PARTITION_START;
    let mut disk = Partition::new(&mut store, PARTITION_START, partition_blocks);
    fatfs::format_volume(
        &mut disk,
        fatfs::FormatVolumeOptions::new()
            .fat_type(fatfs::FatType::Fat32)
            .bytes_per_cluster(CLUSTER)
            .total_sectors(partition_blocks as u32)
            .volume_label(*b"LUMIX      ")
            .volume_id(0x4E39_0009),
    )?;
    disk.seek(SeekFrom::Start(0))?;
    let fs = fatfs::FileSystem::new(&mut disk, fatfs::FsOptions::new())?;
    let mut baseline = Baseline::default();
    let mut skipped = Vec::new();
    if folder.is_dir() {
        copy_in(folder, &fs.root_dir(), "", &mut baseline, &mut skipped)?;
    }
    drop(fs);
    Ok(Built {
        store,
        baseline,
        skipped,
    })
}

/// Copies what the camera wrote back into `folder`: new folders, new files
/// and files the camera changed. With the card's `baseline`, a file the
/// camera left alone is never copied, so files removed or edited in the
/// folder meanwhile stay that way. Without one, every file that differs
/// from the folder's copy is copied. Nothing in the folder is deleted.
pub fn sync_to_folder(
    store: &mut dyn BlockStore,
    folder: &Path,
    baseline: Option<&Baseline>,
) -> io::Result<Synced> {
    let mut disk = Partition::new(store, PARTITION_START, CARD_BLOCKS - PARTITION_START);
    let fs = fatfs::FileSystem::new(&mut disk, fatfs::FsOptions::new())?;
    fs::create_dir_all(folder)?;
    let mut synced = Synced::default();
    copy_out(&fs.root_dir(), folder, "", baseline, &mut synced);
    Ok(synced)
}

fn copy_in<T: fatfs::ReadWriteSeek>(
    from: &Path,
    to: &fatfs::Dir<'_, T>,
    prefix: &str,
    baseline: &mut Baseline,
    skipped: &mut Vec<String>,
) -> io::Result<()> {
    let mut items: Vec<_> = fs::read_dir(from)?.collect::<Result<_, _>>()?;
    items.sort_by_key(|item| item.file_name());
    // FAT compares names without case.
    let mut taken = HashSet::new();
    for item in items {
        let Ok(name) = item.file_name().into_string() else {
            skipped.push(format!(
                "{prefix}{}: the name isn't Unicode",
                item.file_name().to_string_lossy()
            ));
            continue;
        };
        if name.starts_with('.') {
            continue;
        }
        let path = format!("{prefix}{name}");
        let kind = item.file_type()?;
        if !kind.is_dir() && !kind.is_file() {
            continue;
        }
        if !taken.insert(name.to_uppercase()) {
            skipped.push(format!("{path}: another name differs only in case"));
            continue;
        }
        if kind.is_dir() {
            match to.create_dir(&name) {
                Ok(dir) => {
                    baseline.dirs.insert(path.clone());
                    copy_in(&item.path(), &dir, &format!("{path}/"), baseline, skipped)?;
                }
                Err(error) => skipped.push(format!("{path}: {error}")),
            }
        } else {
            match copy_file_in(&item.path(), to, &name) {
                Ok(digest) => {
                    baseline.files.insert(path, digest);
                }
                Err(error) => {
                    // A half-copied file would look like one the camera
                    // wrote.
                    let _ = to.remove(&name);
                    skipped.push(format!("{path}: {error}"));
                }
            }
        }
    }
    Ok(())
}

fn copy_file_in<T: fatfs::ReadWriteSeek>(
    from: &Path,
    to: &fatfs::Dir<'_, T>,
    name: &str,
) -> io::Result<[u8; 32]> {
    let mut file = to.create_file(name)?;
    file.truncate()?;
    let mut source = Hashing::new(fs::File::open(from)?);
    io::copy(&mut source, &mut file)?;
    file.flush()?;
    Ok(source.digest())
}

fn copy_out<T: fatfs::ReadWriteSeek>(
    from: &fatfs::Dir<'_, T>,
    root: &Path,
    prefix: &str,
    baseline: Option<&Baseline>,
    synced: &mut Synced,
) {
    for entry in from.iter() {
        let entry = match entry {
            Ok(entry) => entry,
            Err(error) => {
                synced.failed.push(format!("{prefix}: {error}"));
                break;
            }
        };
        let name = entry.file_name();
        if name == "." || name == ".." {
            continue;
        }
        let path = format!("{prefix}{name}");
        if !safe_name(&name) {
            synced
                .failed
                .push(format!("{path}: not a name the folder can hold"));
            continue;
        }
        let result = if entry.is_dir() {
            // A folder the camera made appears even when it's empty. One
            // that was on the card from the start only comes back for a
            // file the camera wrote into it.
            let made = baseline.is_none_or(|b| !b.dirs.contains(&path));
            let created = if made {
                ensure_dirs(root, &path)
            } else {
                Ok(())
            };
            created.map(|()| copy_out(&entry.to_dir(), root, &format!("{path}/"), baseline, synced))
        } else {
            copy_file_out(&entry, root, prefix, &path, baseline).map(|wrote| {
                synced.written += usize::from(wrote);
            })
        };
        if let Err(error) = result {
            synced.failed.push(format!("{path}: {error}"));
        }
    }
}

/// Copies one file from the card if the camera changed it. Returns whether
/// it wrote the folder's copy.
fn copy_file_out<T: fatfs::ReadWriteSeek>(
    entry: &fatfs::DirEntry<'_, T>,
    root: &Path,
    dir: &str,
    path: &str,
    baseline: Option<&Baseline>,
) -> io::Result<bool> {
    let mut card = Hashing::new(entry.to_file());
    io::copy(&mut card, &mut io::sink())?;
    let digest = card.digest();
    if baseline.is_some_and(|b| b.files.get(path) == Some(&digest)) {
        return Ok(false);
    }
    ensure_dirs(root, dir.trim_end_matches('/'))?;
    let target = root.join(path);
    match fs::symlink_metadata(&target) {
        Ok(meta) if !meta.is_file() => {
            return Err(io::Error::other("the folder has a link or folder there"));
        }
        Ok(_) => {
            let mut host = Hashing::new(fs::File::open(&target)?);
            io::copy(&mut host, &mut io::sink())?;
            if host.digest() == digest {
                return Ok(false);
            }
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => return Err(error),
    }
    // Written next to it and renamed over, so the folder never holds half
    // a file.
    let name = entry.file_name();
    let temp = target.with_file_name(format!(".{name}.novem-sync"));
    let written = fs::File::create(&temp).and_then(|mut out| {
        io::copy(&mut entry.to_file(), &mut out)?;
        out.sync_all()
    });
    if let Err(error) = written.and_then(|()| fs::rename(&temp, &target)) {
        let _ = fs::remove_file(&temp);
        return Err(error);
    }
    Ok(true)
}

/// Makes each folder on `path`, from `root` down, refusing to go through
/// links.
fn ensure_dirs(root: &Path, path: &str) -> io::Result<()> {
    let mut at = root.to_path_buf();
    for part in path.split('/').filter(|part| !part.is_empty()) {
        at.push(part);
        match fs::symlink_metadata(&at) {
            Ok(meta) if meta.is_dir() => {}
            Ok(_) => return Err(io::Error::other("the folder has a file or link there")),
            Err(error) if error.kind() == io::ErrorKind::NotFound => fs::create_dir(&at)?,
            Err(error) => return Err(error),
        }
    }
    Ok(())
}

/// Whether a name read off the card is one plain name in the folder. The
/// card's own names can't hold these characters, but a crafted image can.
fn safe_name(name: &str) -> bool {
    const RESERVED: [&str; 4] = ["CON", "PRN", "AUX", "NUL"];
    let mut parts = Path::new(name).components();
    let plain = matches!(parts.next(), Some(Component::Normal(part)) if part == name)
        && parts.next().is_none();
    let stem = name.split('.').next().unwrap_or("").to_ascii_uppercase();
    let device = RESERVED.contains(&stem.as_str())
        || ((stem.starts_with("COM") || stem.starts_with("LPT"))
            && stem.len() == 4
            && stem.as_bytes()[3].is_ascii_digit());
    plain
        && !name.contains(['/', '\\', ':', '*', '?', '"', '<', '>', '|'])
        && !name.chars().any(char::is_control)
        && !(cfg!(windows) && device)
}

/// Hashes what goes through it.
struct Hashing<R> {
    inner: R,
    hash: Sha256,
}

impl<R: Read> Hashing<R> {
    fn new(inner: R) -> Self {
        Self {
            inner,
            hash: Sha256::new(),
        }
    }

    fn digest(self) -> [u8; 32] {
        let mut out = [0u8; 32];
        out.copy_from_slice(&self.hash.finalize());
        out
    }
}

impl<R: Read> Read for Hashing<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let read = self.inner.read(buf)?;
        self.hash.update(&buf[..read]);
        Ok(read)
    }
}

/// A master boot record with one partition covering the rest of the card.
fn write_mbr(store: &mut SparseStore) {
    let mut mbr = [0u8; BLOCK];
    let entry = &mut mbr[0x1BE..0x1CE];
    entry[4] = PARTITION_TYPE;
    // CHS fields say "use LBA".
    entry[1..4].copy_from_slice(&[0xFE, 0xFF, 0xFF]);
    entry[5..8].copy_from_slice(&[0xFE, 0xFF, 0xFF]);
    entry[8..12].copy_from_slice(&(PARTITION_START as u32).to_le_bytes());
    entry[12..16].copy_from_slice(&((CARD_BLOCKS - PARTITION_START) as u32).to_le_bytes());
    mbr[0x1FE] = 0x55;
    mbr[0x1FF] = 0xAA;
    store.write_block(0, &mbr);
}

/// A byte stream over a run of blocks, for the FAT library.
struct Partition<'a> {
    store: &'a mut dyn BlockStore,
    first: u64,
    len: u64,
    pos: u64,
}

impl<'a> Partition<'a> {
    fn new(store: &'a mut dyn BlockStore, first: u64, blocks: u64) -> Self {
        Self {
            store,
            first,
            len: blocks * BLOCK as u64,
            pos: 0,
        }
    }
}

impl Read for Partition<'_> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let mut done = 0;
        let mut block = [0u8; BLOCK];
        while done < buf.len() && self.pos < self.len {
            let lba = self.first + self.pos / BLOCK as u64;
            let offset = (self.pos % BLOCK as u64) as usize;
            let take = (BLOCK - offset)
                .min(buf.len() - done)
                .min((self.len - self.pos) as usize);
            self.store.read_block(lba, &mut block);
            buf[done..done + take].copy_from_slice(&block[offset..offset + take]);
            done += take;
            self.pos += take as u64;
        }
        Ok(done)
    }
}

impl Write for Partition<'_> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let mut done = 0;
        let mut block = [0u8; BLOCK];
        while done < buf.len() && self.pos < self.len {
            let lba = self.first + self.pos / BLOCK as u64;
            let offset = (self.pos % BLOCK as u64) as usize;
            let take = (BLOCK - offset)
                .min(buf.len() - done)
                .min((self.len - self.pos) as usize);
            if take < BLOCK {
                self.store.read_block(lba, &mut block);
            }
            block[offset..offset + take].copy_from_slice(&buf[done..done + take]);
            self.store.write_block(lba, &block);
            done += take;
            self.pos += take as u64;
        }
        if done == 0 && !buf.is_empty() {
            return Err(io::Error::new(
                io::ErrorKind::WriteZero,
                "past the card's end",
            ));
        }
        Ok(done)
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl Seek for Partition<'_> {
    fn seek(&mut self, to: SeekFrom) -> io::Result<u64> {
        let target = match to {
            SeekFrom::Start(at) => Some(at),
            SeekFrom::End(delta) => self.len.checked_add_signed(delta),
            SeekFrom::Current(delta) => self.pos.checked_add_signed(delta),
        };
        let target = target
            .filter(|at| *at <= self.len)
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "seek outside the card"))?;
        self.pos = target;
        Ok(target)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn with_card<R>(
        store: &mut SparseStore,
        f: impl FnOnce(&fatfs::Dir<'_, &mut Partition<'_>>) -> R,
    ) -> R {
        let mut disk = Partition::new(store, PARTITION_START, CARD_BLOCKS - PARTITION_START);
        let fs = fatfs::FileSystem::new(&mut disk, fatfs::FsOptions::new()).unwrap();
        f(&fs.root_dir())
    }

    #[test]
    fn files_go_onto_the_card_and_new_ones_come_back() {
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path().join("card");
        fs::create_dir_all(folder.join("PRIVATE")).unwrap();
        fs::write(folder.join("S9___V21.bin"), vec![0x5A; 100_000]).unwrap();
        fs::write(folder.join("PRIVATE/notes.txt"), b"hello").unwrap();

        let Built {
            mut store,
            baseline,
            skipped,
        } = build(&folder).unwrap();
        assert!(skipped.is_empty());
        let mut mbr = [0u8; BLOCK];
        store.read_block(0, &mut mbr);
        assert_eq!(&mbr[0x1FE..], &[0x55, 0xAA]);
        assert_eq!(mbr[0x1C2], PARTITION_TYPE);

        with_card(&mut store, |root| {
            let mut data = Vec::new();
            root.open_file("S9___V21.bin")
                .unwrap()
                .read_to_end(&mut data)
                .unwrap();
            assert_eq!(data, vec![0x5A; 100_000]);
            let dcim = root.create_dir("DCIM").unwrap();
            let mut photo = dcim.create_file("P1000001.JPG").unwrap();
            photo.write_all(b"jpeg").unwrap();
        });

        let synced = sync_to_folder(&mut store, &folder, Some(&baseline)).unwrap();
        assert_eq!(synced.written, 1, "{synced:?}");
        assert_eq!(fs::read(folder.join("DCIM/P1000001.JPG")).unwrap(), b"jpeg");
        let again = sync_to_folder(&mut store, &folder, Some(&baseline)).unwrap();
        assert_eq!(again.written, 0, "unchanged");

        let out = dir.path().join("out");
        let fresh = sync_to_folder(&mut store, &out, None).unwrap();
        assert_eq!(fresh.written, 3, "without a baseline every file is new");
    }

    #[test]
    fn the_folder_wins_over_files_the_camera_left_alone() {
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path();
        fs::create_dir_all(folder.join("A")).unwrap();
        fs::write(folder.join("A/gone.txt"), b"old").unwrap();
        fs::write(folder.join("edited.txt"), b"old").unwrap();
        fs::write(folder.join("camera.txt"), b"old").unwrap();
        let Built {
            mut store,
            baseline,
            ..
        } = build(folder).unwrap();

        fs::remove_dir_all(folder.join("A")).unwrap();
        fs::write(folder.join("edited.txt"), b"new on the host").unwrap();
        with_card(&mut store, |root| {
            let mut file = root.open_file("camera.txt").unwrap();
            file.truncate().unwrap();
            file.write_all(b"new from the camera").unwrap();
        });

        let synced = sync_to_folder(&mut store, folder, Some(&baseline)).unwrap();
        assert_eq!(synced.written, 1);
        assert!(!folder.join("A").exists(), "removed in the folder");
        assert_eq!(
            fs::read(folder.join("edited.txt")).unwrap(),
            b"new on the host"
        );
        assert_eq!(
            fs::read(folder.join("camera.txt")).unwrap(),
            b"new from the camera"
        );
        let leftovers = fs::read_dir(folder)
            .unwrap()
            .filter(|e| {
                e.as_ref()
                    .unwrap()
                    .file_name()
                    .to_string_lossy()
                    .starts_with('.')
            })
            .count();
        assert_eq!(leftovers, 0, "no temporary files");
    }

    // Needs a folder that tells case apart and allows `?` in names.
    #[cfg(target_os = "linux")]
    #[test]
    fn names_the_card_cant_hold_are_left_out() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("NOTES.TXT"), b"upper").unwrap();
        fs::write(dir.path().join("notes.txt"), b"lower").unwrap();
        fs::write(dir.path().join("a?b"), b"x").unwrap();
        let Built {
            mut store,
            baseline,
            skipped,
        } = build(dir.path()).unwrap();
        assert_eq!(skipped.len(), 2, "{skipped:?}");
        let synced = sync_to_folder(&mut store, dir.path(), Some(&baseline)).unwrap();
        assert_eq!(synced, Synced::default());
        assert_eq!(fs::read(dir.path().join("NOTES.TXT")).unwrap(), b"upper");
        assert_eq!(fs::read(dir.path().join("notes.txt")).unwrap(), b"lower");
    }

    #[test]
    fn only_plain_names_leave_the_card() {
        for good in ["P1000001.JPG", "My photo (2).jpg", "x.y.z"] {
            assert!(safe_name(good), "{good}");
        }
        for bad in ["", ".", "..", "a/b", "a\\b", "C:evil", "/etc", "x\u{7}"] {
            assert!(!safe_name(bad), "{bad:?}");
        }
    }

    #[cfg(unix)]
    #[test]
    fn writes_never_follow_links_out_of_the_folder() {
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path().join("card");
        let outside = dir.path().join("outside");
        fs::create_dir_all(&folder).unwrap();
        fs::create_dir_all(&outside).unwrap();
        let Built { mut store, .. } = build(&folder).unwrap();
        std::os::unix::fs::symlink(&outside, folder.join("DCIM")).unwrap();
        with_card(&mut store, |root| {
            let dcim = root.create_dir("DCIM").unwrap();
            dcim.create_file("P1.JPG").unwrap().write_all(b"x").unwrap();
        });
        let synced = sync_to_folder(&mut store, &folder, None).unwrap();
        assert_eq!(synced.written, 0);
        assert_eq!(synced.failed.len(), 1, "{synced:?}");
        assert_eq!(fs::read_dir(&outside).unwrap().count(), 0);
    }

    #[test]
    fn a_missing_folder_is_an_empty_formatted_card() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = build(&dir.path().join("nothing")).unwrap().store;
        let mut disk = Partition::new(&mut store, PARTITION_START, CARD_BLOCKS - PARTITION_START);
        let fs = fatfs::FileSystem::new(&mut disk, fatfs::FsOptions::new()).unwrap();
        assert_eq!(fs.root_dir().iter().count(), 0);
    }
}
