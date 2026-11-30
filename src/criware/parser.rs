//! CRIWARE binary parsers: `@UTF` tables, ACB cue sheets, AFS2/AWB archives, HCA & ADX headers.

use std::collections::{HashMap, HashSet};
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::ops::Range;
use std::path::Path;

use serde::Serialize;

#[inline]
fn read_u16_be(data: &[u8], off: usize) -> Option<u16> {
    let b = data.get(off..off + 2)?;
    Some(u16::from_be_bytes([b[0], b[1]]))
}

#[inline]
fn read_i16_be(data: &[u8], off: usize) -> Option<i16> {
    let b = data.get(off..off + 2)?;
    Some(i16::from_be_bytes([b[0], b[1]]))
}

#[inline]
fn read_u32_be(data: &[u8], off: usize) -> Option<u32> {
    let b = data.get(off..off + 4)?;
    Some(u32::from_be_bytes([b[0], b[1], b[2], b[3]]))
}

#[inline]
fn read_i32_be(data: &[u8], off: usize) -> Option<i32> {
    let b = data.get(off..off + 4)?;
    Some(i32::from_be_bytes([b[0], b[1], b[2], b[3]]))
}

#[inline]
fn read_u64_be(data: &[u8], off: usize) -> Option<u64> {
    let b = data.get(off..off + 8)?;
    Some(u64::from_be_bytes([
        b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7],
    ]))
}

#[inline]
fn read_i64_be(data: &[u8], off: usize) -> Option<i64> {
    let b = data.get(off..off + 8)?;
    Some(i64::from_be_bytes([
        b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7],
    ]))
}

#[inline]
fn read_u16_le(data: &[u8], off: usize) -> Option<u16> {
    let b = data.get(off..off + 2)?;
    Some(u16::from_le_bytes([b[0], b[1]]))
}

#[inline]
fn read_u32_le(data: &[u8], off: usize) -> Option<u32> {
    let b = data.get(off..off + 4)?;
    Some(u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
}

#[derive(Debug, Clone)]
pub enum UtfValue<'a> {
    U8(u8),
    I8(i8),
    U16(u16),
    I16(i16),
    U32(u32),
    I32(i32),
    U64(u64),
    I64(i64),
    F32(f32),
    F64(f64),
    String(&'a str),
    Bytes(&'a [u8]),
    Guid(&'a [u8]),
}

#[derive(Debug, Clone, Copy)]
enum ColStorage {
    Zero,
    Constant,
    PerRow,
}

#[derive(Debug, Clone, Copy)]
enum ColType {
    U8 = 0x00,
    I8 = 0x01,
    U16 = 0x02,
    I16 = 0x03,
    U32 = 0x04,
    I32 = 0x05,
    U64 = 0x06,
    I64 = 0x07,
    F32 = 0x08,
    F64 = 0x09,
    String = 0x0A,
    Bytes = 0x0B,
    Guid = 0x0C,
}

impl ColType {
    fn from_nibble(n: u8) -> Option<Self> {
        match n {
            0x00 => Some(Self::U8),
            0x01 => Some(Self::I8),
            0x02 => Some(Self::U16),
            0x03 => Some(Self::I16),
            0x04 => Some(Self::U32),
            0x05 => Some(Self::I32),
            0x06 => Some(Self::U64),
            0x07 => Some(Self::I64),
            0x08 => Some(Self::F32),
            0x09 => Some(Self::F64),
            0x0A => Some(Self::String),
            0x0B => Some(Self::Bytes),
            0x0C => Some(Self::Guid),
            _ => None,
        }
    }

    fn size_bytes(self) -> usize {
        match self {
            Self::U8 | Self::I8 => 1,
            Self::U16 | Self::I16 => 2,
            Self::U32 | Self::I32 | Self::F32 | Self::String => 4,
            Self::U64 | Self::I64 | Self::F64 | Self::Bytes => 8,
            Self::Guid => 16,
        }
    }
}

#[derive(Debug, Clone)]
struct UtfColumn {
    #[allow(dead_code)]
    name: String,
    col_type: ColType,
    storage: ColStorage,
    /// Offset either in the constant schema region (`Constant`) or inside each row (`PerRow`).
    offset: usize,
}

#[derive(Debug)]
pub struct UtfTable<'a> {
    data: &'a [u8],
    pub table_name: &'a str,
    rows_abs: usize,
    strings_abs: usize,
    data_abs: usize,
    row_stride: usize,
    pub num_rows: usize,
    columns: Vec<UtfColumn>,
    col_index: HashMap<String, usize>,
}

fn read_cstr_at(buf: &[u8], offset: usize) -> &str {
    if offset >= buf.len() {
        return "";
    }
    let slice = &buf[offset..];
    let end = slice.iter().position(|&b| b == 0).unwrap_or(slice.len());
    std::str::from_utf8(&slice[..end]).unwrap_or("")
}

impl<'a> UtfTable<'a> {
    pub fn parse(raw: &'a [u8]) -> Result<Self, String> {
        if raw.len() < 32 {
            return Err("UTF table too small".to_owned());
        }
        if &raw[0..4] != b"@UTF" {
            return Err("invalid @UTF magic".to_owned());
        }

        let table_size = read_u32_be(raw, 4).ok_or("EOF table_size")? as usize;
        let data = if 8 + table_size <= raw.len() {
            &raw[..8 + table_size]
        } else {
            raw
        };

        let rows_rel = read_u16_be(data, 0x0A).ok_or("EOF rows_offset")? as usize;
        let strings_rel = read_u32_be(data, 0x0C).ok_or("EOF strings_offset")? as usize;
        let data_rel = read_u32_be(data, 0x10).ok_or("EOF data_offset")? as usize;
        let table_name_off = read_u32_be(data, 0x14).ok_or("EOF table_name_off")? as usize;
        let num_columns = read_u16_be(data, 0x18).ok_or("EOF num_columns")? as usize;
        let row_stride = read_u16_be(data, 0x1A).ok_or("EOF row_stride")? as usize;
        let num_rows = read_u32_be(data, 0x1C).ok_or("EOF num_rows")? as usize;

        let rows_abs = 0x08 + rows_rel;
        let strings_abs = 0x08 + strings_rel;
        let data_abs = 0x08 + data_rel;

        if strings_abs > data.len() {
            return Err("UTF strings offset out of bounds".to_owned());
        }
        if num_columns > 4096 {
            return Err(format!("UTF table has implausible column count: {num_columns}"));
        }

        let table_name = strings_abs
            .checked_add(table_name_off)
            .map(|off| read_cstr_at(data, off))
            .unwrap_or("");

        let mut cursor = 0x20usize;
        let mut row_cursor = 0usize;
        let mut columns = Vec::with_capacity(num_columns);
        let mut col_index = HashMap::with_capacity(num_columns);

        for idx in 0..num_columns {
            let flags = *data.get(cursor).ok_or("EOF column flags")?;
            cursor += 1;

            let col_type = ColType::from_nibble(flags & 0x0F)
                .ok_or_else(|| format!("unknown @UTF column type 0x{:02X}", flags & 0x0F))?;

            let has_name = (flags & 0x10) != 0;
            let name = if has_name {
                let name_off = read_u32_be(data, cursor).ok_or("EOF col name")? as usize;
                cursor += 4;
                let str_off = strings_abs
                    .checked_add(name_off)
                    .ok_or("UTF column name offset overflow")?;
                read_cstr_at(data, str_off).to_owned()
            } else {
                format!("col_{idx}")
            };

            let storage = match flags & 0xE0 {
                0x20 => ColStorage::Constant,
                0x40 => ColStorage::PerRow,
                _ => ColStorage::Zero,
            };

            let offset = match storage {
                ColStorage::Zero => 0,
                ColStorage::Constant => {
                    let off = cursor;
                    cursor += col_type.size_bytes();
                    off
                }
                ColStorage::PerRow => {
                    let off = row_cursor;
                    row_cursor += col_type.size_bytes();
                    off
                }
            };

            col_index.insert(name.clone(), idx);
            columns.push(UtfColumn {
                name,
                col_type,
                storage,
                offset,
            });
        }

        Ok(Self {
            data,
            table_name,
            rows_abs,
            strings_abs,
            data_abs,
            row_stride,
            num_rows,
            columns,
            col_index,
        })
    }

    fn read_cell(&self, row: usize, col: &UtfColumn) -> Option<UtfValue<'a>> {
        if row >= self.num_rows {
            return None;
        }
        let abs = match col.storage {
            ColStorage::Zero => {
                return Some(match col.col_type {
                    ColType::U8 => UtfValue::U8(0),
                    ColType::I8 => UtfValue::I8(0),
                    ColType::U16 => UtfValue::U16(0),
                    ColType::I16 => UtfValue::I16(0),
                    ColType::U32 => UtfValue::U32(0),
                    ColType::I32 => UtfValue::I32(0),
                    ColType::U64 => UtfValue::U64(0),
                    ColType::I64 => UtfValue::I64(0),
                    ColType::F32 => UtfValue::F32(0.0),
                    ColType::F64 => UtfValue::F64(0.0),
                    ColType::String => UtfValue::String(""),
                    ColType::Bytes => UtfValue::Bytes(&[]),
                    ColType::Guid => UtfValue::Guid(&[]),
                });
            }
            ColStorage::Constant => col.offset,
            ColStorage::PerRow => {
                let row_off = row
                    .checked_mul(self.row_stride)?
                    .checked_add(col.offset)?;
                self.rows_abs.checked_add(row_off)?
            }
        };

        Some(match col.col_type {
            ColType::U8 => UtfValue::U8(*self.data.get(abs)?),
            ColType::I8 => UtfValue::I8(*self.data.get(abs)? as i8),
            ColType::U16 => UtfValue::U16(read_u16_be(self.data, abs)?),
            ColType::I16 => UtfValue::I16(read_i16_be(self.data, abs)?),
            ColType::U32 => UtfValue::U32(read_u32_be(self.data, abs)?),
            ColType::I32 => UtfValue::I32(read_i32_be(self.data, abs)?),
            ColType::U64 => UtfValue::U64(read_u64_be(self.data, abs)?),
            ColType::I64 => UtfValue::I64(read_i64_be(self.data, abs)?),
            ColType::F32 => UtfValue::F32(f32::from_bits(read_u32_be(self.data, abs)?)),
            ColType::F64 => UtfValue::F64(f64::from_bits(read_u64_be(self.data, abs)?)),
            ColType::String => {
                let off = read_u32_be(self.data, abs)? as usize;
                let str_off = self.strings_abs.checked_add(off)?;
                UtfValue::String(read_cstr_at(self.data, str_off))
            }
            ColType::Bytes => {
                let off = read_u32_be(self.data, abs)? as usize;
                let size = read_u32_be(self.data, abs + 4)? as usize;
                let start = self.data_abs.checked_add(off)?;
                let end = start.checked_add(size)?;
                if end > self.data.len() {
                    return None;
                }
                UtfValue::Bytes(&self.data[start..end])
            }
            ColType::Guid => {
                let end = abs.checked_add(16)?;
                UtfValue::Guid(self.data.get(abs..end)?)
            }
        })
    }

    pub fn get(&self, row: usize, col_name: &str) -> Option<UtfValue<'a>> {
        let &idx = self.col_index.get(col_name)?;
        self.read_cell(row, &self.columns[idx])
    }

    pub fn get_u32(&self, row: usize, col_name: &str) -> Option<u32> {
        match self.get(row, col_name)? {
            UtfValue::U8(v) => Some(v as u32),
            UtfValue::I8(v) => Some(v as u32),
            UtfValue::U16(v) => Some(v as u32),
            UtfValue::I16(v) => Some(v as u32),
            UtfValue::U32(v) => Some(v),
            UtfValue::I32(v) => Some(v as u32),
            _ => None,
        }
    }

    pub fn get_i32(&self, row: usize, col_name: &str) -> Option<i32> {
        match self.get(row, col_name)? {
            UtfValue::U8(v) => Some(v as i32),
            UtfValue::I8(v) => Some(v as i32),
            UtfValue::U16(v) => Some(v as i32),
            UtfValue::I16(v) => Some(v as i32),
            UtfValue::U32(v) => Some(v as i32),
            UtfValue::I32(v) => Some(v),
            _ => None,
        }
    }

    pub fn get_str(&self, row: usize, col_name: &str) -> Option<&'a str> {
        match self.get(row, col_name)? {
            UtfValue::String(s) => Some(s),
            _ => None,
        }
    }

    pub fn get_bytes(&self, row: usize, col_name: &str) -> Option<&'a [u8]> {
        match self.get(row, col_name)? {
            UtfValue::Bytes(b) => Some(b),
            _ => None,
        }
    }
}

