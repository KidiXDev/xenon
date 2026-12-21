/// BT.709 limited range. `width` and `height` must be even.
pub fn bgra_to_nv12(src: &[u8], stride: usize, width: usize, height: usize, dst: &mut Vec<u8>) {
    assert!(
        width.is_multiple_of(2) && height.is_multiple_of(2),
        "NV12 needs even sizes"
    );
    assert!(stride >= width * 4 && src.len() >= stride * (height - 1) + width * 4);
    let luma_size = width * height;
    dst.resize(luma_size + luma_size / 2, 0);
    let (luma, chroma) = dst.split_at_mut(luma_size);

    for row in 0..height {
        let line = &src[row * stride..row * stride + width * 4];
        let out = &mut luma[row * width..(row + 1) * width];
        for (pixel, y) in line.as_chunks::<4>().0.iter().zip(out.iter_mut()) {
            let (b, g, r) = (
                i32::from(pixel[0]),
                i32::from(pixel[1]),
                i32::from(pixel[2]),
            );
            *y = (16 + ((47 * r + 157 * g + 16 * b + 128) >> 8)) as u8;
        }
    }

    for row in (0..height).step_by(2) {
        let top = &src[row * stride..];
        let bottom = &src[(row + 1) * stride..];
        let out = &mut chroma[(row / 2) * width..(row / 2 + 1) * width];
        for column in (0..width).step_by(2) {
            let mut sum = [0_i32; 3];
            for line in [top, bottom] {
                for pixel in [&line[column * 4..], &line[(column + 1) * 4..]] {
                    sum[0] += i32::from(pixel[0]);
                    sum[1] += i32::from(pixel[1]);
                    sum[2] += i32::from(pixel[2]);
                }
            }
            let (b, g, r) = ((sum[0] + 2) >> 2, (sum[1] + 2) >> 2, (sum[2] + 2) >> 2);
            let u = 128 + ((-26 * r - 87 * g + 113 * b + 128) >> 8);
            let v = 128 + ((112 * r - 102 * g - 10 * b + 128) >> 8);
            out[column] = u.clamp(16, 240) as u8;
            out[column + 1] = v.clamp(16, 240) as u8;
        }
    }
}

pub fn f32_to_s16le_stereo(samples: &[f32], channels: usize, out: &mut Vec<u8>) {
    if channels == 0 {
        return;
    }
    for frame in samples.chunks_exact(channels) {
        let left = frame[0];
        let right = if channels > 1 { frame[1] } else { frame[0] };
        for sample in [left, right] {
            let value = (sample.clamp(-1.0, 1.0) * 32767.0).round() as i16;
            out.extend_from_slice(&value.to_le_bytes());
        }
    }
}

pub fn s16_to_s16le_stereo(samples: &[i16], channels: usize, out: &mut Vec<u8>) {
    if channels == 0 {
        return;
    }
    for frame in samples.chunks_exact(channels) {
        let left = frame[0];
        let right = if channels > 1 { frame[1] } else { frame[0] };
        out.extend_from_slice(&left.to_le_bytes());
        out.extend_from_slice(&right.to_le_bytes());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn solid(b: u8, g: u8, r: u8) -> Vec<u8> {
        let mut nv12 = Vec::new();
        let src: Vec<u8> = std::iter::repeat_n([b, g, r, 255], 16).flatten().collect();
        bgra_to_nv12(&src, 16, 4, 4, &mut nv12);
        nv12
    }

    #[test]
    fn converts_reference_colors() {
        let white = solid(255, 255, 255);
        assert_eq!(white.len(), 24);
        assert!(white[..16].iter().all(|&y| y == 235));
        assert!(white[16..].iter().all(|&c| c == 128));

        let black = solid(0, 0, 0);
        assert!(black[..16].iter().all(|&y| y == 16));
        assert!(black[16..].iter().all(|&c| c == 128));

        let red = solid(0, 0, 255);
        assert_eq!(red[0], 63);
        assert_eq!(&red[16..18], &[102, 240]);
    }

    #[test]
    fn honours_stride() {
        let mut src = vec![0_u8; 2 * 12];
        src[..8].copy_from_slice(&[255; 8]);
        src[12..20].copy_from_slice(&[255; 8]);
        let mut nv12 = Vec::new();
        bgra_to_nv12(&src, 12, 2, 2, &mut nv12);
        assert_eq!(nv12, vec![235, 235, 235, 235, 128, 128]);
    }

    #[test]
    fn converts_audio() {
        let mut out = Vec::new();
        f32_to_s16le_stereo(&[1.0, -1.0, 0.0, 0.5, 0.0, 0.0], 3, &mut out);
        assert_eq!(out, [0xff, 0x7f, 0x01, 0x80, 0x00, 0x40, 0, 0]);
        out.clear();
        s16_to_s16le_stereo(&[7], 1, &mut out);
        assert_eq!(out, [7, 0, 7, 0]);
    }
}
