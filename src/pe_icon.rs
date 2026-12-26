use anyhow::{Context, Result, bail, ensure};
use image::ImageFormat;
use image::imageops::FilterType;
use std::collections::HashMap;
use std::fs::File;
use std::io::{Cursor, Read, Seek, SeekFrom};
use std::path::Path;

const RT_ICON: u32 = 3;
const RT_GROUP_ICON: u32 = 14;
const PNG_MAGIC: &[u8; 8] = b"\x89PNG\r\n\x1a\n";

struct Section {
    virtual_address: u32,
    raw_size: u32,
    raw_offset: u32,
}

#[derive(Clone, Copy)]
struct DataEntry {
    rva: u32,
    size: u32,
}

/// Extract the best icon from a Windows PE executable and return it as a 256x256 PNG.
/// Only reads the PE headers and the `.rsrc` section so multi-hundred-MB games stay fast.
pub fn extract_icon_png(exe_path: &Path) -> Result<Option<Vec<u8>>> {
    let mut file = File::open(exe_path)
        .with_context(|| format!("Opening executable {}", exe_path.display()))?;
    let Some((rsrc_rva, rsrc_data)) = read_rsrc_section(&mut file)? else {
        return Ok(None);
    };

    let mut icons: HashMap<u32, DataEntry> = HashMap::new();
    let mut group_entry: Option<DataEntry> = None;

    for (type_id, type_offset) in iter_dir(&rsrc_data, 0)? {
        if type_id == RT_ICON {
            for (icon_id, name_offset) in iter_dir(&rsrc_data, type_offset)? {
                if let Some(entry) = first_data_entry(&rsrc_data, name_offset)? {
                    icons.insert(icon_id, entry);
                }
            }
        } else if type_id == RT_GROUP_ICON && group_entry.is_none() {
            for (_, name_offset) in iter_dir(&rsrc_data, type_offset)? {
                if let Some(entry) = first_data_entry(&rsrc_data, name_offset)? {
                    group_entry = Some(entry);
                    break;
                }
            }
        }
    }

    if icons.is_empty() {
        return Ok(None);
    }

    // Prefer the largest/highest-color icon referenced by the first RT_GROUP_ICON.
    let mut candidate_ids: Vec<(u32, u32, u32)> = Vec::new();
    if let Some(group) = group_entry
        && let Some(bytes) = slice_rva(&rsrc_data, rsrc_rva, group)
        && bytes.len() >= 6
    {
        let count = u16::from_le_bytes([bytes[4], bytes[5]]) as usize;
        for i in 0..count {
            let off = 6 + i * 14;
            if off + 14 > bytes.len() {
                break;
            }
            let width = match bytes[off] {
                0 => 256u32,
                w => u32::from(w),
            };
            let height = match bytes[off + 1] {
                0 => 256u32,
                h => u32::from(h),
            };
            let bpp = u32::from(u16::from_le_bytes([bytes[off + 6], bytes[off + 7]]));
            let icon_id = u32::from(u16::from_le_bytes([bytes[off + 12], bytes[off + 13]]));
            candidate_ids.push((width.max(height), bpp, icon_id));
        }
    }

    // Fallback: inspect all RT_ICON entries by size.
    if candidate_ids.is_empty() {
        for (&id, entry) in &icons {
            candidate_ids.push((entry.size, 0, id));
        }
    }

    // Try highest resolution / bit depth first.
    candidate_ids.sort_by(|a, b| b.0.cmp(&a.0).then(b.1.cmp(&a.1)));

    for (_, _, icon_id) in candidate_ids {
        let Some(&entry) = icons.get(&icon_id) else {
            continue;
        };
        let Some(raw) = slice_rva(&rsrc_data, rsrc_rva, entry) else {
            continue;
        };
        if let Ok(png) = decode_icon_entry_to_png(raw) {
            return Ok(Some(png));
        }
    }

    Ok(None)
}

