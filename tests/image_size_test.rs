use xhs_cli::creator::image_size;

fn webp_header(fourcc: &[u8; 4], chunk_size: u32, payload_len: usize) -> Vec<u8> {
    let total = 20 + payload_len;
    let mut v = Vec::with_capacity(total);
    v.extend_from_slice(b"RIFF");
    v.extend_from_slice(&((total - 8) as u32).to_le_bytes());
    v.extend_from_slice(b"WEBP");
    v.extend_from_slice(fourcc);
    v.extend_from_slice(&chunk_size.to_le_bytes());
    v
}

fn vp8x(width_minus_1: u32, height_minus_1: u32) -> Vec<u8> {
    let mut v = webp_header(b"VP8X", 10, 10);
    v.push(0); // flags
    v.extend_from_slice(&[0, 0, 0]); // reserved
    v.extend_from_slice(&[width_minus_1 as u8, (width_minus_1 >> 8) as u8, (width_minus_1 >> 16) as u8]);
    v.extend_from_slice(&[height_minus_1 as u8, (height_minus_1 >> 8) as u8, (height_minus_1 >> 16) as u8]);
    assert_eq!(v.len(), 30);
    v
}

fn vp8_lossy(width_raw: u16, height_raw: u16) -> Vec<u8> {
    let mut v = webp_header(b"VP8 ", 10, 10);
    v.extend_from_slice(&[0x10, 0x00, 0x00]); // frame tag
    v.extend_from_slice(&[0x9d, 0x01, 0x2a]); // start code
    v.extend_from_slice(&width_raw.to_le_bytes());
    v.extend_from_slice(&height_raw.to_le_bytes());
    assert_eq!(v.len(), 30);
    v
}

fn vp8l(width: u32, height: u32) -> Vec<u8> {
    assert!(width >= 1 && height >= 1);
    let w1 = width - 1;
    let h1 = height - 1;
    let mut v = webp_header(b"VP8L", 5, 5);
    v.push(0x2f);
    v.push((w1 & 0xff) as u8);
    v.push((((w1 >> 8) & 0x3f) as u8) | (((h1 & 0x03) as u8) << 6));
    v.push(((h1 >> 2) & 0xff) as u8);
    v.push(((h1 >> 10) & 0x0f) as u8);
    assert_eq!(v.len(), 25);
    v
}

fn sof0(width: u16, height: u16, seg_len: u16) -> Vec<u8> {
    let mut v = vec![0xFF, 0xC0];
    v.extend_from_slice(&seg_len.to_be_bytes());
    v.push(8); // precision
    v.extend_from_slice(&height.to_be_bytes());
    v.extend_from_slice(&width.to_be_bytes());
    if seg_len > 7 {
        v.resize(2 + seg_len as usize, 0);
    }
    v
}

#[test]
fn vp8_lossy_parses_dimensions_and_ignores_scale_bits() {
    // 高位为 scale 位，尺寸只取低 14 位。
    let bytes = vp8_lossy(640 | 0x8000, 480 | 0x4000);
    assert_eq!(image_size(&bytes), Some((640, 480, "image/webp")));
}

#[test]
fn vp8_lossy_rejects_zero_dimensions_bad_start_code_and_short_chunks() {
    assert_eq!(image_size(&vp8_lossy(0, 480)), None);
    assert_eq!(image_size(&vp8_lossy(640, 0)), None);

    let mut bad_start = vp8_lossy(640, 480);
    bad_start[24] = 0x00;
    assert_eq!(image_size(&bad_start), None);

    let mut small_chunk = webp_header(b"VP8 ", 9, 10);
    small_chunk.extend_from_slice(&[0x10, 0x00, 0x00, 0x9d, 0x01, 0x2a]);
    small_chunk.extend_from_slice(&640u16.to_le_bytes());
    small_chunk.extend_from_slice(&480u16.to_le_bytes());
    assert_eq!(image_size(&small_chunk), None);

    let full = vp8_lossy(640, 480);
    assert_eq!(image_size(&full[..24]), None);
    assert_eq!(image_size(&full[..29]), None);
}