/// Fast extraction of the cue sheet `Name` from an ACB buffer or header prefix.
pub fn extract_acb_name(acb_bytes: &[u8]) -> Option<String> {
    let table = UtfTable::parse(acb_bytes).ok()?;
    if table.num_rows == 0 {
        return None;
    }
    let name = table.get_str(0, "Name")?;
    if name.is_empty() {
        None
    } else {
        Some(name.to_owned())
    }
}

const MAX_AFS2_ENTRIES: usize = 100_000;
const AWB_HEADER_PREFIX_BYTES: usize = 2048;

#[inline]
fn align_up_u64(val: u64, alignment: u64) -> u64 {
    if alignment <= 1 {
        return val;
    }
    if alignment.is_power_of_two() {
        (val + alignment - 1) & !(alignment - 1)
    } else {
        let rem = val % alignment;
        if rem == 0 {
            val
        } else {
            val + (alignment - rem)
        }
    }
}

fn parse_afs2_entries_from_table(
    table_bytes: &[u8],
    offset_size: usize,
    id_size: usize,
    entry_count: usize,
    alignment: u64,
    total_len: u64,
) -> Result<(HashMap<u32, Range<u64>>, Vec<u32>), String> {
    let ids_len = entry_count * id_size;
    let mut subfiles = HashMap::with_capacity(entry_count);
    let mut ordered_ids = Vec::with_capacity(entry_count);

    let read_id = |idx: usize| -> Option<u32> {
        let off = idx * id_size;
        match id_size {
            2 => read_u16_le(table_bytes, off).map(|v| v as u32),
            4 => read_u32_le(table_bytes, off),
            _ => None,
        }
    };

    let read_off = |idx: usize| -> Option<u64> {
        let off = ids_len + idx * offset_size;
        match offset_size {
            2 => read_u16_le(table_bytes, off).map(|v| v as u64),
            4 => read_u32_le(table_bytes, off).map(|v| v as u64),
            _ => None,
        }
    };

    for i in 0..entry_count {
        let id = read_id(i).ok_or("EOF AFS2 id")?;
        let raw_start = read_off(i).ok_or("EOF AFS2 start")?;
        let raw_end = read_off(i + 1).ok_or("EOF AFS2 end")?;

        let aligned_start = align_up_u64(raw_start, alignment);
        let start = aligned_start.min(raw_end).min(total_len);
        let end = raw_end.min(total_len);
        subfiles.insert(id, start..end);
        ordered_ids.push(id);
    }

    Ok((subfiles, ordered_ids))
}

#[derive(Debug, Clone)]
pub struct Afs2Archive {
    pub subfiles: HashMap<u32, Range<usize>>,
    pub ordered_ids: Vec<u32>,
}

impl Afs2Archive {
    pub fn parse(data: &[u8]) -> Result<Self, String> {
        if data.len() < 16 {
            return Err("AFS2 archive too small".to_owned());
        }
        if &data[0..4] != b"AFS2" {
            return Err("invalid AFS2 magic".to_owned());
        }

        let offset_size = data[5] as usize;
        let id_size = data[6] as usize;
        let entry_count = read_u32_le(data, 8).ok_or("EOF entry_count")? as usize;
        // Bytes 12..14 = block alignment (u16 LE); bytes 14..16 = AFS2 v2 encryption subkey.
        let alignment = read_u16_le(data, 12).ok_or("EOF alignment")? as u64;

        if !matches!(offset_size, 2 | 4) || !matches!(id_size, 2 | 4) {
            return Err(format!(
                "unsupported AFS2 field sizes: offset_size={offset_size}, id_size={id_size}"
            ));
        }
        if entry_count > MAX_AFS2_ENTRIES {
            return Err(format!("AFS2 entry_count too large: {entry_count}"));
        }

        let ids_start = 16usize;
        let table_bytes_len = entry_count
            .checked_mul(id_size)
            .and_then(|v| v.checked_add((entry_count + 1).checked_mul(offset_size)?))
            .ok_or("AFS2 table size overflow")?;
        let offsets_end = ids_start
            .checked_add(table_bytes_len)
            .ok_or("AFS2 table offset overflow")?;
        if offsets_end > data.len() {
            return Err("AFS2 table truncated".to_owned());
        }

        let (subfiles_u64, ordered_ids) = parse_afs2_entries_from_table(
            &data[ids_start..offsets_end],
            offset_size,
            id_size,
            entry_count,
            alignment,
            data.len() as u64,
        )?;

        let subfiles = subfiles_u64
            .into_iter()
            .map(|(id, r)| (id, (r.start as usize)..(r.end as usize)))
            .collect();

        Ok(Self {
            subfiles,
            ordered_ids,
        })
    }

    pub fn get<'a>(&self, data: &'a [u8], id: u32) -> Option<&'a [u8]> {
        let range = self.subfiles.get(&id)?.clone();
        data.get(range)
    }
}

/// Seek-based AFS2/AWB index that avoids reading large `.awb` files into memory.
#[derive(Debug, Clone)]
pub struct Afs2FileIndex {
    pub subfiles: HashMap<u32, Range<u64>>,
    pub ordered_ids: Vec<u32>,
}

impl Afs2FileIndex {
    pub fn parse_reader<R: Read + Seek>(reader: &mut R) -> Result<Self, String> {
        let file_len = reader.seek(SeekFrom::End(0)).map_err(|e| e.to_string())?;
        if file_len < 16 {
            return Err("AFS2 archive too small".to_owned());
        }
        reader.seek(SeekFrom::Start(0)).map_err(|e| e.to_string())?;

        let mut hdr = [0u8; 16];
        reader.read_exact(&mut hdr).map_err(|e| e.to_string())?;
        if &hdr[0..4] != b"AFS2" {
            return Err("invalid AFS2 magic".to_owned());
        }

        let offset_size = hdr[5] as usize;
        let id_size = hdr[6] as usize;
        let entry_count = read_u32_le(&hdr, 8).ok_or("EOF entry_count")? as usize;
        // Bytes 12..14 = block alignment (u16 LE); bytes 14..16 = AFS2 v2 encryption subkey.
        let alignment = read_u16_le(&hdr, 12).ok_or("EOF alignment")? as u64;

        if !matches!(offset_size, 2 | 4) || !matches!(id_size, 2 | 4) {
            return Err(format!(
                "unsupported AFS2 field sizes: offset_size={offset_size}, id_size={id_size}"
            ));
        }
        if entry_count > MAX_AFS2_ENTRIES {
            return Err(format!("AFS2 entry_count too large: {entry_count}"));
        }

        let table_bytes_len = entry_count
            .checked_mul(id_size)
            .and_then(|v| v.checked_add((entry_count + 1).checked_mul(offset_size)?))
            .ok_or("AFS2 table size overflow")?;
        if 16u64.saturating_add(table_bytes_len as u64) > file_len {
            return Err("AFS2 table truncated".to_owned());
        }

        let mut table_bytes = vec![0u8; table_bytes_len];
        reader
            .read_exact(&mut table_bytes)
            .map_err(|e| e.to_string())?;

        let (subfiles, ordered_ids) = parse_afs2_entries_from_table(
            &table_bytes,
            offset_size,
            id_size,
            entry_count,
            alignment,
            file_len,
        )?;

        Ok(Self {
            subfiles,
            ordered_ids,
        })
    }

