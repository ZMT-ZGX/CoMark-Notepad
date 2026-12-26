use std::collections::BTreeMap;
use std::io::Read;

use flate2::read::DeflateDecoder;

use crate::convert::ConvertError;

pub const MAX_ARCHIVE_ENTRIES: usize = 5000;
pub const MAX_ENTRY_COMPRESSION_RATIO: u64 = 200;

const EOCD_SIG: u32 = 0x0605_4b50;
const ZIP64_EOCD_SIG: u32 = 0x0606_4b50;
const ZIP64_LOCATOR_SIG: u32 = 0x0706_4b50;
const CD_SIG: u32 = 0x0201_4b50;
const LOC_SIG: u32 = 0x0403_4b50;
const LOC_HDR_LEN: usize = 30;
const CD_HDR_LEN: usize = 46;
const EOCD_MIN_LEN: usize = 22;
const ZIP64_LOCATOR_LEN: usize = 20;
const ZIP64_EOCD_MIN_LEN: usize = 56;
const METHOD_STORED: u16 = 0;
const METHOD_DEFLATE: u16 = 8;

fn read_u16_le(buf: &[u8], off: usize) -> Option<u16> {
    let b = buf.get(off..off + 2)?;
    Some(u16::from_le_bytes([b[0], b[1]]))
}

fn read_u32_le(buf: &[u8], off: usize) -> Option<u32> {
    let b = buf.get(off..off + 4)?;
    Some(u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
}

fn read_u64_le(buf: &[u8], off: usize) -> Option<u64> {
    let b = buf.get(off..off + 8)?;
    Some(u64::from_le_bytes([
        b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7],
    ]))
}

fn parse_zip64_extra(extra: &[u8], uncomp32: u32, comp32: u32, lho32: u32) -> (u64, u64, u64) {
    let mut uncomp = uncomp32 as u64;
    let mut comp = comp32 as u64;
    let mut lho = lho32 as u64;
    let need_uncomp = uncomp32 == u32::MAX;
    let need_comp = comp32 == u32::MAX;
    let need_lho = lho32 == u32::MAX;
    if !need_uncomp && !need_comp && !need_lho {
        return (uncomp, comp, lho);
    }

    let mut pos = 0usize;
    while pos.saturating_add(4) <= extra.len() {
        let Some(tag) = read_u16_le(extra, pos) else {
            break;
        };
        let Some(sz) = read_u16_le(extra, pos + 2).map(|v| v as usize) else {
            break;
        };
        let data_start = pos + 4;
        let data_end = data_start.saturating_add(sz);
        if data_end > extra.len() {
            break;
        }
        if tag == 0x0001 {
            let mut field_pos = data_start;
            if need_uncomp {
                if let Some(v) = read_u64_le(extra, field_pos) {
                    if field_pos + 8 <= data_end {
                        uncomp = v;
                        field_pos += 8;
                    }
                }
            }
            if need_comp {
                if let Some(v) = read_u64_le(extra, field_pos) {
                    if field_pos + 8 <= data_end {
                        comp = v;
                        field_pos += 8;
                    }
                }
            }
            if need_lho {
                if let Some(v) = read_u64_le(extra, field_pos) {
                    if field_pos + 8 <= data_end {
                        lho = v;
                    }
                }
            }
            break;
        }
        pos = data_end;
    }
    (uncomp, comp, lho)
}

struct CdEntry {
    name: String,
    method: u16,
    flags: u16,
    compressed_size: u64,
    uncompressed_size: u64,
    local_header_offset: usize,
    is_dir: bool,
}