#[test]
fn vp8l_parses_dimensions_and_minimum_size() {
    assert_eq!(image_size(&vp8l(800, 600)), Some((800, 600, "image/webp")));
    assert_eq!(image_size(&vp8l(1, 1)), Some((1, 1, "image/webp")));
    assert_eq!(image_size(&vp8l(16384, 16384)), Some((16384, 16384, "image/webp")));
}

#[test]
fn vp8l_rejects_missing_signature_short_chunk_and_truncation() {
    let mut bad_sig = vp8l(800, 600);
    bad_sig[20] = 0x2e;
    assert_eq!(image_size(&bad_sig), None);

    let mut small_chunk = webp_header(b"VP8L", 4, 5);
    small_chunk.push(0x2f);
    small_chunk.extend_from_slice(&[0x1f, 0x03, 0x95, 0x01]);
    assert_eq!(image_size(&small_chunk), None);

    let full = vp8l(800, 600);
    assert_eq!(image_size(&full[..24]), None);
}

#[test]
fn vp8x_parses_dimensions_and_rejects_short_chunk_or_truncation() {
    assert_eq!(image_size(&vp8x(1919, 1079)), Some((1920, 1080, "image/webp")));
    assert_eq!(image_size(&vp8x(0, 0)), Some((1, 1, "image/webp")));

    let mut small_chunk = webp_header(b"VP8X", 9, 10);
    small_chunk.extend_from_slice(&[0; 10]);
    assert_eq!(image_size(&small_chunk), None);

    let full = vp8x(1919, 1079);
    assert_eq!(image_size(&full[..29]), None);
}

#[test]
fn jpeg_malformed_sof_seg_len_is_not_read_as_dimensions() {
    // seg_len=4 的伪 SOF0 若未校验长度，会把后续字节误读成 500x640。
    let mut data = vec![0xFF, 0xD8];
    data.extend_from_slice(&sof0(640, 500, 4));
    assert_eq!(image_size(&data), None);

    let mut with_valid = vec![0xFF, 0xD8];
    with_valid.extend_from_slice(&sof0(640, 500, 4));
    with_valid.extend_from_slice(&sof0(320, 240, 17));
    assert_eq!(image_size(&with_valid), Some((320, 240, "image/jpeg")));
}

#[test]
fn jpeg_sof_zero_width_or_height_is_rejected_and_scan_continues() {
    let mut zero_w = vec![0xFF, 0xD8];
    zero_w.extend_from_slice(&sof0(0, 100, 17));
    assert_eq!(image_size(&zero_w), None);

    let mut zero_h = vec![0xFF, 0xD8];
    zero_h.extend_from_slice(&sof0(100, 0, 17));
    assert_eq!(image_size(&zero_h), None);

    let mut fallback = vec![0xFF, 0xD8];
    fallback.extend_from_slice(&sof0(0, 100, 17));
    fallback.extend_from_slice(&sof0(320, 240, 17));
    assert_eq!(image_size(&fallback), Some((320, 240, "image/jpeg")));
}

#[test]
fn jpeg_valid_sof_with_seg_len_at_least_7_parses() {
    let mut data = vec![0xFF, 0xD8];
    data.extend_from_slice(&sof0(1080, 1920, 17));
    assert_eq!(image_size(&data), Some((1080, 1920, "image/jpeg")));

    let mut minimal = vec![0xFF, 0xD8];
    minimal.extend_from_slice(&sof0(640, 500, 7));
    assert_eq!(image_size(&minimal), Some((640, 500, "image/jpeg")));
}

#[test]
fn non_webp_riff_is_none() {
    let mut v = Vec::new();
    v.extend_from_slice(b"RIFF");
    v.extend_from_slice(&22u32.to_le_bytes());
    v.extend_from_slice(b"WAVE");
    v.extend_from_slice(b"fmt ");
    v.extend_from_slice(&10u32.to_le_bytes());
    v.extend_from_slice(&[0; 10]);
    assert_eq!(image_size(&v), None);
}