    pub fn read_subfile_prefix<R: Read + Seek>(
        &self,
        reader: &mut R,
        id: u32,
        max_bytes: usize,
    ) -> Option<Vec<u8>> {
        let range = self.subfiles.get(&id)?.clone();
        let avail = range.end.checked_sub(range.start)?;
        let to_read = (avail as usize).min(max_bytes);
        if to_read == 0 {
            return None;
        }
        reader.seek(SeekFrom::Start(range.start)).ok()?;
        let mut buf = vec![0u8; to_read];
        reader.read_exact(&mut buf).ok()?;
        Some(buf)
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct AudioStreamInfo {
    pub codec: String,
    pub sample_rate: u32,
    pub channels: u8,
    pub total_samples: u64,
    pub duration_sec: f64,
    pub loop_enabled: bool,
    pub loop_start_samples: Option<u64>,
    pub loop_end_samples: Option<u64>,
    pub loop_start_ms: Option<f64>,
    pub loop_end_ms: Option<f64>,
    pub loop_start_sec: Option<f64>,
    pub loop_end_sec: Option<f64>,
}

impl AudioStreamInfo {
    /// Parses a CRIWARE HCA header (supports plain and `0x80`-masked chunk tags).
    pub fn parse_hca(data: &[u8]) -> Option<Self> {
        if data.len() < 16 {
            return None;
        }
        let magic = [
            data[0] & 0x7F,
            data[1] & 0x7F,
            data[2] & 0x7F,
            data[3] & 0x7F,
        ];
        if &magic != b"HCA\0" {
            return None;
        }

        let header_size = (read_u16_be(data, 6)? as usize).min(data.len());
        let mut cursor = 8usize;

        let mut sample_rate = 0u32;
        let mut channels = 0u8;
        let mut frame_count = 0u32;
        let mut encoder_delay = 0u16;
        let mut encoder_padding = 0u16;

        let mut loop_enabled = false;
        let mut loop_start_frame = 0u32;
        let mut loop_end_frame = 0u32;
        let mut loop_start_delay = 0u16;
        let mut loop_end_padding = 0u16;

        while cursor + 4 <= header_size {
            let tag = [
                data[cursor] & 0x7F,
                data[cursor + 1] & 0x7F,
                data[cursor + 2] & 0x7F,
                data[cursor + 3] & 0x7F,
            ];

            match &tag {
                b"fmt\0" => {
                    if cursor + 16 > header_size {
                        break;
                    }
                    channels = data[cursor + 4];
                    sample_rate = ((data[cursor + 5] as u32) << 16)
                        | ((data[cursor + 6] as u32) << 8)
                        | (data[cursor + 7] as u32);
                    frame_count = read_u32_be(data, cursor + 8)?;
                    encoder_delay = read_u16_be(data, cursor + 12)?;
                    encoder_padding = read_u16_be(data, cursor + 14)?;
                    cursor += 16;
                }
                b"comp" => {
                    if cursor + 16 > header_size {
                        break;
                    }
                    cursor += 16;
                }
                b"dec\0" => {
                    if cursor + 12 > header_size {
                        break;
                    }
                    cursor += 12;
                }
                b"vbr\0" => {
                    if cursor + 8 > header_size {
                        break;
                    }
                    cursor += 8;
                }
                b"ath\0" => {
                    if cursor + 6 > header_size {
                        break;
                    }
                    cursor += 6;
                }
                b"ciph" => {
                    if cursor + 6 > header_size {
                        break;
                    }
                    cursor += 6;
                }
                b"rva\0" => {
                    if cursor + 8 > header_size {
                        break;
                    }
                    cursor += 8;
                }
                b"loop" => {
                    if cursor + 16 > header_size {
                        break;
                    }
                    loop_start_frame = read_u32_be(data, cursor + 4)?;
                    loop_end_frame = read_u32_be(data, cursor + 8)?;
                    loop_start_delay = read_u16_be(data, cursor + 12)?;
                    loop_end_padding = read_u16_be(data, cursor + 14)?;
                    loop_enabled = loop_end_frame >= loop_start_frame;
                    cursor += 16;
                }
                b"comm" => {
                    if cursor + 5 > header_size {
                        break;
                    }
                    let len = data[cursor + 4] as usize;
                    cursor = cursor.saturating_add(5 + len + 1);
                }
                b"pad\0" => {
                    break;
                }
                _ => {
                    break;
                }
            }
        }

        if sample_rate == 0 || channels == 0 {
            return None;
        }

        let raw_samples = frame_count as u64 * 1024;
        let total_samples = raw_samples.saturating_sub(encoder_delay as u64 + encoder_padding as u64);
        let duration_sec = total_samples as f64 / sample_rate as f64;

        let (loop_start_samples, loop_end_samples, loop_start_ms, loop_end_ms, loop_start_sec, loop_end_sec) =
            if loop_enabled && total_samples > 0 {
                let ls = (loop_start_frame as u64 * 1024)
                    .saturating_add(loop_start_delay as u64)
                    .saturating_sub(encoder_delay as u64);
                let le = ((loop_end_frame as u64 + 1) * 1024)
                    .saturating_sub(loop_end_padding as u64 + encoder_delay as u64)
                    .min(total_samples);
                if le > ls {
                    let sr = sample_rate as f64;
                    let ls_sec = ls as f64 / sr;
                    let le_sec = le as f64 / sr;
                    (
                        Some(ls),
                        Some(le),
                        Some(round3(ls_sec * 1000.0)),
                        Some(round3(le_sec * 1000.0)),
                        Some(round6(ls_sec)),
                        Some(round6(le_sec)),
                    )
                } else {
                    (None, None, None, None, None, None)
                }
            } else {
                (None, None, None, None, None, None)
            };

        Some(Self {
            codec: "HCA".to_owned(),
            sample_rate,
            channels,
            total_samples,
            duration_sec: round6(duration_sec),
            loop_enabled: loop_start_samples.is_some(),
            loop_start_samples,
            loop_end_samples,
            loop_start_ms,
            loop_end_ms,
            loop_start_sec,
            loop_end_sec,
        })
    }

    /// Fallback parser for CRI ADX headers (`0x80 0x00`).
    pub fn parse_adx(data: &[u8]) -> Option<Self> {
        if data.len() < 32 || data[0] != 0x80 || data[1] != 0x00 {
            return None;
        }
        let channels = data[7];
        let sample_rate = read_u32_be(data, 8)?;
        let total_samples = read_u32_be(data, 12)? as u64;
        if sample_rate == 0 || channels == 0 {
            return None;
        }

        let version = data[18];
        let (loop_enabled, loop_start_samples, loop_end_samples) = if version == 4 && data.len() >= 52 {
            let loop_flag = read_u32_be(data, 36).unwrap_or(0) != 0;
            let ls = read_u32_be(data, 40).unwrap_or(0) as u64;
            let le = read_u32_be(data, 48).unwrap_or(0) as u64;
            if loop_flag && le > ls {
                (true, Some(ls), Some(le.min(total_samples)))
            } else {
                (false, None, None)
            }
        } else if version == 3 && data.len() >= 40 {
            let loop_flag = read_u32_be(data, 24).unwrap_or(0) != 0;
            let ls = read_u32_be(data, 28).unwrap_or(0) as u64;
            let le = read_u32_be(data, 36).unwrap_or(0) as u64;
            if loop_flag && le > ls {
                (true, Some(ls), Some(le.min(total_samples)))
            } else {
                (false, None, None)
            }
        } else {
            (false, None, None)
        };

        let sr = sample_rate as f64;
        let loop_start_sec = loop_start_samples.map(|s| round6(s as f64 / sr));
        let loop_end_sec = loop_end_samples.map(|s| round6(s as f64 / sr));
        let loop_start_ms = loop_start_sec.map(|s| round3(s * 1000.0));
        let loop_end_ms = loop_end_sec.map(|s| round3(s * 1000.0));

        Some(Self {
            codec: "ADX".to_owned(),
            sample_rate,
            channels,
            total_samples,
            duration_sec: round6(total_samples as f64 / sr),
            loop_enabled,
            loop_start_samples,
            loop_end_samples,
            loop_start_ms,
            loop_end_ms,
            loop_start_sec,
            loop_end_sec,
        })
    }

    pub fn parse_any(data: &[u8]) -> Option<Self> {
        Self::parse_hca(data).or_else(|| Self::parse_adx(data))
    }
}

#[inline]
fn round3(v: f64) -> f64 {
    (v * 1000.0).round() / 1000.0
}

#[inline]
fn round6(v: f64) -> f64 {
    (v * 1_000_000.0).round() / 1_000_000.0
}

#[derive(Debug, Clone, Serialize)]
pub struct DumpedCue {
    pub cue_name: String,
    pub cue_id: i32,
    pub cue_index: usize,
    pub duration_sec: Option<f64>,
    pub sample_rate: Option<u32>,
    pub channels: Option<u8>,
    pub total_samples: Option<u64>,
    pub loop_enabled: bool,
    pub loop_start_samples: Option<u64>,
    pub loop_end_samples: Option<u64>,
    pub loop_start_ms: Option<f64>,
    pub loop_end_ms: Option<f64>,
    pub loop_start: Option<f64>,
    pub loop_end: Option<f64>,
    pub codec: Option<String>,
}

#[derive(Debug, Clone)]
pub struct AcbDumpInfo {
    pub cue_sheet_name: String,
    pub cues: Vec<DumpedCue>,
}

#[derive(Debug, Clone, Default)]
pub struct AcbRuntimeInfo {
    pub cue_sheet_name: String,
    pub cue_categories_by_name: HashMap<String, Vec<i32>>,
    pub cue_categories_by_id: HashMap<i32, Vec<i32>>,
}

const CATEGORY_COLUMNS: [&str; 17] = [
    "Category0",
    "Category1",
    "Category2",
    "Category3",
    "Category4",
    "Category5",
    "Category6",
    "Category7",
    "Category8",
    "Category9",
    "Category10",
    "Category11",
    "Category12",
    "Category13",
    "Category14",
    "Category15",
    "Category",
];

fn read_row_categories(table: &UtfTable<'_>, row: usize, out: &mut Vec<i32>) {
    for col in CATEGORY_COLUMNS {
        if let Some(val) = table.get_i32(row, col) {
            if val >= 0 && val < 0xFFFF && !out.contains(&val) {
                out.push(val);
            }
        }
    }
}

fn collect_categories_for_ref(
    tables: &AcbTables<'_>,
    ref_type: u8,
    ref_index: usize,
    visited: &mut HashSet<(u8, usize)>,
    out_cats: &mut Vec<i32>,
) {
    if !visited.insert((ref_type, ref_index)) {
        return;
    }

    match ref_type {
        // 2 = Synth
        2 => {
            if let Some(synth) = &tables.synth {
                if ref_index < synth.num_rows {
                    read_row_categories(synth, ref_index, out_cats);
                    if let Some(items) = synth.get_bytes(ref_index, "ReferenceItems") {
                        for chunk in items.chunks_exact(4) {
                            let sub_type = u16::from_be_bytes([chunk[0], chunk[1]]) as u8;
                            let sub_idx = u16::from_be_bytes([chunk[2], chunk[3]]) as usize;
                            collect_categories_for_ref(tables, sub_type, sub_idx, visited, out_cats);
                        }
                    }
                }
            }
        }
        // 3 = Sequence
        3 => {
            if let Some(seq) = &tables.sequence {
                if ref_index < seq.num_rows {
                    read_row_categories(seq, ref_index, out_cats);
                    if let Some(track_bytes) = seq.get_bytes(ref_index, "TrackIndex") {
                        for track_idx in read_u16_be_list(track_bytes) {
                            collect_categories_for_track(tables, track_idx, visited, out_cats);
                        }
                    }
                }
            }
        }
        // 8 = BlockSequence
        8 => {
            if let Some(bseq) = &tables.block_sequence {
                if let Some(block_bytes) = bseq.get_bytes(ref_index, "BlockIndex") {
                    for block_idx in read_u16_be_list(block_bytes) {
                        if let Some(blk) = &tables.block {
                            if let Some(track_bytes) = blk.get_bytes(block_idx, "TrackIndex") {
                                for track_idx in read_u16_be_list(track_bytes) {
                                    collect_categories_for_track(
                                        tables, track_idx, visited, out_cats,
                                    );
                                }
                            }
                        }
                    }
                }
            }
        }
        _ => {}
    }
}

fn collect_categories_for_track(
    tables: &AcbTables<'_>,
    track_idx: usize,
    visited: &mut HashSet<(u8, usize)>,
    out_cats: &mut Vec<i32>,
) {
    let Some(track) = &tables.track else {
        return;
    };
    let Some(ev_idx) = track.get_u32(track_idx, "EventIndex") else {
        return;
    };
    let Some(te) = &tables.track_event else {
        return;
    };
    let Some(cmd) = te.get_bytes(ev_idx as usize, "Command") else {
        return;
    };

    let mut pos = 0usize;
    while pos + 3 <= cmd.len() {
        let opcode = u16::from_be_bytes([cmd[pos], cmd[pos + 1]]);
        let size = cmd[pos + 2] as usize;
        pos += 3;
        if pos + size > cmd.len() {
            break;
        }
        let payload = &cmd[pos..pos + size];
        pos += size;

        if matches!(opcode, 2000 | 2001) && payload.len() >= 4 {
            let sub_type = u16::from_be_bytes([payload[0], payload[1]]) as u8;
            let sub_idx = u16::from_be_bytes([payload[2], payload[3]]) as usize;
            collect_categories_for_ref(tables, sub_type, sub_idx, visited, out_cats);
        }
    }
}

/// Extracts the cue sheet name and baked category IDs per cue from an ACB buffer.
pub fn extract_acb_runtime_info(acb_bytes: &[u8]) -> Option<AcbRuntimeInfo> {
    let root = UtfTable::parse(acb_bytes).ok()?;
    if root.num_rows == 0 {
        return None;
    }

    let cue_sheet_name = root.get_str(0, "Name").unwrap_or("").to_owned();
    let tables = AcbTables {
        cue_name: parse_subtable(&root, "CueNameTable"),
        cue: parse_subtable(&root, "CueTable"),
        sequence: parse_subtable(&root, "SequenceTable"),
        track: parse_subtable(&root, "TrackTable"),
        track_event: parse_subtable(&root, "TrackEventTable"),
        synth: parse_subtable(&root, "SynthTable"),
        waveform: parse_subtable(&root, "WaveformTable"),
        waveform_ext: parse_subtable(&root, "WaveformExtensionDataTable"),
        block_sequence: parse_subtable(&root, "BlockSequenceTable"),
        block: parse_subtable(&root, "BlockTable"),
    };

    let mut names_by_cue_index: HashMap<usize, String> = HashMap::new();
    if let Some(cn) = &tables.cue_name {
        for r in 0..cn.num_rows {
            if let (Some(name), Some(idx)) = (cn.get_str(r, "CueName"), cn.get_u32(r, "CueIndex"))
            {
                names_by_cue_index
                    .entry(idx as usize)
                    .or_insert_with(|| name.to_owned());
            }
        }
    }

    let mut cue_categories_by_name: HashMap<String, Vec<i32>> = HashMap::new();
    let mut cue_categories_by_id: HashMap<i32, Vec<i32>> = HashMap::new();

    if let Some(cue_table) = &tables.cue {
        for cue_idx in 0..cue_table.num_rows {
            let mut cats = Vec::new();
            read_row_categories(cue_table, cue_idx, &mut cats);

            let ref_type = cue_table.get_u32(cue_idx, "ReferenceType").unwrap_or(0) as u8;
            let ref_index = cue_table.get_u32(cue_idx, "ReferenceIndex").unwrap_or(0) as usize;
            let mut visited = HashSet::new();
            collect_categories_for_ref(&tables, ref_type, ref_index, &mut visited, &mut cats);

            if !cats.is_empty() {
                let cue_id = cue_table.get_i32(cue_idx, "CueId").unwrap_or(cue_idx as i32);
                cue_categories_by_id.insert(cue_id, cats.clone());
                if let Some(name) = names_by_cue_index.get(&cue_idx) {
                    cue_categories_by_name.insert(name.clone(), cats);
                }
            }
        }
    }

    Some(AcbRuntimeInfo {
        cue_sheet_name,
        cue_categories_by_name,
        cue_categories_by_id,
    })
}

struct AcbTables<'a> {
    cue_name: Option<UtfTable<'a>>,
    cue: Option<UtfTable<'a>>,
    sequence: Option<UtfTable<'a>>,
    track: Option<UtfTable<'a>>,
    track_event: Option<UtfTable<'a>>,
    synth: Option<UtfTable<'a>>,
    waveform: Option<UtfTable<'a>>,
    waveform_ext: Option<UtfTable<'a>>,
    block_sequence: Option<UtfTable<'a>>,
    block: Option<UtfTable<'a>>,
}

fn parse_subtable<'a>(root: &UtfTable<'a>, col: &str) -> Option<UtfTable<'a>> {
    let bytes = root.get_bytes(0, col)?;
    if bytes.is_empty() {
        return None;
    }
    UtfTable::parse(bytes).ok()
}

