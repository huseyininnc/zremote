use anyhow::Result;

/// Encodes non-premultiplied 0xAARRGGBB pixels (the EWMH and Win32 icon layout) as PNG.
pub fn argb_to_png(width: u32, height: u32, argb: &[u32]) -> Result<Vec<u8>> {
    let mut rgba = Vec::with_capacity(argb.len() * 4);
    for p in argb {
        let [a, r, g, b] = p.to_be_bytes();
        rgba.extend_from_slice(&[r, g, b, a]);
    }
    let mut out = Vec::new();
    let mut enc = png::Encoder::new(&mut out, width, height);
    enc.set_color(png::ColorType::Rgba);
    enc.set_depth(png::BitDepth::Eight);
    enc.write_header()?.write_image_data(&rgba)?;
    Ok(out)
}

/// Picks one icon out of the EWMH `_NET_WM_ICON` list (`w, h, w*h pixels`, repeated):
/// the smallest one at least `min` pixels wide, or the largest if all are smaller.
pub fn pick_ewmh_icon(data: &[u32], min: u32) -> Option<(u32, u32, &[u32])> {
    let mut icons = Vec::new();
    let mut rest = data;
    while let [w, h, tail @ ..] = rest {
        let len = (*w as usize).checked_mul(*h as usize)?;
        if *w == 0 || *h == 0 || len > tail.len() {
            break;
        }
        icons.push((*w, *h, &tail[..len]));
        rest = &tail[len..];
    }
    icons
        .iter()
        .filter(|i| i.0 >= min)
        .min_by_key(|i| i.0)
        .or_else(|| icons.iter().max_by_key(|i| i.0))
        .copied()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn picks_smallest_icon_above_minimum() {
        let mut data = vec![16, 16];
        data.extend(std::iter::repeat_n(0xff00_00ff, 256));
        data.extend([128, 128]);
        data.extend(std::iter::repeat_n(0, 128 * 128));
        data.extend([64, 64]);
        data.extend(std::iter::repeat_n(0x80ff_0000, 64 * 64));
        let (w, h, px) = pick_ewmh_icon(&data, 64).unwrap();
        assert_eq!((w, h, px[0]), (64, 64, 0x80ff_0000));
        assert_eq!(pick_ewmh_icon(&data[..2 + 256], 64).unwrap().0, 16);
    }

    #[test]
    fn truncated_icon_data_is_ignored() {
        assert!(pick_ewmh_icon(&[32, 32, 1, 2, 3], 16).is_none());
        assert!(pick_ewmh_icon(&[], 16).is_none());
    }

    #[test]
    fn png_has_signature_and_size() {
        let png = argb_to_png(2, 1, &[0xff11_2233, 0x0000_0000]).unwrap();
        assert_eq!(&png[1..4], b"PNG");
        let decoder = png::Decoder::new(std::io::Cursor::new(png));
        let reader = decoder.read_info().unwrap();
        assert_eq!((reader.info().width, reader.info().height), (2, 1));
    }
}
