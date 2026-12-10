// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Novem contributors

//! The card folder as the camera reads it: a 4 GiB SDHC card with one FAT32
//! partition, laid out the way the SD Association's formatter lays out
//! cards of that size (partition at sector 8192, 32 KiB clusters). The
//! image is built from the folder when the card goes in, and files the
//! camera writes go back to the folder with [`sync_to_folder`].

use std::fs;
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::Path;

use novem_core::sd::{BLOCK, BlockStore, SparseStore};

/// 4 GiB in 512-byte blocks.
pub const CARD_BLOCKS: u64 = 8 * 1024 * 1024;
/// Where the partition starts.
const PARTITION_START: u64 = 8192;
const CLUSTER: u32 = 32 * 1024;
/// FAT32 with LBA addressing.
const PARTITION_TYPE: u8 = 0x0C;

/// Builds the card image from `folder`. A missing folder is an empty
/// card.
pub fn build(folder: &Path) -> io::Result<SparseStore> {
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
    if folder.is_dir() {
        copy_in(folder, &fs.root_dir())?;
    }
    drop(fs);
    Ok(store)
}

/// Copies what the camera wrote back into `folder`: new folders and files,
/// and files whose contents changed. Nothing in the folder is deleted.
/// Returns how many files were written.
pub fn sync_to_folder(store: &mut dyn BlockStore, folder: &Path) -> io::Result<usize> {
    let mut disk = Partition::new(store, PARTITION_START, CARD_BLOCKS - PARTITION_START);
    let fs = fatfs::FileSystem::new(&mut disk, fatfs::FsOptions::new())?;
    fs::create_dir_all(folder)?;
    copy_out(&fs.root_dir(), folder)
}

fn copy_in<T: fatfs::ReadWriteSeek>(from: &Path, to: &fatfs::Dir<'_, T>) -> io::Result<()> {
    let mut items: Vec<_> = fs::read_dir(from)?.collect::<Result<_, _>>()?;
    items.sort_by_key(|item| item.file_name());
    for item in items {
        let name = item.file_name().to_string_lossy().into_owned();
        if name.starts_with('.') {
            continue;
        }
        let kind = item.file_type()?;
        if kind.is_dir() {
            copy_in(&item.path(), &to.create_dir(&name)?)?;
        } else if kind.is_file() {
            let mut file = to.create_file(&name)?;
            file.truncate()?;
            io::copy(&mut fs::File::open(item.path())?, &mut file)?;
            file.flush()?;
        }
    }
    Ok(())
}

fn copy_out<T: fatfs::ReadWriteSeek>(from: &fatfs::Dir<'_, T>, to: &Path) -> io::Result<usize> {
    let mut written = 0;
    for entry in from.iter() {
        let entry = entry?;
        let name = entry.file_name();
        if name == "." || name == ".." || name.contains(['/', '\\']) {
            continue;
        }
        let path = to.join(&name);
        if entry.is_dir() {
            fs::create_dir_all(&path)?;
            written += copy_out(&entry.to_dir(), &path)?;
        } else {
            let mut data = Vec::with_capacity(entry.len() as usize);
            entry.to_file().read_to_end(&mut data)?;
            if fs::read(&path).ok().as_deref() != Some(data.as_slice()) {
                fs::write(&path, &data)?;
                written += 1;
            }
        }
    }
    Ok(written)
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

    #[test]
    fn files_go_onto_the_card_and_new_ones_come_back() {
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path().join("card");
        fs::create_dir_all(folder.join("PRIVATE")).unwrap();
        fs::write(folder.join("S9___V21.bin"), vec![0x5A; 100_000]).unwrap();
        fs::write(folder.join("PRIVATE/notes.txt"), b"hello").unwrap();

        let mut store = build(&folder).unwrap();
        let mut mbr = [0u8; BLOCK];
        store.read_block(0, &mut mbr);
        assert_eq!(&mbr[0x1FE..], &[0x55, 0xAA]);
        assert_eq!(mbr[0x1C2], PARTITION_TYPE);

        {
            let mut disk =
                Partition::new(&mut store, PARTITION_START, CARD_BLOCKS - PARTITION_START);
            let fs = fatfs::FileSystem::new(&mut disk, fatfs::FsOptions::new()).unwrap();
            assert_eq!(fs.fat_type(), fatfs::FatType::Fat32);
            let mut data = Vec::new();
            fs.root_dir()
                .open_file("S9___V21.bin")
                .unwrap()
                .read_to_end(&mut data)
                .unwrap();
            assert_eq!(data, vec![0x5A; 100_000]);
            let dcim = fs.root_dir().create_dir("DCIM").unwrap();
            let mut photo = dcim.create_file("P1000001.JPG").unwrap();
            photo.write_all(b"jpeg").unwrap();
        }

        let out = dir.path().join("out");
        assert_eq!(sync_to_folder(&mut store, &out).unwrap(), 3);
        assert_eq!(fs::read(out.join("DCIM/P1000001.JPG")).unwrap(), b"jpeg");
        assert_eq!(sync_to_folder(&mut store, &out).unwrap(), 0, "unchanged");
    }

    #[test]
    fn a_missing_folder_is_an_empty_formatted_card() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = build(&dir.path().join("nothing")).unwrap();
        let mut disk = Partition::new(&mut store, PARTITION_START, CARD_BLOCKS - PARTITION_START);
        let fs = fatfs::FileSystem::new(&mut disk, fatfs::FsOptions::new()).unwrap();
        assert_eq!(fs.root_dir().iter().count(), 0);
    }
}
