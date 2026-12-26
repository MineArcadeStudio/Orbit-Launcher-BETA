//! The first frame of a GIF, for chat GIFs (GIPHY's still pictures are one-frame GIFs). The `image` crate
//! here is built without GIF support, so this is a small decoder of its own: no animation, just the picture.

/// Decodes the first image of a GIF into RGBA. None for anything that isn't a readable GIF.
pub fn first_frame(data: &[u8]) -> Option<image::RgbaImage> {
    if data.len() < 13 || (&data[..6] != b"GIF87a" && &data[..6] != b"GIF89a") {
        return None;
    }
    let width = u16::from_le_bytes([data[6], data[7]]) as u32;
    let height = u16::from_le_bytes([data[8], data[9]]) as u32;
    if width == 0 || height == 0 || width > 2048 || height > 2048 {
        return None;
    }
    let flags = data[10];
    let mut at = 13;
    let mut global: &[u8] = &[];
    if flags & 0x80 != 0 {
        let size = 3 * (1usize << ((flags & 7) + 1));
        global = data.get(at..at + size)?;
        at += size;
    }
    let mut transparent: Option<u8> = None;
    loop {
        match *data.get(at)? {
            // Extension: only the graphic control one matters (transparency).
            0x21 => {
                let label = *data.get(at + 1)?;
                at += 2;
                if label == 0xF9 && *data.get(at)? >= 4 && data.get(at + 1)? & 1 != 0 {
                    transparent = Some(*data.get(at + 4)?);
                }
                at = skip_blocks(data, at)?;
            }
            0x2C => break,
            _ => return None,
        }
    }
    // Image descriptor.
    let d = data.get(at..at + 10)?;
    let (left, top) = (u16::from_le_bytes([d[1], d[2]]) as u32, u16::from_le_bytes([d[3], d[4]]) as u32);
    let (w, h) = (u16::from_le_bytes([d[5], d[6]]) as u32, u16::from_le_bytes([d[7], d[8]]) as u32);
    if w == 0 || h == 0 || w > 2048 || h > 2048 {
        return None;
    }
    let iflags = d[9];
    at += 10;
    let mut palette = global;
    if iflags & 0x80 != 0 {
        let size = 3 * (1usize << ((iflags & 7) + 1));
        palette = data.get(at..at + size)?;
        at += size;
    }
    let min_code = *data.get(at)?;
    if !(2..=8).contains(&min_code) {
        return None;
    }
    at += 1;
    let mut packed = Vec::new();
    loop {
        let len = *data.get(at)? as usize;
        at += 1;
        if len == 0 {
            break;
        }
        packed.extend_from_slice(data.get(at..at + len)?);
        at += len;
    }
    let indices = lzw(&packed, min_code, (w * h) as usize);
    let mut out = image::RgbaImage::new(width, height);
    let interlaced = iflags & 0x40 != 0;
    let rows: Vec<u32> = if interlaced {
        [(0, 8), (4, 8), (2, 4), (1, 2)].iter().flat_map(|&(s, step)| (s..h).step_by(step)).collect()
    } else {
        (0..h).collect()
    };
    for (i, &index) in indices.iter().enumerate() {
        let (col, row) = (i as u32 % w, rows.get(i / w as usize).copied().unwrap_or(h));
        let (x, y) = (left + col, top + row);
        if x >= width || y >= height || Some(index) == transparent {
            continue;
        }
        let p = index as usize * 3;
        if let Some(rgb) = palette.get(p..p + 3) {
            out.put_pixel(x, y, image::Rgba([rgb[0], rgb[1], rgb[2], 255]));
        }
    }
    Some(out)
}

fn skip_blocks(data: &[u8], mut at: usize) -> Option<usize> {
    loop {
        let len = *data.get(at)? as usize;
        at += 1 + len;
        if len == 0 {
            return Some(at);
        }
    }
}