fn find_eocd(buf: &[u8]) -> Option<usize> {
    if buf.len() < EOCD_MIN_LEN {
        return None;
    }
    let min_off = buf.len().saturating_sub(EOCD_MIN_LEN + 65_535);
    let mut off = buf.len() - EOCD_MIN_LEN;
    loop {
        if read_u32_le(buf, off) == Some(EOCD_SIG) {
            let comment_len = read_u16_le(buf, off + 20)? as usize;
            if off + EOCD_MIN_LEN + comment_len == buf.len() {
                return Some(off);
            }
        }
        if off == min_off {
            break;
        }
        off -= 1;
    }
    // Fallback: accept last EOCD signature even if trailing bytes exist
    let mut off = buf.len() - EOCD_MIN_LEN;
    loop {
        if read_u32_le(buf, off) == Some(EOCD_SIG) {
            return Some(off);
        }
        if off == min_off {
            break;
        }
        off -= 1;
    }
    None
}

fn parse_central_directory(
    buf: &[u8],
    max_entries: usize,
    label: &str,
) -> Result<Vec<CdEntry>, ConvertError> {
    let eocd_off = find_eocd(buf)
        .ok_or_else(|| ConvertError::InputError(format!("{label}: not a readable ZIP archive")))?;
    let total_entries_16 = read_u16_le(buf, eocd_off + 10)
        .ok_or_else(|| ConvertError::InputError(format!("{label}: corrupt EOCD")))?;
    let cd_size_32 = read_u32_le(buf, eocd_off + 12)
        .ok_or_else(|| ConvertError::InputError(format!("{label}: corrupt EOCD")))?;
    let cd_offset_32 = read_u32_le(buf, eocd_off + 16)
        .ok_or_else(|| ConvertError::InputError(format!("{label}: corrupt EOCD")))?;

    let mut total_entries_u64 = total_entries_16 as u64;
    let mut cd_size_u64 = cd_size_32 as u64;
    let mut cd_offset_u64 = cd_offset_32 as u64;
    let mut cd_limit = eocd_off;

    if total_entries_16 == u16::MAX || cd_size_32 == u32::MAX || cd_offset_32 == u32::MAX {
        if eocd_off < ZIP64_LOCATOR_LEN {
            return Err(ConvertError::InputError(format!(
                "{label}: missing ZIP64 locator"
            )));
        }
        let loc_off = eocd_off - ZIP64_LOCATOR_LEN;
        if read_u32_le(buf, loc_off) != Some(ZIP64_LOCATOR_SIG) {
            return Err(ConvertError::InputError(format!(
                "{label}: corrupt ZIP64 locator"
            )));
        }
        let z64_off_u64 = read_u64_le(buf, loc_off + 8)
            .ok_or_else(|| ConvertError::InputError(format!("{label}: corrupt ZIP64 locator")))?;
        let z64_off = usize::try_from(z64_off_u64)
            .map_err(|_| ConvertError::InputError(format!("{label}: invalid ZIP64 EOCD offset")))?;
        if z64_off.saturating_add(ZIP64_EOCD_MIN_LEN) > loc_off
            || read_u32_le(buf, z64_off) != Some(ZIP64_EOCD_SIG)
        {
            return Err(ConvertError::InputError(format!(
                "{label}: corrupt ZIP64 EOCD"
            )));
        }
        total_entries_u64 = read_u64_le(buf, z64_off + 32)
            .ok_or_else(|| ConvertError::InputError(format!("{label}: corrupt ZIP64 EOCD")))?;
        cd_size_u64 = read_u64_le(buf, z64_off + 40)
            .ok_or_else(|| ConvertError::InputError(format!("{label}: corrupt ZIP64 EOCD")))?;
        cd_offset_u64 = read_u64_le(buf, z64_off + 48)
            .ok_or_else(|| ConvertError::InputError(format!("{label}: corrupt ZIP64 EOCD")))?;
        cd_limit = z64_off;
    }

    let total_entries = usize::try_from(total_entries_u64)
        .map_err(|_| ConvertError::InputError(format!("{label}: too many archive entries")))?;
    if total_entries > max_entries {
        return Err(ConvertError::InputError(format!(
            "{label}: too many archive entries ({total_entries})"
        )));
    }
    let cd_size = usize::try_from(cd_size_u64).map_err(|_| {
        ConvertError::InputError(format!("{label}: corrupt central directory offset"))
    })?;
    let cd_offset = usize::try_from(cd_offset_u64).map_err(|_| {
        ConvertError::InputError(format!("{label}: corrupt central directory offset"))
    })?;
    let cd_end = cd_offset.saturating_add(cd_size);
    if cd_end > buf.len() || cd_end > cd_limit {
        return Err(ConvertError::InputError(format!(
            "{label}: corrupt central directory offset"
        )));
    }

    let mut entries = Vec::with_capacity(total_entries.min(256));
    let mut ptr = cd_offset;
    for _ in 0..total_entries {
        if ptr.saturating_add(CD_HDR_LEN) > cd_end || read_u32_le(buf, ptr) != Some(CD_SIG) {
            return Err(ConvertError::InputError(format!(
                "{label}: corrupt central directory header"
            )));
        }
        let flags = read_u16_le(buf, ptr + 8).unwrap_or(0);
        let method = read_u16_le(buf, ptr + 10).unwrap_or(0);
        let comp32 = read_u32_le(buf, ptr + 20).unwrap_or(0);
        let uncomp32 = read_u32_le(buf, ptr + 24).unwrap_or(0);
        let fname_len = read_u16_le(buf, ptr + 28).unwrap_or(0) as usize;
        let extra_len = read_u16_le(buf, ptr + 30).unwrap_or(0) as usize;
        let comment_len = read_u16_le(buf, ptr + 32).unwrap_or(0) as usize;
        let lho32 = read_u32_le(buf, ptr + 42).unwrap_or(0);

        let name_start = ptr + CD_HDR_LEN;
        let name_end = name_start.saturating_add(fname_len);
        let extra_end = name_end.saturating_add(extra_len);
        let next_ptr = extra_end.saturating_add(comment_len);
        if next_ptr > cd_end {
            return Err(ConvertError::InputError(format!(
                "{label}: truncated central directory entry"
            )));
        }
        let (uncompressed_size, compressed_size, lho_u64) =
            parse_zip64_extra(&buf[name_end..extra_end], uncomp32, comp32, lho32);
        let local_header_offset = usize::try_from(lho_u64).map_err(|_| {
            ConvertError::InputError(format!("{label}: corrupt local file header offset"))
        })?;
        let name = String::from_utf8_lossy(&buf[name_start..name_end]).into_owned();
        let is_dir = name.ends_with('/');
        entries.push(CdEntry {
            name,
            method,
            flags,
            compressed_size,
            uncompressed_size,
            local_header_offset,
            is_dir,
        });
        ptr = next_ptr;
        if entries.len() > max_entries {
            return Err(ConvertError::InputError(format!(
                "{label}: too many archive entries ({})",
                entries.len()
            )));
        }
    }
    Ok(entries)
}

