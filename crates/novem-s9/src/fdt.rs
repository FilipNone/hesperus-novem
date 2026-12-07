// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Novem contributors

//! Just enough flattened device tree handling to rewrite the kernel command
//! line, so a bring-up run can see kernel output without changing the
//! firmware image on disk.

pub const FDT_MAGIC: u32 = 0xd00d_feed;

const BEGIN_NODE: u32 = 1;
const END_NODE: u32 = 2;
const PROP: u32 = 3;
const NOP: u32 = 4;
const END: u32 = 9;

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum FdtError {
    #[error("not a device tree blob")]
    BadMagic,
    #[error("device tree structure block runs past the end of the blob")]
    Truncated,
    #[error("no bootargs property in /chosen")]
    NoBootargs,
    #[error("command line is longer than the {0}-byte bootargs property")]
    TooLong(usize),
}

fn be32(blob: &[u8], offset: usize) -> Option<u32> {
    let bytes = blob.get(offset..offset + 4)?;
    Some(u32::from_be_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]))
}

fn string_at(blob: &[u8], strings_offset: usize, name_offset: u32) -> Option<&str> {
    let start = strings_offset.checked_add(name_offset as usize)?;
    let tail = blob.get(start..)?;
    let end = tail.iter().position(|b| *b == 0)?;
    std::str::from_utf8(&tail[..end]).ok()
}

/// Locates the `bootargs` value inside `/chosen`: its offset and length.
pub fn find_bootargs(blob: &[u8]) -> Result<(usize, usize), FdtError> {
    if be32(blob, 0) != Some(FDT_MAGIC) {
        return Err(FdtError::BadMagic);
    }
    let struct_offset = be32(blob, 8).ok_or(FdtError::Truncated)? as usize;
    let strings_offset = be32(blob, 12).ok_or(FdtError::Truncated)? as usize;
    let mut cursor = struct_offset;
    let mut path: Vec<String> = Vec::new();
    loop {
        let token = be32(blob, cursor).ok_or(FdtError::Truncated)?;
        cursor += 4;
        match token {
            BEGIN_NODE => {
                let end = blob[cursor..]
                    .iter()
                    .position(|b| *b == 0)
                    .ok_or(FdtError::Truncated)?;
                let name = std::str::from_utf8(&blob[cursor..cursor + end])
                    .map_err(|_| FdtError::Truncated)?
                    .to_owned();
                path.push(name);
                cursor = (cursor + end + 1 + 3) & !3;
            }
            END_NODE => {
                path.pop();
            }
            PROP => {
                let len = be32(blob, cursor).ok_or(FdtError::Truncated)? as usize;
                let name_offset = be32(blob, cursor + 4).ok_or(FdtError::Truncated)?;
                cursor += 8;
                let name = string_at(blob, strings_offset, name_offset)
                    .ok_or(FdtError::Truncated)?
                    .to_owned();
                let value_offset = cursor;
                cursor = (cursor + len + 3) & !3;
                if name == "bootargs" && path.iter().any(|p| p == "chosen") {
                    return Ok((value_offset, len));
                }
            }
            NOP => {}
            END => break,
            _ => return Err(FdtError::Truncated),
        }
    }
    Err(FdtError::NoBootargs)
}

/// Overwrites `/chosen/bootargs` in place. The property length is fixed, so
/// the new command line is padded with spaces or must fit.
pub fn set_bootargs(blob: &mut [u8], cmdline: &str) -> Result<(), FdtError> {
    let (offset, len) = find_bootargs(blob)?;
    let usable = len.saturating_sub(1);
    if cmdline.len() > usable {
        return Err(FdtError::TooLong(usable));
    }
    let value = &mut blob[offset..offset + len];
    value.fill(b' ');
    value[..cmdline.len()].copy_from_slice(cmdline.as_bytes());
    if len > 0 {
        value[len - 1] = 0;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Builds a minimal blob with a `/chosen` node carrying `bootargs`.
    fn synthetic_blob(bootargs: &str) -> Vec<u8> {
        let mut blob = Vec::new();
        let header_len = 40;
        let mut structure = Vec::new();
        structure.extend_from_slice(&BEGIN_NODE.to_be_bytes());
        structure.push(0);
        structure.extend_from_slice(&[0, 0, 0]);
        structure.extend_from_slice(&BEGIN_NODE.to_be_bytes());
        structure.extend_from_slice(b"chosen\0");
        while structure.len() % 4 != 0 {
            structure.push(0);
        }
        structure.extend_from_slice(&PROP.to_be_bytes());
        structure.extend_from_slice(&((bootargs.len() + 1) as u32).to_be_bytes());
        structure.extend_from_slice(&0u32.to_be_bytes());
        structure.extend_from_slice(bootargs.as_bytes());
        structure.push(0);
        while structure.len() % 4 != 0 {
            structure.push(0);
        }
        structure.extend_from_slice(&END_NODE.to_be_bytes());
        structure.extend_from_slice(&END_NODE.to_be_bytes());
        structure.extend_from_slice(&END.to_be_bytes());

        let mut strings = Vec::new();
        strings.extend_from_slice(b"bootargs\0");

        let struct_offset = header_len;
        let strings_offset = struct_offset + structure.len();
        let total = strings_offset + strings.len();
        blob.extend_from_slice(&FDT_MAGIC.to_be_bytes());
        blob.extend_from_slice(&(total as u32).to_be_bytes());
        blob.extend_from_slice(&(struct_offset as u32).to_be_bytes());
        blob.extend_from_slice(&(strings_offset as u32).to_be_bytes());
        blob.extend_from_slice(&0u32.to_be_bytes());
        blob.extend_from_slice(&17u32.to_be_bytes());
        blob.extend_from_slice(&16u32.to_be_bytes());
        blob.extend_from_slice(&0u32.to_be_bytes());
        blob.extend_from_slice(&(strings.len() as u32).to_be_bytes());
        blob.extend_from_slice(&(structure.len() as u32).to_be_bytes());
        blob.extend_from_slice(&structure);
        blob.extend_from_slice(&strings);
        blob
    }

    #[test]
    fn finds_and_rewrites_bootargs() {
        let mut blob = synthetic_blob("console=null");
        let (offset, len) = find_bootargs(&blob).unwrap();
        assert_eq!(&blob[offset..offset + len - 1], b"console=null");
        set_bootargs(&mut blob, "console=tty0").unwrap();
        let (offset, len) = find_bootargs(&blob).unwrap();
        assert_eq!(&blob[offset..offset + len - 1], b"console=tty0");
    }

    #[test]
    fn a_longer_command_line_is_rejected() {
        let mut blob = synthetic_blob("x");
        assert_eq!(
            set_bootargs(&mut blob, "far too long"),
            Err(FdtError::TooLong(1))
        );
    }

    #[test]
    fn a_blob_without_chosen_is_reported() {
        let mut blob = synthetic_blob("x");
        let (offset, _len) = find_bootargs(&blob).unwrap();
        blob[offset] = b'y';
        // Renaming the property is not possible here, so corrupt the node name.
        let name = blob
            .windows(6)
            .position(|w| w == b"chosen")
            .expect("node name");
        blob[name] = b'x';
        assert_eq!(find_bootargs(&blob), Err(FdtError::NoBootargs));
    }

    #[test]
    fn a_non_blob_is_rejected() {
        assert_eq!(find_bootargs(&[0; 64]), Err(FdtError::BadMagic));
    }
}