fn read_u16_be_list(bytes: &[u8]) -> Vec<usize> {
    bytes
        .chunks_exact(2)
        .map(|c| u16::from_be_bytes([c[0], c[1]]) as usize)
        .collect()
}

fn collect_waveforms_for_ref(
    tables: &AcbTables<'_>,
    ref_type: u8,
    ref_index: usize,
    visited: &mut HashSet<(u8, usize)>,
    out_waveforms: &mut Vec<usize>,
) {
    if !visited.insert((ref_type, ref_index)) {
        return;
    }

    match ref_type {
        // 1 = Waveform
        1 => {
            if let Some(wf) = &tables.waveform {
                if ref_index < wf.num_rows {
                    out_waveforms.push(ref_index);
                }
            }
        }
        // 2 = Synth
        2 => {
            if let Some(synth) = &tables.synth {
                if let Some(items) = synth.get_bytes(ref_index, "ReferenceItems") {
                    for chunk in items.chunks_exact(4) {
                        let sub_type = u16::from_be_bytes([chunk[0], chunk[1]]) as u8;
                        let sub_idx = u16::from_be_bytes([chunk[2], chunk[3]]) as usize;
                        collect_waveforms_for_ref(tables, sub_type, sub_idx, visited, out_waveforms);
                    }
                }
            }
        }
        // 3 = Sequence
        3 => {
            if let Some(seq) = &tables.sequence {
                if let Some(track_bytes) = seq.get_bytes(ref_index, "TrackIndex") {
                    for track_idx in read_u16_be_list(track_bytes) {
                        collect_waveforms_for_track(tables, track_idx, visited, out_waveforms);
                    }
                }
            }
        }
        // 8 = BlockSequence
        8 => {
            if let Some(bseq) = &tables.block_sequence {
                if let Some(block_bytes) = bseq.get_bytes(ref_index, "BlockIndex") {
                    for block_idx in read_u16_be_list(block_bytes) {
                        if let Some(blk) = &tables.block {
                            if let Some(track_bytes) = blk.get_bytes(block_idx, "TrackIndex") {
                                for track_idx in read_u16_be_list(track_bytes) {
                                    collect_waveforms_for_track(
                                        tables,
                                        track_idx,
                                        visited,
                                        out_waveforms,
                                    );
                                }
                            }
                        }
                    }
                }
            }
        }
        _ => {}
    }
}

