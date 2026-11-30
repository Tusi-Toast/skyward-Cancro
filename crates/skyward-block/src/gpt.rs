//! Grow cancro's system partition over the tail of userdata, in place, for any
//! eMMC size. The stock table leaves system at 1.25 GiB; LineageOS 21 needs a
//! 3 GiB one (its transfer list erases up to block 750000). Rather than carry
//! one table per eMMC size -- and rather than trust a 32-bit `dd seek` to reach
//! the backup GPT -- this reads the table the phone actually has, edits the two
//! boundaries, recomputes both CRCs, and writes the primary and backup tables
//! with 64-bit seeks.

use std::fs::{File, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::Path;

use anyhow::{anyhow, ensure, Context, Result};

const SECTOR: usize = 512;
const HEADER_LBA: usize = 1;
const HEADER_SIZE: usize = 92;
const ENTRY_SIZE: usize = 128;
const BACKUP_SECTORS: u64 = 33;

/// The system partition this port wants: 6000000 sectors of 512 bytes = 3 GB.
/// LineageOS 21's erase command reaches block 750000 at 4096 bytes each, which
/// is exactly byte 3072000000 -- the last byte of this partition.
pub const SYSTEM_SECTORS: u64 = 6_000_000;

/// Offsets in a GPT partition entry.
const ENTRY_START: usize = 32;   // u64: first LBA
const ENTRY_END: usize = 40;     // u64: last LBA (inclusive)
const ENTRY_NAME: usize = 56;    // 72 bytes: UTF-16LE name

/// Offsets in a GPT header.
const HDR_ALT_LBA: usize = 32;   // u64
const HDR_MY_LBA: usize = 24;    // u64
const HDR_PART_CRC: usize = 88;  // u32: CRC of the partition entry array
const HDR_HEADER_CRC: usize = 16;// u32: CRC of this header with this field zero

fn u64_at(b: &[u8], at: usize) -> u64 {
    u64::from_le_bytes(b[at..at + 8].try_into().expect("8 bytes"))
}

fn u32_at(b: &[u8], at: usize) -> u32 {
    u32::from_le_bytes(b[at..at + 4].try_into().expect("4 bytes"))
}

fn put_u64(b: &mut [u8], at: usize, value: u64) {
    b[at..at + 8].copy_from_slice(&value.to_le_bytes());
}

fn put_u32(b: &mut [u8], at: usize, value: u32) {
    b[at..at + 4].copy_from_slice(&value.to_le_bytes());
}

/// CRC-32/ISO-HDLC, the polynomial and initial/final values the GPT spec uses.
fn crc32(data: &[u8]) -> u32 {
    let mut crc = 0xFFFF_FFFFu32;
    for &byte in data {
        crc ^= byte as u32;
        for _ in 0..8 {
            crc = if crc & 1 != 0 { (crc >> 1) ^ 0xEDB8_8320 } else { crc >> 1 };
        }
    }
    !crc
}

fn entry_name(e: &[u8]) -> String {
    let words: Vec<u16> = e[ENTRY_NAME..ENTRY_NAME + 72]
        .chunks_exact(2)
        .map(|c| u16::from_le_bytes([c[0], c[1]]))
        .take_while(|&w| w != 0)
        .collect();
    String::from_utf16_lossy(&words)
}

/// A parsed primary GPT: the first HEADER_LBA+1 sectors, plus the offsets the
/// header declares for its entry array.
pub struct Table {
    raw: Vec<u8>,
    part_lba: u64,
    part_count: u32,
    part_size: u32,
    first_usable: u64,
    last_usable: u64,
    disk_guid: [u8; 16],
}

impl Table {
    /// The raw bytes, kept so the caller can back the old table up.
    pub fn bytes(&self) -> &[u8] { &self.raw }

    /// Size of the system partition in sectors, read from the live table.
    pub fn system_sectors(&self) -> Result<u64> {
        let begin = self.part_lba as usize * SECTOR;
        let len = self.part_count as usize * self.part_size as usize;
        let entries = &self.raw[begin..begin + len];
        for i in 0..self.part_count as usize {
            let at = i * self.part_size as usize;
            let e = &entries[at..at + self.part_size as usize];
            if e[..16].iter().all(|&b| b == 0) { continue; }
            if entry_name(e) == "system" {
                return Ok(u64_at(e, ENTRY_END) - u64_at(e, ENTRY_START) + 1);
            }
        }
        Err(anyhow!("no system partition in GPT"))
    }

    pub fn parse(raw: Vec<u8>) -> Result<Self> {
        ensure!(raw.len() >= 34 * SECTOR, "GPT short: {} bytes", raw.len());
        let h = &raw[HEADER_LBA * SECTOR..HEADER_LBA * SECTOR + HEADER_SIZE];
        ensure!(&h[..8] == b"EFI PART", "no GPT header");

        let stored_crc = u32_at(h, HDR_HEADER_CRC);
        let mut zeroed = h.to_vec();
        put_u32(&mut zeroed, HDR_HEADER_CRC, 0);
        ensure!(crc32(&zeroed) == stored_crc, "GPT header CRC mismatch");

        let part_lba = u64_at(h, 72);
        let part_count = u32_at(h, 80);
        let part_size = u32_at(h, 84);
        let entries_bytes = part_count as usize * part_size as usize;
        let begin = part_lba as usize * SECTOR;
        ensure!(
            begin + entries_bytes <= raw.len(),
            "GPT entries beyond read table: {} + {} > {}",
            begin, entries_bytes, raw.len()
        );

        let stored = u32_at(h, HDR_PART_CRC);
        let actual = crc32(&raw[begin..begin + entries_bytes]);
        ensure!(stored == actual, "GPT entries CRC mismatch");

        let mut guid = [0u8; 16];
        guid.copy_from_slice(&h[56..72]);
        let first_usable = u64_at(h, 40);
        let last_usable = u64_at(h, 48);
        Ok(Self {
            raw,
            part_lba,
            part_count,
            part_size,
            first_usable,
            last_usable,
            disk_guid: guid,
        })
    }

    /// Edit system's end and userdata's start. Returns the two new tables.
    fn grow(&self, sectors: u64) -> Result<(Vec<u8>, Vec<u8>, u64, u64)> {
        ensure!(sectors > BACKUP_SECTORS, "impossibly small disk");
        let last_usable = sectors - BACKUP_SECTORS - 1; // before the backup table
        ensure!(self.last_usable == last_usable,
            "disk size {} does not match the table's last usable LBA {} (expected {})",
            sectors, self.last_usable, last_usable);

        let begin = self.part_lba as usize * SECTOR;
        let len = self.part_count as usize * self.part_size as usize;
        let mut entries = self.raw[begin..begin + len].to_vec();

        let mut system_idx = None;
        let mut data_idx = None;
        for i in 0..self.part_count as usize {
            let at = i * self.part_size as usize;
            let e = &entries[at..at + self.part_size as usize];
            if e[..16].iter().all(|&b| b == 0) { continue; }
            match entry_name(e).as_str() {
                "system" => system_idx = Some(i),
                "userdata" => data_idx = Some(i),
                _ => {}
            }
        }
        let sys = system_idx.ok_or_else(|| anyhow!("no system partition in GPT"))?;
        let dat = data_idx.ok_or_else(|| anyhow!("no userdata partition in GPT"))?;

        let sys_at = sys * self.part_size as usize;
        let dat_at = dat * self.part_size as usize;
        let sys_start = u64_at(&entries, sys_at + ENTRY_START);
        let old_sys_end = u64_at(&entries, sys_at + ENTRY_END);
        let old_data_start = u64_at(&entries, dat_at + ENTRY_START);
        let data_end = u64_at(&entries, dat_at + ENTRY_END);

        ensure!(old_sys_end < old_data_start, "system is not before userdata");
        let sys_end = sys_start + SYSTEM_SECTORS - 1;
        // Leave the same alignment gap the factory table uses (2048 sectors).
        let data_start = ((sys_end + 1 + 2047) / 2048) * 2048;
        ensure!(data_start > sys_end && data_start < data_end,
            "no room to grow: system end {}, userdata {}..{}", sys_end, data_start, data_end);

        put_u64(&mut entries, sys_at + ENTRY_END, sys_end);
        put_u64(&mut entries, dat_at + ENTRY_START, data_start);
        let entries_crc = crc32(&entries);

        let base = &self.raw[HEADER_LBA * SECTOR..HEADER_LBA * SECTOR + HEADER_SIZE];
        let mut primary = self.raw.clone();
        let mut ph = base.to_vec();
        put_u64(&mut ph, HDR_MY_LBA, HEADER_LBA as u64);
        put_u64(&mut ph, HDR_ALT_LBA, sectors - 1);
        put_u64(&mut ph, 72, 2); // primary entries start at LBA 2
        put_u32(&mut ph, HDR_PART_CRC, entries_crc);
        put_u32(&mut ph, HDR_HEADER_CRC, 0);
        let hcrc = crc32(&ph);
        put_u32(&mut ph, HDR_HEADER_CRC, hcrc);
        primary[HEADER_LBA * SECTOR..HEADER_LBA * SECTOR + HEADER_SIZE].copy_from_slice(&ph);
        primary[begin..begin + len].copy_from_slice(&entries);

        // Backup: entries in the first 32 sectors, header in the last one.
        let backup_lba = sectors - BACKUP_SECTORS;
        let mut backup = vec![0u8; BACKUP_SECTORS as usize * SECTOR];
        backup[..len].copy_from_slice(&entries);
        let mut bh = base.to_vec();
        put_u64(&mut bh, HDR_MY_LBA, sectors - 1);
        put_u64(&mut bh, HDR_ALT_LBA, HEADER_LBA as u64);
        put_u64(&mut bh, 72, backup_lba);
        put_u32(&mut bh, HDR_PART_CRC, entries_crc);
        put_u32(&mut bh, HDR_HEADER_CRC, 0);
        let hcrc = crc32(&bh);
        put_u32(&mut bh, HDR_HEADER_CRC, hcrc);
        let h_at = (BACKUP_SECTORS as usize - 1) * SECTOR;
        backup[h_at..h_at + HEADER_SIZE].copy_from_slice(&bh);

        Ok((primary, backup, sys_end, data_start))
    }
}

/// Read the primary GPT from a whole-disk block device.
pub fn read(device: &Path) -> Result<Vec<u8>> {
    let mut f = File::open(device).with_context(|| format!("open {}", device.display()))?;
    let mut raw = vec![0u8; 34 * SECTOR];
    f.read_exact(&mut raw).with_context(|| format!("read GPT from {}", device.display()))?;
    Ok(raw)
}

/// Write the primary at LBA 0 and the backup at the end of the disk, using a
/// real 64-bit seek. Busybox 1.22's `dd seek=` overflows past 2 GiB and fails
/// with EINVAL; Rust's File::seek does not.
pub fn write(device: &Path, primary: &[u8], backup: &[u8], sectors: u64) -> Result<()> {
    let mut f = OpenOptions::new().write(true).open(device)
        .with_context(|| format!("open {} for writing", device.display()))?;
    f.seek(SeekFrom::Start(0))?;
    f.write_all(primary)?;
    f.seek(SeekFrom::Start((sectors - BACKUP_SECTORS) * SECTOR as u64))?;
    f.write_all(backup)?;
    f.sync_all()?;
    Ok(())
}

/// Build the new tables in memory without touching the device. Kept public so
/// the UI can check the plan before writing anything.
pub fn plan(raw: Vec<u8>, sectors: u64) -> Result<(Vec<u8>, Vec<u8>, u64, u64)> {
    Table::parse(raw)?.grow(sectors)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_table() -> (Vec<u8>, u64) {
        // A 16 GiB-style table with 27 entries, system 786432..4194303 and
        // userdata 4194304..30777310, built the same way the phone's is.
        let sectors = 30_777_344u64;
        let count = 27u32;
        let mut raw = vec![0u8; 34 * SECTOR];
        let mut h = vec![0u8; HEADER_SIZE];
        h[..8].copy_from_slice(b"EFI PART");
        put_u64(&mut h, 24, 1);
        put_u64(&mut h, 32, sectors - 1);
        put_u64(&mut h, 40, 34);
        put_u64(&mut h, 48, sectors - 34);
        put_u64(&mut h, 72, 2);
        put_u32(&mut h, 80, count);
        put_u32(&mut h, 84, 128);
        h[56..72].copy_from_slice(&[1u8; 16]);

        let mut entries = vec![0u8; count as usize * 128];
        let mut put = |i: usize, name: &str, start: u64, end: u64| {
            let at = i * 128;
            let wide: Vec<u16> = name.encode_utf16().collect();
            for (j, w) in wide.iter().enumerate() {
                entries[at + ENTRY_NAME + j * 2..at + ENTRY_NAME + j * 2 + 2]
                    .copy_from_slice(&w.to_le_bytes());
            }
            put_u64(&mut entries, at + ENTRY_START, start);
            put_u64(&mut entries, at + ENTRY_END, end);
        };
        put(22, "system", 786432, 4194303);
        put(24, "userdata", 4194304, sectors - 34);
        put_u32(&mut h, 88, crc32(&entries));
        let hcrc = crc32(&h);
        put_u32(&mut h, 16, hcrc);

        raw[SECTOR..SECTOR + HEADER_SIZE].copy_from_slice(&h);
        raw[2 * SECTOR..2 * SECTOR + entries.len()].copy_from_slice(&entries);
        (raw, sectors)
    }

    #[test]
    fn crc_matches_the_spec_vector() {
        assert_eq!(crc32(b"123456789"), 0xCBF4_3926);
    }

    #[test]
    fn grows_system_to_3g_and_keeps_crcs_valid() {
        let (raw, sectors) = sample_table();
        let (primary, backup, sys_end, data_start) = plan(raw, sectors).unwrap();
        assert_eq!(sys_end, 786432 + SYSTEM_SECTORS - 1);
        assert_eq!(data_start, 6_787_072);
        assert_eq!(data_start - sys_end - 1, 640); // 2048-alignment gap

        for (data, lba, part_lba) in [(&primary, 1u64, 2u64), (&backup, sectors - 1, sectors - 33)] {
            let h = &data[lba as usize * SECTOR..lba as usize * SECTOR + HEADER_SIZE];
            let mut z = h.to_vec();
            put_u32(&mut z, HDR_HEADER_CRC, 0);
            assert_eq!(crc32(&z), u32_at(h, HDR_HEADER_CRC), "header CRC");
            assert_eq!(u64_at(h, 72), part_lba, "entries LBA");
            let p = part_lba as usize * SECTOR;
            assert_eq!(crc32(&data[p..p + 27 * 128]), u32_at(h, HDR_PART_CRC), "entries CRC");
        }
        assert_eq!(primary[..SECTOR], vec![0u8; SECTOR], "protective MBR untouched");
        assert_eq!(u64_at(&primary[SECTOR..], HDR_ALT_LBA), sectors - 1);
        assert_eq!(u64_at(&backup[(BACKUP_SECTORS as usize - 1) * SECTOR..], HDR_MY_LBA), sectors - 1);
    }

    #[test]
    fn refuses_a_table_whose_disk_size_disagrees() {
        let (raw, _) = sample_table();
        let err = plan(raw, 61_157_376).unwrap_err();
        assert!(err.to_string().contains("does not match"), "{err:#}");
    }
}