/// GIF's variable-width LZW.
fn lzw(packed: &[u8], min_code: u8, want: usize) -> Vec<u8> {
    let clear = 1u16 << min_code;
    let end = clear + 1;
    let mut out = Vec::with_capacity(want);
    // Each code: (prefix code, last byte, length).
    let mut table: Vec<(u16, u8, u32)> = Vec::with_capacity(4096);
    let reset = |table: &mut Vec<(u16, u8, u32)>| {
        table.clear();
        for i in 0..clear {
            table.push((u16::MAX, i as u8, 1));
        }
        table.push((u16::MAX, 0, 0));
        table.push((u16::MAX, 0, 0));
    };
    reset(&mut table);
    let mut size = min_code as u32 + 1;
    let (mut bits, mut nbits) = (0u32, 0u32);
    let mut prev: Option<u16> = None;
    let mut buf = Vec::new();
    let write = |code: u16, table: &Vec<(u16, u8, u32)>, buf: &mut Vec<u8>| {
        buf.clear();
        let mut c = code;
        while c != u16::MAX {
            let (p, b, _) = table[c as usize];
            buf.push(b);
            c = p;
        }
        buf.reverse();
    };
    for &byte in packed {
        bits |= (byte as u32) << nbits;
        nbits += 8;
        while nbits >= size {
            let code = (bits & ((1 << size) - 1)) as u16;
            bits >>= size;
            nbits -= size;
            if code == clear {
                reset(&mut table);
                size = min_code as u32 + 1;
                prev = None;
                continue;
            }
            if code == end || out.len() >= want {
                return out;
            }
            let Some(p) = prev else {
                // The first code is always a plain colour; anything else is a damaged (or hostile) file.
                if code >= clear {
                    return out;
                }
                write(code, &table, &mut buf);
                out.extend_from_slice(&buf);
                prev = Some(code);
                continue;
            };
            if (code as usize) < table.len() {
                write(code, &table, &mut buf);
                out.extend_from_slice(&buf);
                if table.len() < 4096 {
                    table.push((p, buf[0], table[p as usize].2 + 1));
                }
            } else if code as usize == table.len() {
                write(p, &table, &mut buf);
                let first = buf[0];
                buf.push(first);
                out.extend_from_slice(&buf);
                if table.len() < 4096 {
                    table.push((p, first, table[p as usize].2 + 1));
                }
            } else {
                return out;
            }
            prev = Some(code);
            if table.len() as u32 == (1 << size) && size < 12 {
                size += 1;
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    #[test]
    fn damaged_gifs_never_crash() {
        // The first code points past the table, and the next one builds on it.
        assert!(super::lzw(&[0xFF, 0xFF, 0xFF, 0xFF], 2, 16).is_empty());
        // Any codes at all: no crash and no runaway size.
        let mut seed = 7u32;
        for _ in 0..3000 {
            let bytes: Vec<u8> = (0..60)
                .map(|_| {
                    seed = seed.wrapping_mul(1_103_515_245).wrapping_add(12_345);
                    (seed >> 16) as u8
                })
                .collect();
            for min_code in 2..=8 {
                super::lzw(&bytes, min_code, 64);
            }
        }
        // A frame bigger than any chat GIF is refused before memory is set aside for it.
        let mut huge = vec![0x47, 0x49, 0x46, 0x38, 0x39, 0x61, 1, 0, 1, 0, 0, 0, 0, 0x2C, 0, 0, 0, 0];
        huge.extend_from_slice(&[0xFF, 0xFF, 0xFF, 0xFF, 0, 2, 0, 0x3B]);
        assert!(super::first_frame(&huge).is_none());
    }

    #[test]
    fn decodes_a_tiny_gif() {
        // A 1x1 red GIF.
        let data: &[u8] = &[
            0x47, 0x49, 0x46, 0x38, 0x39, 0x61, 1, 0, 1, 0, 0x80, 0, 0, 0xFF, 0, 0, 0, 0, 0, 0x2C, 0, 0, 0, 0, 1, 0, 1, 0, 0, 2,
            2, 0x44, 0x01, 0, 0x3B,
        ];
        let img = super::first_frame(data).expect("decodes");
        assert_eq!(img.get_pixel(0, 0).0, [255, 0, 0, 255]);
    }
}
