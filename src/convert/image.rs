use std::collections::HashMap;

use crate::convert::sanitize_inline_meta;

fn read_u16(buf: &[u8], off: usize, le: bool) -> Option<u16> {
    let b = buf.get(off..off + 2)?;
    Some(if le {
        u16::from_le_bytes([b[0], b[1]])
    } else {
        u16::from_be_bytes([b[0], b[1]])
    })
}

fn read_u32(buf: &[u8], off: usize, le: bool) -> Option<u32> {
    let b = buf.get(off..off + 4)?;
    Some(if le {
        u32::from_le_bytes([b[0], b[1], b[2], b[3]])
    } else {
        u32::from_be_bytes([b[0], b[1], b[2], b[3]])
    })
}

fn read_i32(buf: &[u8], off: usize, le: bool) -> Option<i32> {
    let b = buf.get(off..off + 4)?;
    Some(if le {
        i32::from_le_bytes([b[0], b[1], b[2], b[3]])
    } else {
        i32::from_be_bytes([b[0], b[1], b[2], b[3]])
    })
}

fn read_ifd_value(
    buf: &[u8],
    tiff_start: usize,
    le: bool,
    val_type: u16,
    count: usize,
    value_offset: usize,
) -> Option<String> {
    let unit_size = match val_type {
        1 | 2 | 7 => 1usize,
        3 => 2,
        4 | 9 => 4,
        5 | 10 => 8,
        _ => 1,
    };
    let sz = unit_size.saturating_mul(count);
    if sz <= 4 {
        let slice = buf.get(value_offset..value_offset + sz)?;
        match val_type {
            2 => {
                let s = String::from_utf8_lossy(slice);
                Some(sanitize_inline_meta(s.trim_end_matches('\0'), 512))
            }
            3 => read_u16(buf, value_offset, le).map(|v| v.to_string()),
            4 | 9 => read_u32(buf, value_offset, le).map(|v| v.to_string()),
            _ => None,
        }
    } else {
        let rel_off = read_u32(buf, value_offset, le)? as usize;
        let data_off = tiff_start.checked_add(rel_off)?;
        match val_type {
            2 => {
                let read_len = count.min(256);
                let slice = buf.get(data_off..data_off + read_len)?;
                let s = String::from_utf8_lossy(slice);
                Some(sanitize_inline_meta(s.trim_end_matches('\0'), 512))
            }
            5 if count == 1 => {
                let num = read_u32(buf, data_off, le)? as f64;
                let den = read_u32(buf, data_off + 4, le)? as f64;
                Some(if den != 0.0 {
                    format!("{}", num / den)
                } else {
                    "0".to_string()
                })
            }
            10 if count == 1 => {
                let num = read_i32(buf, data_off, le)? as f64;
                let den = read_i32(buf, data_off + 4, le)? as f64;
                Some(if den != 0.0 {
                    format!("{}", num / den)
                } else {
                    "0".to_string()
                })
            }
            _ => None,
        }
    }
}

fn parse_ifd(
    buf: &[u8],
    tiff_start: usize,
    ifd_offset: usize,
    le: bool,
    result: &mut HashMap<u16, String>,
    depth: usize,
) {
    if depth > 3 {
        return;
    }
    let Some(base) = tiff_start.checked_add(ifd_offset) else {
        return;
    };
    let Some(count) = read_u16(buf, base, le) else {
        return;
    };
    let count = count as usize;
    if count > 500 {
        return;
    }
    for i in 0..count {
        let entry_off = base + 2 + i * 12;
        if entry_off + 12 > buf.len() {
            break;
        }
        let tag = read_u16(buf, entry_off, le).unwrap_or(0);
        let val_type = read_u16(buf, entry_off + 2, le).unwrap_or(0);
        let cnt = read_u32(buf, entry_off + 4, le).unwrap_or(0) as usize;
        let v_off = entry_off + 8;
        if tag == 0x8769 || tag == 0x8825 {
            if let Some(sub_off) = read_u32(buf, v_off, le) {
                parse_ifd(buf, tiff_start, sub_off as usize, le, result, depth + 1);
            }
        } else if let Some(val) = read_ifd_value(buf, tiff_start, le, val_type, cnt, v_off) {
            if !val.is_empty() {
                result.insert(tag, val);
            }
        }
    }
}