pub fn peek_entry_names(buf: &[u8], max_entries: usize) -> Result<Vec<String>, ConvertError> {
    let entries = parse_central_directory(buf, max_entries, "ZIP")?;
    Ok(entries.into_iter().map(|e| e.name).collect())
}

fn local_data_start(buf: &[u8], offset: usize) -> Option<usize> {
    if offset.saturating_add(LOC_HDR_LEN) > buf.len() {
        return None;
    }
    if read_u32_le(buf, offset) != Some(LOC_SIG) {
        return None;
    }
    let fname_len = read_u16_le(buf, offset + 26)? as usize;
    let extra_len = read_u16_le(buf, offset + 28)? as usize;
    Some(offset + LOC_HDR_LEN + fname_len + extra_len)
}

fn inflate_raw_bounded(raw: &[u8], cap: u64, label: &str) -> Result<Vec<u8>, ConvertError> {
    let mut decoder = DeflateDecoder::new(raw);
    let mut out = Vec::new();
    let mut chunk = [0u8; 8192];
    let mut total: u64 = 0;
    loop {
        let n = decoder
            .read(&mut chunk)
            .map_err(|e| ConvertError::InputError(format!("{label}: corrupt archive data: {e}")))?;
        if n == 0 {
            break;
        }
        total = total.saturating_add(n as u64);
        if total > cap {
            return Err(ConvertError::InputError(format!(
                "{label}: archive entry decompresses beyond {cap} bytes"
            )));
        }
        out.extend_from_slice(&chunk[..n]);
    }
    Ok(out)
}