fn decode_icon_entry_to_png(raw: &[u8]) -> Result<Vec<u8>> {
    if raw.starts_with(PNG_MAGIC) {
        let img = image::load_from_memory_with_format(raw, ImageFormat::Png)?;
        if img.width() == 256 && img.height() == 256 {
            return Ok(raw.to_vec());
        }
        return encode_256_png(&img);
    }

    // Wrap raw DIB resource in a single-entry ICO container so `image`'s ICO decoder handles
    // 32-bit BGRA, XOR/AND masks, palettes, etc. accurately.
    ensure!(raw.len() >= 40, "Icon DIB too small");
    let width = u32::from_le_bytes(raw[4..8].try_into()?);
    let height = u32::from_le_bytes(raw[8..12].try_into()?) / 2;
    let bpp = u16::from_le_bytes(raw[14..16].try_into()?);

    let mut ico = Vec::with_capacity(22 + raw.len());
    ico.extend_from_slice(&0u16.to_le_bytes()); // reserved
    ico.extend_from_slice(&1u16.to_le_bytes()); // type = ICO
    ico.extend_from_slice(&1u16.to_le_bytes()); // count = 1
    ico.push(if width >= 256 { 0 } else { width as u8 });
    ico.push(if height >= 256 { 0 } else { height as u8 });
    ico.push(0); // color count
    ico.push(0); // reserved
    ico.extend_from_slice(&1u16.to_le_bytes()); // planes
    ico.extend_from_slice(&bpp.to_le_bytes()); // bit count
    ico.extend_from_slice(&(raw.len() as u32).to_le_bytes()); // bytes in res
    ico.extend_from_slice(&22u32.to_le_bytes()); // image offset
    ico.extend_from_slice(raw);

    let img = image::load_from_memory_with_format(&ico, ImageFormat::Ico)?;
    encode_256_png(&img)
}

pub fn normalize_icon_to_png(bytes: &[u8]) -> Result<Vec<u8>> {
    let img = image::load_from_memory(bytes).context("Decoding icon image")?;
    if bytes.starts_with(PNG_MAGIC) && img.width() == 256 && img.height() == 256 {
        return Ok(bytes.to_vec());
    }
    encode_256_png(&img)
}

fn encode_256_png(img: &image::DynamicImage) -> Result<Vec<u8>> {
    let resized = if img.width() == 256 && img.height() == 256 {
        img.clone()
    } else {
        // Center-crop to square before resizing so portrait/wide fallback images don't stretch.
        let side = img.width().min(img.height());
        let x = (img.width() - side) / 2;
        let y = (img.height() - side) / 2;
        img.crop_imm(x, y, side, side)
            .resize_exact(256, 256, FilterType::Lanczos3)
    };
    let mut out = Cursor::new(Vec::new());
    resized.write_to(&mut out, ImageFormat::Png)?;
    Ok(out.into_inner())
}

fn read_rsrc_section(file: &mut File) -> Result<Option<(u32, Vec<u8>)>> {
    let mut dos = [0u8; 64];
    file.read_exact(&mut dos)?;
    if &dos[0..2] != b"MZ" {
        return Ok(None);
    }
    let pe_offset = u32::from_le_bytes(dos[60..64].try_into()?) as u64;

    file.seek(SeekFrom::Start(pe_offset))?;
    let mut pe_hdr = [0u8; 24];
    file.read_exact(&mut pe_hdr)?;
    if &pe_hdr[0..4] != b"PE\0\0" {
        return Ok(None);
    }
    let num_sections = u16::from_le_bytes(pe_hdr[6..8].try_into()?) as usize;
    let opt_size = u16::from_le_bytes(pe_hdr[20..22].try_into()?) as usize;

    let mut opt = vec![0u8; opt_size];
    file.read_exact(&mut opt)?;
    if opt.len() < 2 {
        return Ok(None);
    }
    let magic = u16::from_le_bytes([opt[0], opt[1]]);
    let data_dir_offset = match magic {
        0x10b => 96,  // PE32
        0x20b => 112, // PE32+
        _ => return Ok(None),
    };
    // Resource table is data directory index 2 (each directory entry is 8 bytes).
    let rsrc_dir_rva = if opt.len() >= data_dir_offset + 24 {
        u32::from_le_bytes(opt[data_dir_offset + 16..data_dir_offset + 20].try_into()?)
    } else {
        0
    };

    let mut sections = Vec::with_capacity(num_sections);
    let mut rsrc_section = None;
    for _ in 0..num_sections {
        let mut sh = [0u8; 40];
        file.read_exact(&mut sh)?;
        let sec = Section {
            virtual_address: u32::from_le_bytes(sh[12..16].try_into()?),
            raw_size: u32::from_le_bytes(sh[16..20].try_into()?),
            raw_offset: u32::from_le_bytes(sh[20..24].try_into()?),
        };
        let is_named_rsrc = &sh[0..5] == b".rsrc";
        let contains_rsrc_rva = rsrc_dir_rva != 0
            && rsrc_dir_rva >= sec.virtual_address
            && rsrc_dir_rva < sec.virtual_address.saturating_add(sec.raw_size);
        if contains_rsrc_rva || (rsrc_section.is_none() && is_named_rsrc) {
            rsrc_section = Some(sections.len());
        }
        sections.push(sec);
    }

    let Some(idx) = rsrc_section else {
        return Ok(None);
    };
    let sec = &sections[idx];
    // Sanity bound: skip pathological > 64 MiB resource sections.
    ensure!(
        sec.raw_size <= 64 * 1024 * 1024,
        "PE .rsrc section unexpectedly large ({} bytes)",
        sec.raw_size
    );
    file.seek(SeekFrom::Start(u64::from(sec.raw_offset)))?;
    let mut data = vec![0u8; sec.raw_size as usize];
    file.read_exact(&mut data)?;

    // If the resource directory starts inside the section at a non-zero offset, slice it.
    let base_delta = if rsrc_dir_rva >= sec.virtual_address {
        (rsrc_dir_rva - sec.virtual_address) as usize
    } else {
        0
    };
    if base_delta > 0 && base_delta < data.len() {
        Ok(Some((rsrc_dir_rva, data[base_delta..].to_vec())))
    } else {
        Ok(Some((sec.virtual_address, data)))
    }
}