fn collect_waveforms_for_track(
    tables: &AcbTables<'_>,
    track_idx: usize,
    visited: &mut HashSet<(u8, usize)>,
    out_waveforms: &mut Vec<usize>,
) {
    let Some(track) = &tables.track else {
        return;
    };
    let Some(ev_idx) = track.get_u32(track_idx, "EventIndex") else {
        return;
    };
    let Some(te) = &tables.track_event else {
        return;
    };
    let Some(cmd) = te.get_bytes(ev_idx as usize, "Command") else {
        return;
    };

    // Parse TLV command stream used in CRI Atom TrackEventTable:
    // Each command is: opcode: u16 BE, size: u8, payload: [u8; size].
    // Opcode 2000 (0x07D0) / 2001 (0x07D1) = Play note with (ref_type: u16 BE, ref_index: u16 BE).
    let mut pos = 0usize;
    while pos + 3 <= cmd.len() {
        let opcode = u16::from_be_bytes([cmd[pos], cmd[pos + 1]]);
        let size = cmd[pos + 2] as usize;
        pos += 3;
        if pos + size > cmd.len() {
            break;
        }
        let payload = &cmd[pos..pos + size];
        pos += size;

        if matches!(opcode, 2000 | 2001) && payload.len() >= 4 {
            let sub_type = u16::from_be_bytes([payload[0], payload[1]]) as u8;
            let sub_idx = u16::from_be_bytes([payload[2], payload[3]]) as usize;
            collect_waveforms_for_ref(tables, sub_type, sub_idx, visited, out_waveforms);
        }
    }
}

enum ExternalAwbSource<'a> {
    None,
    Slice(&'a [u8], Afs2Archive, HashMap<u32, Option<AudioStreamInfo>>),
    File(File, Afs2FileIndex, HashMap<u32, Option<AudioStreamInfo>>),
}

impl<'a> ExternalAwbSource<'a> {
    fn from_bytes(awb_bytes: Option<&'a [u8]>) -> Self {
        match awb_bytes.filter(|b| b.len() >= 16).and_then(|b| Some((b, Afs2Archive::parse(b).ok()?))) {
            Some((raw, idx)) => Self::Slice(raw, idx, HashMap::new()),
            None => Self::None,
        }
    }

    fn from_path(awb_path: Option<&Path>) -> Self {
        let Some(p) = awb_path else {
            return Self::None;
        };
        let Ok(mut file) = File::open(p) else {
            return Self::None;
        };
        match Afs2FileIndex::parse_reader(&mut file) {
            Ok(idx) => Self::File(file, idx, HashMap::new()),
            Err(_) => Self::None,
        }
    }

    fn ordered_len(&self) -> Option<usize> {
        match self {
            Self::None => None,
            Self::Slice(_, idx, _) => Some(idx.ordered_ids.len()),
            Self::File(_, idx, _) => Some(idx.ordered_ids.len()),
        }
    }

    fn id_at(&self, index: usize) -> Option<u32> {
        match self {
            Self::None => None,
            Self::Slice(_, idx, _) => idx.ordered_ids.get(index).copied(),
            Self::File(_, idx, _) => idx.ordered_ids.get(index).copied(),
        }
    }

    fn parse_stream_info(&mut self, id: u32) -> Option<AudioStreamInfo> {
        match self {
            Self::None => None,
            Self::Slice(raw, idx, cache) => {
                if let Some(cached) = cache.get(&id) {
                    return cached.clone();
                }
                let parsed = idx.get(raw, id).and_then(AudioStreamInfo::parse_any);
                cache.insert(id, parsed.clone());
                parsed
            }
            Self::File(file, idx, cache) => {
                if let Some(cached) = cache.get(&id) {
                    return cached.clone();
                }
                let parsed = idx
                    .read_subfile_prefix(file, id, AWB_HEADER_PREFIX_BYTES)
                    .and_then(|prefix| AudioStreamInfo::parse_any(&prefix));
                cache.insert(id, parsed.clone());
                parsed
            }
        }
    }
}

pub fn parse_acb_cues(acb_bytes: &[u8], awb_bytes: Option<&[u8]>) -> Result<AcbDumpInfo, String> {
    parse_acb_cues_with_source(acb_bytes, ExternalAwbSource::from_bytes(awb_bytes))
}

/// Parses cues from an in-memory ACB buffer while reading only small header prefixes
/// from an external `.awb` file via seek-based I/O.
pub fn parse_acb_cues_with_awb_path(
    acb_bytes: &[u8],
    awb_path: Option<&Path>,
) -> Result<AcbDumpInfo, String> {
    parse_acb_cues_with_source(acb_bytes, ExternalAwbSource::from_path(awb_path))
}