/// Two-layer archive bomb guard + canonical entry extraction strictly driven by
/// the central directory (ignores unindexed local file headers).
pub fn sanitize_archive<F>(
    buf: &[u8],
    label: &str,
    max_bytes: u64,
    mut on_entry: F,
) -> Result<BTreeMap<String, Vec<u8>>, ConvertError>
where
    F: FnMut(&str, &[u8]) -> Result<(), ConvertError>,
{
    let entries = parse_central_directory(buf, MAX_ARCHIVE_ENTRIES, label)?;
    let mut out = BTreeMap::new();
    let mut total: u64 = 0;

    for e in entries {
        if e.uncompressed_size > max_bytes {
            return Err(ConvertError::InputError(format!(
                "{label}: entry declares {} uncompressed bytes",
                e.uncompressed_size
            )));
        }
        if e.uncompressed_size > 0
            && e.compressed_size > 0
            && e.uncompressed_size
                > e.compressed_size
                    .saturating_mul(MAX_ENTRY_COMPRESSION_RATIO)
        {
            return Err(ConvertError::InputError(format!(
                "{label}: entry has an implausible compression ratio"
            )));
        }
        if (e.flags & 0x01) != 0 {
            return Err(ConvertError::InputError(format!(
                "{label}: encrypted archive entries are not supported"
            )));
        }
        if e.is_dir {
            continue;
        }

        let data = if e.compressed_size == 0 {
            if e.uncompressed_size > 0 {
                return Err(ConvertError::InputError(format!(
                    "{label}: entry declares bytes with zero compressed length"
                )));
            }
            Vec::new()
        } else {
            let start = local_data_start(buf, e.local_header_offset).ok_or_else(|| {
                ConvertError::InputError(format!("{label}: corrupt local file header"))
            })?;
            let end = start.saturating_add(e.compressed_size as usize);
            if end > buf.len() {
                return Err(ConvertError::InputError(format!(
                    "{label}: corrupt local file header"
                )));
            }
            let raw = &buf[start..end];
            let remaining = max_bytes.saturating_sub(total);
            let ratio_cap = e
                .compressed_size
                .saturating_mul(MAX_ENTRY_COMPRESSION_RATIO);
            let entry_cap = max_bytes.min(remaining).min(ratio_cap);
            let inflated = match e.method {
                METHOD_STORED => {
                    if (raw.len() as u64) > entry_cap {
                        return Err(ConvertError::InputError(format!(
                            "{label}: archive decompresses beyond {max_bytes} bytes in total"
                        )));
                    }
                    raw.to_vec()
                }
                METHOD_DEFLATE => inflate_raw_bounded(raw, entry_cap, label)?,
                other => {
                    return Err(ConvertError::InputError(format!(
                        "{label}: unsupported compression method {other}"
                    )));
                }
            };
            if (inflated.len() as u64) > ratio_cap {
                return Err(ConvertError::InputError(format!(
                    "{label}: entry exceeds compression ratio limit"
                )));
            }
            inflated
        };

        total = total.saturating_add(data.len() as u64);
        if total > max_bytes {
            return Err(ConvertError::InputError(format!(
                "{label}: archive decompresses beyond {max_bytes} bytes in total"
            )));
        }
        on_entry(&e.name, &data)?;
        out.insert(e.name, data);
    }

    Ok(out)
}