fn iter_dir(rsrc: &[u8], offset: usize) -> Result<Vec<(u32, usize)>> {
    if offset + 16 > rsrc.len() {
        bail!("Truncated PE resource directory");
    }
    let named = u16::from_le_bytes([rsrc[offset + 12], rsrc[offset + 13]]) as usize;
    let id_entries = u16::from_le_bytes([rsrc[offset + 14], rsrc[offset + 15]]) as usize;
    let total = named + id_entries;
    let mut entries = Vec::with_capacity(total);
    for i in 0..total {
        let pos = offset + 16 + i * 8;
        if pos + 8 > rsrc.len() {
            break;
        }
        let name_or_id = u32::from_le_bytes(rsrc[pos..pos + 4].try_into()?);
        let child = u32::from_le_bytes(rsrc[pos + 4..pos + 8].try_into()?);
        if child & 0x8000_0000 != 0 {
            entries.push((name_or_id, (child & 0x7fff_ffff) as usize));
        }
    }
    Ok(entries)
}

fn first_data_entry(rsrc: &[u8], offset: usize) -> Result<Option<DataEntry>> {
    if offset + 16 > rsrc.len() {
        return Ok(None);
    }
    let named = u16::from_le_bytes([rsrc[offset + 12], rsrc[offset + 13]]) as usize;
    let id_entries = u16::from_le_bytes([rsrc[offset + 14], rsrc[offset + 15]]) as usize;
    for i in 0..(named + id_entries) {
        let pos = offset + 16 + i * 8;
        if pos + 8 > rsrc.len() {
            break;
        }
        let child = u32::from_le_bytes(rsrc[pos + 4..pos + 8].try_into()?);
        if child & 0x8000_0000 == 0 {
            let data_off = child as usize;
            if data_off + 8 <= rsrc.len() {
                let rva = u32::from_le_bytes(rsrc[data_off..data_off + 4].try_into()?);
                let size = u32::from_le_bytes(rsrc[data_off + 4..data_off + 8].try_into()?);
                return Ok(Some(DataEntry { rva, size }));
            }
        }
    }
    Ok(None)
}

fn slice_rva<'a>(rsrc: &'a [u8], rsrc_rva: u32, entry: DataEntry) -> Option<&'a [u8]> {
    let start = entry.rva.checked_sub(rsrc_rva)? as usize;
    let end = start.checked_add(entry.size as usize)?;
    rsrc.get(start..end)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalizes_non_square_image_to_256_png() -> Result<()> {
        let img = image::RgbaImage::from_pixel(400, 200, image::Rgba([255, 0, 128, 255]));
        let mut raw = Cursor::new(Vec::new());
        img.write_to(&mut raw, ImageFormat::Png)?;
        let out = normalize_icon_to_png(&raw.into_inner())?;
        let decoded = image::load_from_memory_with_format(&out, ImageFormat::Png)?;
        assert_eq!((decoded.width(), decoded.height()), (256, 256));
        Ok(())
    }
}