fn parse_acb_cues_with_source(
    acb_bytes: &[u8],
    mut external_awb: ExternalAwbSource<'_>,
) -> Result<AcbDumpInfo, String> {
    let root = UtfTable::parse(acb_bytes)?;
    if root.num_rows == 0 {
        return Err("empty ACB root table".to_owned());
    }

    let cue_sheet_name = root.get_str(0, "Name").unwrap_or("").to_owned();

    let tables = AcbTables {
        cue_name: parse_subtable(&root, "CueNameTable"),
        cue: parse_subtable(&root, "CueTable"),
        sequence: parse_subtable(&root, "SequenceTable"),
        track: parse_subtable(&root, "TrackTable"),
        track_event: parse_subtable(&root, "TrackEventTable"),
        synth: parse_subtable(&root, "SynthTable"),
        waveform: parse_subtable(&root, "WaveformTable"),
        waveform_ext: parse_subtable(&root, "WaveformExtensionDataTable"),
        block_sequence: parse_subtable(&root, "BlockSequenceTable"),
        block: parse_subtable(&root, "BlockTable"),
    };

    let embedded_awb_bytes = root.get_bytes(0, "AwbFile");
    let embedded_awb = embedded_awb_bytes
        .filter(|b| b.len() >= 16)
        .and_then(|b| Afs2Archive::parse(b).ok());

    // Map CueIndex -> CueName
    let mut names_by_cue_index: HashMap<usize, String> = HashMap::new();
    if let Some(cn) = &tables.cue_name {
        for r in 0..cn.num_rows {
            if let (Some(name), Some(idx)) = (cn.get_str(r, "CueName"), cn.get_u32(r, "CueIndex"))
            {
                names_by_cue_index
                    .entry(idx as usize)
                    .or_insert_with(|| name.to_owned());
            }
        }
    }

    let Some(cue_table) = &tables.cue else {
        return Ok(AcbDumpInfo {
            cue_sheet_name,
            cues: Vec::new(),
        });
    };

    let mut cues = Vec::with_capacity(cue_table.num_rows);

    for cue_idx in 0..cue_table.num_rows {
        let cue_id = cue_table.get_i32(cue_idx, "CueId").unwrap_or(cue_idx as i32);
        let cue_name = names_by_cue_index
            .get(&cue_idx)
            .cloned()
            .unwrap_or_else(|| format!("cue_{cue_id}"));

        let cue_length_ms = cue_table.get_u32(cue_idx, "Length");
        let ref_type = cue_table.get_u32(cue_idx, "ReferenceType").unwrap_or(0) as u8;
        let ref_index = cue_table.get_u32(cue_idx, "ReferenceIndex").unwrap_or(0) as usize;

        let mut wf_indices = Vec::new();
        let mut visited = HashSet::new();
        collect_waveforms_for_ref(&tables, ref_type, ref_index, &mut visited, &mut wf_indices);

        // Fallback if graph traversal yielded nothing
        if wf_indices.is_empty() {
            if let Some(wf) = &tables.waveform {
                if cue_idx < wf.num_rows && wf.num_rows == cue_table.num_rows {
                    wf_indices.push(cue_idx);
                }
            }
        }

        let mut best_stream_info: Option<AudioStreamInfo> = None;
        let mut wf_sample_rate: Option<u32> = None;
        let mut wf_channels: Option<u8> = None;
        let mut wf_num_samples: Option<u64> = None;
        let mut wf_loop_flag = false;
        let mut wf_loop_start: Option<u64> = None;
        let mut wf_loop_end: Option<u64> = None;

        if let Some(wf) = &tables.waveform {
            for &wf_idx in &wf_indices {
                let sr = wf.get_u32(wf_idx, "SamplingRate").filter(|&v| v > 0);
                let ch = wf.get_u32(wf_idx, "NumChannels").map(|v| v as u8).filter(|&v| v > 0);
                let ns = wf.get_u32(wf_idx, "NumSamples").map(|v| v as u64).filter(|&v| v > 0);
                let lf = wf.get_u32(wf_idx, "LoopFlag").unwrap_or(0) != 0;

                wf_sample_rate = wf_sample_rate.or(sr);
                wf_channels = wf_channels.or(ch);
                wf_num_samples = wf_num_samples.or(ns);
                wf_loop_flag |= lf;

                if let Some(ext_table) = &tables.waveform_ext {
                    if let Some(ext_idx) = wf.get_u32(wf_idx, "ExtensionData") {
                        let ext_row = ext_idx as usize;
                        if ext_row < ext_table.num_rows {
                            if let (Some(ls), Some(le)) = (
                                ext_table.get_u32(ext_row, "LoopStart"),
                                ext_table.get_u32(ext_row, "LoopEnd"),
                            ) {
                                if le > ls {
                                    wf_loop_start = wf_loop_start.or(Some(ls as u64));
                                    wf_loop_end = wf_loop_end.or(Some(le as u64));
                                }
                            }
                        }
                    }
                }

                let streaming = wf.get_u32(wf_idx, "Streaming").unwrap_or(0);
                let stream_awb_id = wf
                    .get_u32(wf_idx, "StreamAwbId")
                    .or_else(|| wf.get_u32(wf_idx, "Id"));
                let mem_awb_id = wf
                    .get_u32(wf_idx, "MemoryAwbId")
                    .or_else(|| wf.get_u32(wf_idx, "Id"));

                if streaming != 0 {
                    if let Some(id) = stream_awb_id {
                        if let Some(info) = external_awb.parse_stream_info(id) {
                            best_stream_info = Some(info);
                            break;
                        }
                    }
                }

                if let (Some(awb), Some(raw), Some(id)) =
                    (&embedded_awb, embedded_awb_bytes, mem_awb_id)
                {
                    if let Some(sub) = awb.get(raw, id) {
                        if let Some(info) = AudioStreamInfo::parse_any(sub) {
                            best_stream_info = Some(info);
                            break;
                        }
                    }
                }

                if let Some(id) = stream_awb_id {
                    if let Some(info) = external_awb.parse_stream_info(id) {
                        best_stream_info = Some(info);
                        break;
                    }
                }
            }
        }

        // Last-resort 1:1 cue -> external AWB correspondence when unambiguous
        if best_stream_info.is_none() && external_awb.ordered_len() == Some(cue_table.num_rows) {
            if let Some(sub_id) = external_awb.id_at(cue_idx) {
                best_stream_info = external_awb.parse_stream_info(sub_id);
            }
        }

        let (
            duration_sec,
            sample_rate,
            channels,
            total_samples,
            loop_enabled,
            loop_start_samples,
            loop_end_samples,
            loop_start_ms,
            loop_end_ms,
            loop_start,
            loop_end,
            codec,
        ) = if let Some(info) = best_stream_info {
            (
                Some(info.duration_sec),
                Some(info.sample_rate),
                Some(info.channels),
                Some(info.total_samples),
                info.loop_enabled || wf_loop_flag,
                info.loop_start_samples,
                info.loop_end_samples,
                info.loop_start_ms,
                info.loop_end_ms,
                info.loop_start_sec,
                info.loop_end_sec,
                Some(info.codec),
            )
        } else {
            let dur = match (wf_num_samples, wf_sample_rate) {
                (Some(ns), Some(sr)) if sr > 0 => Some(round6(ns as f64 / sr as f64)),
                _ => cue_length_ms.map(|ms| round6(ms as f64 / 1000.0)),
            };
            let (ls_ms, le_ms, ls_sec, le_sec) = match (wf_loop_start, wf_loop_end, wf_sample_rate)
            {
                (Some(ls), Some(le), Some(sr)) if sr > 0 && le > ls => {
                    let s = ls as f64 / sr as f64;
                    let e = le as f64 / sr as f64;
                    (
                        Some(round3(s * 1000.0)),
                        Some(round3(e * 1000.0)),
                        Some(round6(s)),
                        Some(round6(e)),
                    )
                }
                _ => (None, None, None, None),
            };
            (
                dur,
                wf_sample_rate,
                wf_channels,
                wf_num_samples,
                wf_loop_flag || (wf_loop_start.is_some() && wf_loop_end.is_some()),
                wf_loop_start,
                wf_loop_end,
                ls_ms,
                le_ms,
                ls_sec,
                le_sec,
                None,
            )
        };

        cues.push(DumpedCue {
            cue_name,
            cue_id,
            cue_index: cue_idx,
            duration_sec,
            sample_rate,
            channels,
            total_samples,
            loop_enabled,
            loop_start_samples,
            loop_end_samples,
            loop_start_ms,
            loop_end_ms,
            loop_start,
            loop_end,
            codec,
        });
    }

    Ok(AcbDumpInfo {
        cue_sheet_name,
        cues,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_synthetic_utf_table() {
        // 1 constant string column "Name", 1 per-row u32 column "Id"
        // For test simplicity, manually construct strings pool cleanly:
        let mut strings = b"Root\0Name\0Id\0snd_bgm_test\0".to_vec();
        let mut col_defs = Vec::new();
        // Col 0: Constant String ("Name" at off 5) -> value "snd_bgm_test" at off 13
        col_defs.push(0x3A); // 0x20 | 0x10 | 0x0A
        col_defs.extend_from_slice(&5u32.to_be_bytes());
        col_defs.extend_from_slice(&13u32.to_be_bytes());
        // Col 1: PerRow U32 ("Id" at off 10)
        col_defs.push(0x54); // 0x40 | 0x10 | 0x04
        col_defs.extend_from_slice(&10u32.to_be_bytes());

        let mut rows = Vec::new();
        rows.extend_from_slice(&42u32.to_be_bytes());
        rows.extend_from_slice(&99u32.to_be_bytes());

        let rows_offset = 0x18 + col_defs.len();
        let strings_offset = rows_offset + rows.len();
        let data_offset = strings_offset + strings.len();
        let mut out = Vec::new();
        out.extend_from_slice(b"@UTF");
        out.extend_from_slice(&(data_offset as u32).to_be_bytes());
        out.push(1);
        out.push(1);
        out.extend_from_slice(&(rows_offset as u16).to_be_bytes());
        out.extend_from_slice(&(strings_offset as u32).to_be_bytes());
        out.extend_from_slice(&(data_offset as u32).to_be_bytes());
        out.extend_from_slice(&0u32.to_be_bytes()); // "Root"
        out.extend_from_slice(&2u16.to_be_bytes()); // 2 cols
        out.extend_from_slice(&4u16.to_be_bytes()); // row_stride
        out.extend_from_slice(&2u32.to_be_bytes()); // 2 rows
        out.extend_from_slice(&col_defs);
        out.extend_from_slice(&rows);
        out.append(&mut strings);

        let table = UtfTable::parse(&out).unwrap();
        assert_eq!(table.table_name, "Root");
        assert_eq!(table.num_rows, 2);
        assert_eq!(table.get_str(0, "Name"), Some("snd_bgm_test"));
        assert_eq!(table.get_u32(0, "Id"), Some(42));
        assert_eq!(table.get_u32(1, "Id"), Some(99));
        assert_eq!(extract_acb_name(&out).as_deref(), Some("snd_bgm_test"));
    }

    fn build_synthetic_hca(
        sample_rate: u32,
        channels: u8,
        frames: u32,
        delay: u16,
        padding: u16,
        loop_bounds: Option<(u32, u32)>,
        mask_tags: bool,
    ) -> Vec<u8> {
        let mut buf = Vec::new();
        let mask = if mask_tags { 0x80u8 } else { 0x00u8 };
        let push_tag = |b: &mut Vec<u8>, tag: &[u8; 4]| {
            for &ch in tag {
                b.push(ch | mask);
            }
        };

        let header_size: u16 = if loop_bounds.is_some() { 8 + 16 + 16 + 16 } else { 8 + 16 + 16 };
        push_tag(&mut buf, b"HCA\0");
        buf.extend_from_slice(&0x0200u16.to_be_bytes());
        buf.extend_from_slice(&header_size.to_be_bytes());

        // fmt\0 (16 bytes)
        push_tag(&mut buf, b"fmt\0");
        buf.push(channels);
        buf.push(((sample_rate >> 16) & 0xFF) as u8);
        buf.push(((sample_rate >> 8) & 0xFF) as u8);
        buf.push((sample_rate & 0xFF) as u8);
        buf.extend_from_slice(&frames.to_be_bytes());
        buf.extend_from_slice(&delay.to_be_bytes());
        buf.extend_from_slice(&padding.to_be_bytes());

        // comp (16 bytes: 4-byte tag + 12-byte payload)
        push_tag(&mut buf, b"comp");
        buf.extend_from_slice(&[0u8; 12]);

        // loop (16 bytes)
        if let Some((ls, le)) = loop_bounds {
            push_tag(&mut buf, b"loop");
            buf.extend_from_slice(&ls.to_be_bytes());
            buf.extend_from_slice(&le.to_be_bytes());
            buf.extend_from_slice(&0u16.to_be_bytes());
            buf.extend_from_slice(&0u16.to_be_bytes());
        }

        buf
    }

    #[test]
    fn parse_hca_plain_and_masked_with_loop() {
        // 48000 Hz, 100 frames, delay=128, pad=0 => total_samples = 102400 - 128 = 102272
        // loop frames 10..90 => start = 10240 - 128 = 10112, end = 91 * 1024 - 128 = 93056
        let hca = build_synthetic_hca(48_000, 2, 100, 128, 0, Some((10, 90)), true);
        let info = AudioStreamInfo::parse_hca(&hca).unwrap();
        assert_eq!(info.sample_rate, 48_000);
        assert_eq!(info.channels, 2);
        assert_eq!(info.total_samples, 102_272);
        assert!(info.loop_enabled);
        assert_eq!(info.loop_start_samples, Some(10_112));
        assert_eq!(info.loop_end_samples, Some(93_056));
    }

    #[test]
    fn parse_real_umamusume_hca_v3_header() {
        // Exact 64-byte HCA v3.00 header extracted from snd_bgm_title_02_landscape.awb
        let hca: [u8; 64] = [
            0xC8, 0xC3, 0xC1, 0x00, 0x03, 0x00, 0x02, 0x00,
            0xE6, 0xED, 0xF4, 0x00, 0x02, 0x00, 0xBB, 0x80,
            0x00, 0x00, 0x13, 0xC7, 0x02, 0x9E, 0x00, 0xE2,
            0xE3, 0xEF, 0xED, 0xF0, 0x02, 0x00, 0x00, 0x0F,
            0x01, 0x00, 0x80, 0x40, 0x40, 0x00, 0x00, 0x00,
            0xEC, 0xEF, 0xEF, 0xF0, 0x00, 0x00, 0x02, 0x03,
            0x00, 0x00, 0x13, 0xC6, 0x00, 0x80, 0x01, 0xE6,
            0xE3, 0xE9, 0xF0, 0xE8, 0x00, 0x38, 0xF0, 0xE1,
        ];
        let info = AudioStreamInfo::parse_hca(&hca).unwrap();
        assert_eq!(info.codec, "HCA");
        assert_eq!(info.sample_rate, 48_000);
        assert_eq!(info.channels, 2);
        assert_eq!(info.total_samples, 5_183_616);
        assert!(info.loop_enabled);
        assert_eq!(info.loop_start_samples, Some(526_818));
        assert_eq!(info.loop_end_samples, Some(5_183_356));
    }

    fn build_synthetic_single_subfile_awb(subfile_id: u16, payload: &[u8]) -> Vec<u8> {
        let mut awb = Vec::new();
        awb.extend_from_slice(b"AFS2");
        awb.push(2); // version 2
        awb.push(4); // offset_size
        awb.push(2); // id_size
        awb.push(0); // reserved
        awb.extend_from_slice(&1u32.to_le_bytes()); // entry_count
        awb.extend_from_slice(&32u16.to_le_bytes()); // alignment (u16)
        awb.extend_from_slice(&0x99FBu16.to_le_bytes()); // AFS2 v2 encryption subkey
        awb.extend_from_slice(&subfile_id.to_le_bytes());
        let start_off = 26u32;
        let end_off = 32u32 + payload.len() as u32;
        awb.extend_from_slice(&start_off.to_le_bytes());
        awb.extend_from_slice(&end_off.to_le_bytes());
        awb.resize(32, 0);
        awb.extend_from_slice(payload);
        awb
    }

    fn build_synthetic_acb_for_awb_subfile(subfile_id: u16) -> Vec<u8> {
        let cue_name_utf = {
            let mut strings = b"CueName\0CueIndex\0bgm_main\0".to_vec();
            let mut cols = Vec::new();
            cols.push(0x5A);
            cols.extend_from_slice(&0u32.to_be_bytes());
            cols.push(0x52);
            cols.extend_from_slice(&8u32.to_be_bytes());
            let mut rows = Vec::new();
            rows.extend_from_slice(&17u32.to_be_bytes());
            rows.extend_from_slice(&0u16.to_be_bytes());
            let rows_off = 0x18 + cols.len();
            let str_off = rows_off + rows.len();
            let data_off = str_off + strings.len();
            let mut t = Vec::new();
            t.extend_from_slice(b"@UTF");
            t.extend_from_slice(&(data_off as u32).to_be_bytes());
            t.extend_from_slice(&[1, 1]);
            t.extend_from_slice(&(rows_off as u16).to_be_bytes());
            t.extend_from_slice(&(str_off as u32).to_be_bytes());
            t.extend_from_slice(&(data_off as u32).to_be_bytes());
            t.extend_from_slice(&0u32.to_be_bytes());
            t.extend_from_slice(&2u16.to_be_bytes());
            t.extend_from_slice(&6u16.to_be_bytes());
            t.extend_from_slice(&1u32.to_be_bytes());
            t.extend_from_slice(&cols);
            t.extend_from_slice(&rows);
            t.append(&mut strings);
            t
        };

        let cue_utf = {
            let mut strings = b"CueId\0ReferenceType\0ReferenceIndex\0".to_vec();
            let mut cols = Vec::new();
            cols.push(0x54);
            cols.extend_from_slice(&0u32.to_be_bytes());
            cols.push(0x50);
            cols.extend_from_slice(&6u32.to_be_bytes());
            cols.push(0x52);
            cols.extend_from_slice(&20u32.to_be_bytes());
            let mut rows = Vec::new();
            rows.extend_from_slice(&100u32.to_be_bytes());
            rows.push(1);
            rows.extend_from_slice(&0u16.to_be_bytes());
            let rows_off = 0x18 + cols.len();
            let str_off = rows_off + rows.len();
            let data_off = str_off + strings.len();
            let mut t = Vec::new();
            t.extend_from_slice(b"@UTF");
            t.extend_from_slice(&(data_off as u32).to_be_bytes());
            t.extend_from_slice(&[1, 1]);
            t.extend_from_slice(&(rows_off as u16).to_be_bytes());
            t.extend_from_slice(&(str_off as u32).to_be_bytes());
            t.extend_from_slice(&(data_off as u32).to_be_bytes());
            t.extend_from_slice(&0u32.to_be_bytes());
            t.extend_from_slice(&3u16.to_be_bytes());
            t.extend_from_slice(&7u16.to_be_bytes());
            t.extend_from_slice(&1u32.to_be_bytes());
            t.extend_from_slice(&cols);
            t.extend_from_slice(&rows);
            t.append(&mut strings);
            t
        };

        let wf_utf = {
            let mut strings = b"StreamAwbId\0Streaming\0LoopFlag\0".to_vec();
            let mut cols = Vec::new();
            cols.push(0x52);
            cols.extend_from_slice(&0u32.to_be_bytes());
            cols.push(0x50);
            cols.extend_from_slice(&12u32.to_be_bytes());
            cols.push(0x50);
            cols.extend_from_slice(&22u32.to_be_bytes());
            let mut rows = Vec::new();
            rows.extend_from_slice(&subfile_id.to_be_bytes());
            rows.push(1);
            rows.push(1);
            let rows_off = 0x18 + cols.len();
            let str_off = rows_off + rows.len();
            let data_off = str_off + strings.len();
            let mut t = Vec::new();
            t.extend_from_slice(b"@UTF");
            t.extend_from_slice(&(data_off as u32).to_be_bytes());
            t.extend_from_slice(&[1, 1]);
            t.extend_from_slice(&(rows_off as u16).to_be_bytes());
            t.extend_from_slice(&(str_off as u32).to_be_bytes());
            t.extend_from_slice(&(data_off as u32).to_be_bytes());
            t.extend_from_slice(&0u32.to_be_bytes());
            t.extend_from_slice(&3u16.to_be_bytes());
            t.extend_from_slice(&4u16.to_be_bytes());
            t.extend_from_slice(&1u32.to_be_bytes());
            t.extend_from_slice(&cols);
            t.extend_from_slice(&rows);
            t.append(&mut strings);
            t
        };

        let mut strings = b"Name\0CueNameTable\0CueTable\0WaveformTable\0snd_bgm_test\0".to_vec();
        let mut data_blob = Vec::new();
        let cn_off = 0u32;
        let cn_len = cue_name_utf.len() as u32;
        data_blob.extend_from_slice(&cue_name_utf);
        let cue_off = data_blob.len() as u32;
        let cue_len = cue_utf.len() as u32;
        data_blob.extend_from_slice(&cue_utf);
        let wf_off = data_blob.len() as u32;
        let wf_len = wf_utf.len() as u32;
        data_blob.extend_from_slice(&wf_utf);

        let mut cols = Vec::new();
        cols.push(0x3A);
        cols.extend_from_slice(&0u32.to_be_bytes());
        cols.extend_from_slice(&41u32.to_be_bytes());
        cols.push(0x3B);
        cols.extend_from_slice(&5u32.to_be_bytes());
        cols.extend_from_slice(&cn_off.to_be_bytes());
        cols.extend_from_slice(&cn_len.to_be_bytes());
        cols.push(0x3B);
        cols.extend_from_slice(&18u32.to_be_bytes());
        cols.extend_from_slice(&cue_off.to_be_bytes());
        cols.extend_from_slice(&cue_len.to_be_bytes());
        cols.push(0x3B);
        cols.extend_from_slice(&27u32.to_be_bytes());
        cols.extend_from_slice(&wf_off.to_be_bytes());
        cols.extend_from_slice(&wf_len.to_be_bytes());

        let rows_off = 0x18 + cols.len();
        let str_off = rows_off;
        let data_off = str_off + strings.len();
        let total_size = data_off + data_blob.len();

        let mut t = Vec::new();
        t.extend_from_slice(b"@UTF");
        t.extend_from_slice(&(total_size as u32).to_be_bytes());
        t.extend_from_slice(&[1, 1]);
        t.extend_from_slice(&(rows_off as u16).to_be_bytes());
        t.extend_from_slice(&(str_off as u32).to_be_bytes());
        t.extend_from_slice(&(data_off as u32).to_be_bytes());
        t.extend_from_slice(&0u32.to_be_bytes());
        t.extend_from_slice(&4u16.to_be_bytes());
        t.extend_from_slice(&0u16.to_be_bytes());
        t.extend_from_slice(&1u32.to_be_bytes());
        t.extend_from_slice(&cols);
        t.append(&mut strings);
        t.append(&mut data_blob);
        t
    }

    #[test]
    fn parse_afs2_and_acb_cue_resolution() {
        let hca0 = build_synthetic_hca(44_100, 2, 200, 0, 0, Some((20, 180)), false);
        let awb = build_synthetic_single_subfile_awb(7, &hca0);

        let parsed_awb = Afs2Archive::parse(&awb).unwrap();
        let sub = parsed_awb.get(&awb, 7).unwrap();
        assert_eq!(sub, hca0.as_slice());

        let acb = build_synthetic_acb_for_awb_subfile(7);
        let dump = parse_acb_cues(&acb, Some(&awb)).unwrap();
        assert_eq!(dump.cue_sheet_name, "snd_bgm_test");
        assert_eq!(dump.cues.len(), 1);
        let c = &dump.cues[0];
        assert_eq!(c.cue_name, "bgm_main");
        assert_eq!(c.cue_id, 100);
        assert!(c.loop_enabled);
        assert_eq!(c.loop_start_samples, Some(20 * 1024));
        assert_eq!(c.loop_end_samples, Some(181 * 1024));
        assert_eq!(c.codec.as_deref(), Some("HCA"));
    }

    #[test]
    fn test_afs2_parse_reader_and_prefix() {
        let mut hca = build_synthetic_hca(48_000, 2, 300, 128, 0, Some((15, 250)), true);
        // Simulate large trailing audio frame payload after the HCA header
        hca.extend_from_slice(&vec![0xAAu8; 4096]);
        let awb = build_synthetic_single_subfile_awb(7, &hca);

        let mem_idx = Afs2Archive::parse(&awb).unwrap();
        let expected = AudioStreamInfo::parse_hca(mem_idx.get(&awb, 7).unwrap()).unwrap();

        let mut cursor = std::io::Cursor::new(&awb);
        let reader_idx = Afs2FileIndex::parse_reader(&mut cursor).unwrap();
        let prefix = reader_idx.read_subfile_prefix(&mut cursor, 7, 256).unwrap();
        assert_eq!(prefix.len(), 256);

        let actual = AudioStreamInfo::parse_hca(&prefix).unwrap();
        assert_eq!(actual.sample_rate, expected.sample_rate);
        assert_eq!(actual.total_samples, expected.total_samples);
        assert_eq!(actual.loop_start_samples, expected.loop_start_samples);
        assert_eq!(actual.loop_end_samples, expected.loop_end_samples);
    }

    #[test]
    fn test_parse_acb_cues_with_awb_path() {
        let mut hca = build_synthetic_hca(44_100, 2, 200, 0, 0, Some((20, 180)), false);
        hca.extend_from_slice(&vec![0x55u8; 4096]);
        let awb = build_synthetic_single_subfile_awb(7, &hca);
        let acb = build_synthetic_acb_for_awb_subfile(7);

        let tmp_dir = std::env::temp_dir();
        let tmp_awb = tmp_dir.join(format!(
            "hachimi_music_test_{}_{}.awb",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos()
        ));
        std::fs::write(&tmp_awb, &awb).unwrap();

        let from_slice = parse_acb_cues(&acb, Some(&awb)).unwrap();
        let from_file = parse_acb_cues_with_awb_path(&acb, Some(&tmp_awb)).unwrap();
        let _ = std::fs::remove_file(&tmp_awb);

        assert_eq!(from_file.cue_sheet_name, from_slice.cue_sheet_name);
        assert_eq!(from_file.cues.len(), from_slice.cues.len());
        let a = &from_file.cues[0];
        let b = &from_slice.cues[0];
        assert_eq!(a.cue_name, b.cue_name);
        assert_eq!(a.sample_rate, b.sample_rate);
        assert_eq!(a.total_samples, b.total_samples);
        assert_eq!(a.loop_start_samples, b.loop_start_samples);
        assert_eq!(a.loop_end_samples, b.loop_end_samples);
        assert_eq!(a.codec, b.codec);
    }

    #[test]
    fn extract_acb_runtime_info_baked_categories() {
        let cue_name_utf = {
            let mut strings = b"CueName\0CueIndex\0bgm_home\0".to_vec();
            let mut cols = Vec::new();
            cols.push(0x5A);
            cols.extend_from_slice(&0u32.to_be_bytes());
            cols.push(0x52);
            cols.extend_from_slice(&8u32.to_be_bytes());
            let mut rows = Vec::new();
            rows.extend_from_slice(&17u32.to_be_bytes());
            rows.extend_from_slice(&0u16.to_be_bytes());
            let rows_off = 0x18 + cols.len();
            let str_off = rows_off + rows.len();
            let data_off = str_off + strings.len();
            let mut t = Vec::new();
            t.extend_from_slice(b"@UTF");
            t.extend_from_slice(&(data_off as u32).to_be_bytes());
            t.extend_from_slice(&[1, 1]);
            t.extend_from_slice(&(rows_off as u16).to_be_bytes());
            t.extend_from_slice(&(str_off as u32).to_be_bytes());
            t.extend_from_slice(&(data_off as u32).to_be_bytes());
            t.extend_from_slice(&0u32.to_be_bytes());
            t.extend_from_slice(&2u16.to_be_bytes());
            t.extend_from_slice(&6u16.to_be_bytes());
            t.extend_from_slice(&1u32.to_be_bytes());
            t.extend_from_slice(&cols);
            t.extend_from_slice(&rows);
            t.append(&mut strings);
            t
        };

        let cue_utf = {
            let mut strings = b"CueId\0ReferenceType\0ReferenceIndex\0Category0\0Category1\0".to_vec();
            let mut cols = Vec::new();
            cols.push(0x54); // CueId U32
            cols.extend_from_slice(&0u32.to_be_bytes());
            cols.push(0x50); // ReferenceType U8
            cols.extend_from_slice(&6u32.to_be_bytes());
            cols.push(0x52); // ReferenceIndex U16
            cols.extend_from_slice(&20u32.to_be_bytes());
            cols.push(0x52); // Category0 U16
            cols.extend_from_slice(&35u32.to_be_bytes());
            cols.push(0x52); // Category1 U16 (0xFFFF sentinel)
            cols.extend_from_slice(&45u32.to_be_bytes());
            let mut rows = Vec::new();
            rows.extend_from_slice(&500u32.to_be_bytes());
            rows.push(2); // Synth
            rows.extend_from_slice(&0u16.to_be_bytes());
            rows.extend_from_slice(&12u16.to_be_bytes());
            rows.extend_from_slice(&0xFFFFu16.to_be_bytes());
            let rows_off = 0x18 + cols.len();
            let str_off = rows_off + rows.len();
            let data_off = str_off + strings.len();
            let mut t = Vec::new();
            t.extend_from_slice(b"@UTF");
            t.extend_from_slice(&(data_off as u32).to_be_bytes());
            t.extend_from_slice(&[1, 1]);
            t.extend_from_slice(&(rows_off as u16).to_be_bytes());
            t.extend_from_slice(&(str_off as u32).to_be_bytes());
            t.extend_from_slice(&(data_off as u32).to_be_bytes());
            t.extend_from_slice(&0u32.to_be_bytes());
            t.extend_from_slice(&5u16.to_be_bytes());
            t.extend_from_slice(&11u16.to_be_bytes());
            t.extend_from_slice(&1u32.to_be_bytes());
            t.extend_from_slice(&cols);
            t.extend_from_slice(&rows);
            t.append(&mut strings);
            t
        };

        let synth_utf = {
            let mut strings = b"Category0\0ReferenceItems\0".to_vec();
            let mut cols = Vec::new();
            cols.push(0x52); // Category0 U16
            cols.extend_from_slice(&0u32.to_be_bytes());
            cols.push(0x5B); // ReferenceItems Bytes
            cols.extend_from_slice(&10u32.to_be_bytes());
            let mut rows = Vec::new();
            rows.extend_from_slice(&34u16.to_be_bytes());
            rows.extend_from_slice(&0u32.to_be_bytes());
            rows.extend_from_slice(&0u32.to_be_bytes());
            let rows_off = 0x18 + cols.len();
            let str_off = rows_off + rows.len();
            let data_off = str_off + strings.len();
            let mut t = Vec::new();
            t.extend_from_slice(b"@UTF");
            t.extend_from_slice(&(data_off as u32).to_be_bytes());
            t.extend_from_slice(&[1, 1]);
            t.extend_from_slice(&(rows_off as u16).to_be_bytes());
            t.extend_from_slice(&(str_off as u32).to_be_bytes());
            t.extend_from_slice(&(data_off as u32).to_be_bytes());
            t.extend_from_slice(&0u32.to_be_bytes());
            t.extend_from_slice(&2u16.to_be_bytes());
            t.extend_from_slice(&10u16.to_be_bytes());
            t.extend_from_slice(&1u32.to_be_bytes());
            t.extend_from_slice(&cols);
            t.extend_from_slice(&rows);
            t.append(&mut strings);
            t
        };

        let acb = {
            let mut strings = b"Name\0CueNameTable\0CueTable\0SynthTable\0snd_bgm_home\0".to_vec();
            let mut data_blob = Vec::new();
            let cn_off = 0u32;
            let cn_len = cue_name_utf.len() as u32;
            data_blob.extend_from_slice(&cue_name_utf);
            let cue_off = data_blob.len() as u32;
            let cue_len = cue_utf.len() as u32;
            data_blob.extend_from_slice(&cue_utf);
            let synth_off = data_blob.len() as u32;
            let synth_len = synth_utf.len() as u32;
            data_blob.extend_from_slice(&synth_utf);

            let mut cols = Vec::new();
            cols.push(0x3A);
            cols.extend_from_slice(&0u32.to_be_bytes());
            cols.extend_from_slice(&38u32.to_be_bytes()); // "snd_bgm_home"
            cols.push(0x3B);
            cols.extend_from_slice(&5u32.to_be_bytes());
            cols.extend_from_slice(&cn_off.to_be_bytes());
            cols.extend_from_slice(&cn_len.to_be_bytes());
            cols.push(0x3B);
            cols.extend_from_slice(&18u32.to_be_bytes());
            cols.extend_from_slice(&cue_off.to_be_bytes());
            cols.extend_from_slice(&cue_len.to_be_bytes());
            cols.push(0x3B);
            cols.extend_from_slice(&27u32.to_be_bytes());
            cols.extend_from_slice(&synth_off.to_be_bytes());
            cols.extend_from_slice(&synth_len.to_be_bytes());

            let rows_off = 0x18 + cols.len();
            let str_off = rows_off;
            let data_off = str_off + strings.len();
            let total_size = data_off + data_blob.len();

            let mut t = Vec::new();
            t.extend_from_slice(b"@UTF");
            t.extend_from_slice(&(total_size as u32).to_be_bytes());
            t.extend_from_slice(&[1, 1]);
            t.extend_from_slice(&(rows_off as u16).to_be_bytes());
            t.extend_from_slice(&(str_off as u32).to_be_bytes());
            t.extend_from_slice(&(data_off as u32).to_be_bytes());
            t.extend_from_slice(&0u32.to_be_bytes());
            t.extend_from_slice(&4u16.to_be_bytes());
            t.extend_from_slice(&0u16.to_be_bytes());
            t.extend_from_slice(&1u32.to_be_bytes());
            t.extend_from_slice(&cols);
            t.append(&mut strings);
            t.append(&mut data_blob);
            t
        };

        let info = extract_acb_runtime_info(&acb).unwrap();
        assert_eq!(info.cue_sheet_name, "snd_bgm_home");
        assert_eq!(info.cue_categories_by_name.get("bgm_home").unwrap(), &vec![12, 34]);
        assert_eq!(info.cue_categories_by_id.get(&500).unwrap(), &vec![12, 34]);
    }
}