#[derive(Default)]
struct ImageMeta {
    create_date: Option<String>,
    artist: Option<String>,
    description: Option<String>,
    software: Option<String>,
    iso: Option<String>,
    exposure_time: Option<String>,
}

fn extract_jpeg_exif(buf: &[u8]) -> ImageMeta {
    let mut meta = ImageMeta::default();
    if buf.len() < 12 || buf[0] != 0xFF || buf[1] != 0xD8 {
        return meta;
    }
    let mut off = 2usize;
    while off + 2 <= buf.len() {
        if buf[off] != 0xFF {
            break;
        }
        while off < buf.len() && buf[off] == 0xFF {
            off += 1;
        }
        if off >= buf.len() {
            break;
        }
        let marker = buf[off];
        off += 1;
        if marker == 0xD9 || marker == 0xDA {
            break;
        }
        if marker == 0x00 || marker == 0x01 || marker == 0xD8 || (0xD0..=0xD7).contains(&marker) {
            continue;
        }
        if off + 2 > buf.len() {
            break;
        }
        let seg_len = u16::from_be_bytes([buf[off], buf[off + 1]]) as usize;
        if seg_len < 2 {
            break;
        }
        if marker == 0xE1
            && seg_len >= 16
            && off + 8 <= buf.len()
            && &buf[off + 2..off + 8] == b"Exif\0\0"
        {
            let tiff_start = off + 8;
            if tiff_start + 8 <= buf.len() {
                let le = match &buf[tiff_start..tiff_start + 2] {
                    b"II" => true,
                    b"MM" => false,
                    _ => {
                        off = match off.checked_add(seg_len) {
                            Some(n) => n,
                            None => break,
                        };
                        continue;
                    }
                };
                if let Some(ifd0_off) = read_u32(buf, tiff_start + 4, le) {
                    let mut map = HashMap::new();
                    parse_ifd(buf, tiff_start, ifd0_off as usize, le, &mut map, 0);
                    meta.description = map.remove(&0x010E);
                    meta.software = map.remove(&0x0131);
                    meta.artist = map.remove(&0x013B);
                    meta.create_date = map.remove(&0x9003);
                    meta.exposure_time = map.remove(&0x829A);
                    meta.iso = map.remove(&0x8827);
                    return meta;
                }
            }
        }
        off = match off.checked_add(seg_len) {
            Some(n) => n,
            None => break,
        };
    }
    meta
}

fn extract_png_text(buf: &[u8]) -> ImageMeta {
    let mut meta = ImageMeta::default();
    let mut off = 8usize;
    while off + 8 <= buf.len() {
        let len = u32::from_be_bytes([buf[off], buf[off + 1], buf[off + 2], buf[off + 3]]) as usize;
        if off.saturating_add(12).saturating_add(len) > buf.len() {
            break;
        }
        let chunk_type = &buf[off + 4..off + 8];
        if chunk_type == b"tEXt" && len > 0 {
            let data = &buf[off + 8..off + 8 + len.min(2048)];
            if let Some(sep) = data.iter().position(|&b| b == 0) {
                if sep > 0 {
                    let key = String::from_utf8_lossy(&data[..sep]);
                    let val = sanitize_inline_meta(&String::from_utf8_lossy(&data[sep + 1..]), 512);
                    if !val.is_empty() {
                        match key.as_ref() {
                            "Author" => meta.artist = Some(val),
                            "Description" => meta.description = Some(val),
                            "Creation Time" => meta.create_date = Some(val),
                            _ => {}
                        }
                    }
                }
            }
        }
        if chunk_type == b"IEND" {
            break;
        }
        off = off.saturating_add(12 + len);
    }
    meta
}

fn extract_image_dimensions(buf: &[u8]) -> Result<(&'static str, String, String), String> {
    if buf.len() >= 8 && &buf[..8] == b"\x89PNG\r\n\x1a\n" {
        if buf.len() < 24 {
            return Err("Invalid or truncated PNG image".to_string());
        }
        let w = u32::from_be_bytes([buf[16], buf[17], buf[18], buf[19]]);
        let h = u32::from_be_bytes([buf[20], buf[21], buf[22], buf[23]]);
        return Ok(("png", w.to_string(), h.to_string()));
    }
    if buf.len() >= 6 && (&buf[..6] == b"GIF87a" || &buf[..6] == b"GIF89a") {
        if buf.len() < 10 {
            return Err("Invalid or truncated GIF image".to_string());
        }
        let w = u16::from_le_bytes([buf[6], buf[7]]);
        let h = u16::from_le_bytes([buf[8], buf[9]]);
        return Ok(("gif", w.to_string(), h.to_string()));
    }
    if buf.len() >= 3 && buf[0] == 0xFF && buf[1] == 0xD8 && buf[2] == 0xFF {
        let mut off = 2usize;
        while off + 2 <= buf.len() {
            if buf[off] != 0xFF {
                break;
            }
            while off < buf.len() && buf[off] == 0xFF {
                off += 1;
            }
            if off >= buf.len() {
                break;
            }
            let marker = buf[off];
            off += 1;
            if marker == 0xD9 || marker == 0xDA {
                break;
            }
            if marker == 0x00 || marker == 0x01 || marker == 0xD8 || (0xD0..=0xD7).contains(&marker)
            {
                continue;
            }
            if off + 2 > buf.len() {
                break;
            }
            let len = u16::from_be_bytes([buf[off], buf[off + 1]]) as usize;
            if len < 2 {
                break;
            }
            if (0xC0..=0xC3).contains(&marker) && off + 7 <= buf.len() {
                let h = u16::from_be_bytes([buf[off + 3], buf[off + 4]]);
                let w = u16::from_be_bytes([buf[off + 5], buf[off + 6]]);
                return Ok(("jpg", w.to_string(), h.to_string()));
            }
            off = match off.checked_add(len) {
                Some(n) => n,
                None => break,
            };
        }
        return Err("Invalid or truncated JPEG image".to_string());
    }
    Ok(("image", "?".to_string(), "?".to_string()))
}

pub fn convert_image(buf: &[u8], original_name: &str) -> Result<String, String> {
    let (img_type, width, height) = extract_image_dimensions(buf)?;
    let title = if original_name.is_empty() {
        "image"
    } else {
        original_name
    };
    let mut lines = vec![
        format!("# {title}"),
        String::new(),
        format!("- **MIME**: {img_type}"),
        format!("- **Dimensions**: {width} x {height}"),
    ];
    let meta = match img_type {
        "jpg" => extract_jpeg_exif(buf),
        "png" => extract_png_text(buf),
        _ => ImageMeta::default(),
    };
    if let Some(v) = meta.create_date {
        lines.push(format!("- **Created**: {v}"));
    }
    if let Some(v) = meta.artist {
        lines.push(format!("- **Artist**: {v}"));
    }
    if let Some(v) = meta.description {
        lines.push(format!("- **Description**: {v}"));
    }
    if let Some(v) = meta.software {
        lines.push(format!("- **Software**: {v}"));
    }
    if let Some(v) = meta.iso {
        lines.push(format!("- **ISO**: {v}"));
    }
    if let Some(v) = meta.exposure_time {
        lines.push(format!("- **Exposure**: {v}"));
    }
    Ok(lines.join("\n"))
}
