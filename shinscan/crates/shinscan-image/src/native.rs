//! Compact native-precision pixel storage for immutable captures.
//!
//! Keeps scanner-delivered pixels in their native `Gray8`, `Gray16`, `Rgb8`, `Rgb16`, or
//! fallback `Rgba16` layout until an active render, edit, or export expands the working
//! buffer to RGBA16. Never infers lower depth or grayscale solely from flat content:
//! narrowing requires matching [`SourceFacts`] provenance and verified lossless samples.

use rayon::prelude::*;
use serde::{Deserialize, Serialize};

use crate::wide::wide;
use crate::{Image16, SourceColorModel, SourceFacts};

/// Native storage layout of a capture's pixel buffer.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum NativePixelLayout {
    Gray8,
    Gray16,
    Rgb8,
    Rgb16,
    /// Full RGBA16 fallback (preserves non-opaque 4th/IR channels or unverified layouts).
    Rgba16,
}

impl NativePixelLayout {
    pub const fn bytes_per_pixel(self) -> usize {
        match self {
            Self::Gray8 => 1,
            Self::Gray16 => 2,
            Self::Rgb8 => 3,
            Self::Rgb16 => 6,
            Self::Rgba16 => 8,
        }
    }

    pub const fn channels(self) -> usize {
        match self {
            Self::Gray8 | Self::Gray16 => 1,
            Self::Rgb8 | Self::Rgb16 => 3,
            Self::Rgba16 => 4,
        }
    }

    pub const fn bits_per_sample(self) -> u8 {
        match self {
            Self::Gray8 | Self::Rgb8 => 8,
            Self::Gray16 | Self::Rgb16 | Self::Rgba16 => 16,
        }
    }

    pub const fn color_model(self) -> SourceColorModel {
        match self {
            Self::Gray8 | Self::Gray16 => SourceColorModel::Gray,
            Self::Rgb8 | Self::Rgb16 | Self::Rgba16 => SourceColorModel::Rgb,
        }
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::Gray8 => "Gray8",
            Self::Gray16 => "Gray16",
            Self::Rgb8 => "RGB8",
            Self::Rgb16 => "RGB16",
            Self::Rgba16 => "RGBA16",
        }
    }
}

/// Pixels converted at a time.
const PART: usize = 1 << 14;

wide! {
    /// Bits set where samples stand in the way of a smaller layout: alpha that isn't opaque,
    /// color, and more than 8 bits.
    fn unlike(rgba: &[u16]) -> [u16; 3] {
        let (mut alpha, mut color, mut fine) = (0, 0, 0);
        for p in rgba.as_chunks::<4>().0 {
            alpha |= !p[3];
            color |= (p[0] ^ p[1]) | (p[1] ^ p[2]);
            // Multiples of 257 have two equal bytes.
            fine |= ((p[0] >> 8) ^ (p[0] & 255)) | ((p[1] >> 8) ^ (p[1] & 255)) | ((p[2] >> 8) ^ (p[2] & 255));
        }
        [alpha, color, fine]
    }
}

wide! {
    /// Of samples that are multiples of 257.
    fn to_gray8(rgba: &[u16], out: &mut [u8]) {
        for (p, o) in rgba.as_chunks::<4>().0.iter().zip(out) {
            *o = p[0] as u8;
        }
    }
}

wide! {
    fn to_gray16(rgba: &[u16], out: &mut [u8]) {
        for (p, o) in rgba.as_chunks::<4>().0.iter().zip(out.as_chunks_mut::<2>().0) {
            *o = p[0].to_ne_bytes();
        }
    }
}

wide! {
    /// Of samples that are multiples of 257.
    fn to_rgb8(rgba: &[u16], out: &mut [u8]) {
        for (p, o) in rgba.as_chunks::<4>().0.iter().zip(out.as_chunks_mut::<3>().0) {
            *o = [p[0] as u8, p[1] as u8, p[2] as u8];
        }
    }
}

wide! {
    fn to_rgb16(rgba: &[u16], out: &mut [u8]) {
        for (p, o) in rgba.as_chunks::<4>().0.iter().zip(out.as_chunks_mut::<6>().0) {
            let ([a, b], [c, d], [e, f]) = (p[0].to_ne_bytes(), p[1].to_ne_bytes(), p[2].to_ne_bytes());
            *o = [a, b, c, d, e, f];
        }
    }
}

wide! {
    fn from_gray8(src: &[u8], out: &mut [u16]) {
        for (o, &g) in out.as_chunks_mut::<4>().0.iter_mut().zip(src) {
            let v = g as u16 * 257;
            *o = [v, v, v, u16::MAX];
        }
    }
}

wide! {
    fn from_gray16(src: &[u8], out: &mut [u16]) {
        for (o, g) in out.as_chunks_mut::<4>().0.iter_mut().zip(src.as_chunks::<2>().0) {
            let v = u16::from_ne_bytes(*g);
            *o = [v, v, v, u16::MAX];
        }
    }
}

wide! {
    fn from_rgb8(src: &[u8], out: &mut [u16]) {
        for (o, p) in out.as_chunks_mut::<4>().0.iter_mut().zip(src.as_chunks::<3>().0) {
            *o = [p[0] as u16 * 257, p[1] as u16 * 257, p[2] as u16 * 257, u16::MAX];
        }
    }
}

wide! {
    fn from_rgb16(src: &[u8], out: &mut [u16]) {
        for (o, p) in out.as_chunks_mut::<4>().0.iter_mut().zip(src.as_chunks::<6>().0) {
            *o = [u16::from_ne_bytes([p[0], p[1]]), u16::from_ne_bytes([p[2], p[3]]), u16::from_ne_bytes([p[4], p[5]]), u16::MAX];
        }
    }
}

impl NativePixelLayout {
    /// Expands packed pixels to RGBA16.
    fn widen(self, src: &[u8], out: &mut [u16]) {
        match self {
            Self::Gray8 => from_gray8(src, out),
            Self::Gray16 => from_gray16(src, out),
            Self::Rgb8 => from_rgb8(src, out),
            Self::Rgb16 => from_rgb16(src, out),
            Self::Rgba16 => bytemuck::cast_slice_mut(out).copy_from_slice(src),
        }
    }
}

/// `len` zeros, or `None` when there is no memory for them. The system hands out zeroed pages,
/// so nothing is written here.
fn zeroed(len: usize) -> Option<Vec<u16>> {
    if len == 0 {
        return Some(Vec::new());
    }
    let layout = std::alloc::Layout::array::<u16>(len).ok()?;
    // SAFETY: the layout isn't empty.
    let p = unsafe { std::alloc::alloc_zeroed(layout) } as *mut u16;
    // SAFETY: allocated just now by the global allocator with this very layout, and all zeros.
    (!p.is_null()).then(|| unsafe { Vec::from_raw_parts(p, len, len) })
}

/// Checked pixel count (`width * height`), rejecting zero dimensions and arithmetic overflow.
pub fn checked_pixel_count(width: u32, height: u32) -> Result<u64, String> {
    if width == 0 || height == 0 {
        return Err(format!("invalid zero image dimensions ({width}×{height})"));
    }
    (width as u64)
        .checked_mul(height as u64)
        .ok_or_else(|| format!("image dimensions overflow ({width}×{height})"))
}

/// Checked byte size for `(width, height, layout)`, guarding against `u64` and `usize` overflow.
pub fn checked_byte_len(width: u32, height: u32, layout: NativePixelLayout) -> Result<usize, String> {
    let pixels = checked_pixel_count(width, height)?;
    let bytes = pixels
        .checked_mul(layout.bytes_per_pixel() as u64)
        .ok_or_else(|| format!("image byte size overflow ({width}×{height} {})", layout.label()))?;
    usize::try_from(bytes)
        .map_err(|_| format!("image byte size exceeds addressable memory ({width}×{height} {})", layout.label()))
}

/// Checked byte size of an RGBA16 working buffer (`width * height * 8`).
pub fn checked_rgba16_bytes(width: u32, height: u32) -> Result<u64, String> {
    let pixels = checked_pixel_count(width, height)?;
    pixels
        .checked_mul(8)
        .ok_or_else(|| format!("RGBA16 byte size overflow ({width}×{height})"))
}

/// Immutable scanner-delivered or opened image retained in compact native sample layout.
///
/// 16-bit samples are stored in native endianness as tightly packed `u16` bytes (`bytemuck`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NativeImage {
    pub width: u32,
    pub height: u32,
    pub layout: NativePixelLayout,
    /// `true` for display-encoded sRGB samples, `false` for linear light (film / synthetic).
    pub srgb: bool,
    pub bytes: Vec<u8>,
}

impl NativeImage {
    pub fn size(&self) -> (u32, u32) {
        (self.width, self.height)
    }

    pub fn byte_len(&self) -> usize {
        self.bytes.len()
    }

    pub fn capacity_bytes(&self) -> usize {
        self.bytes.capacity()
    }

    pub fn row_stride(&self) -> usize {
        self.width as usize * self.layout.bytes_per_pixel()
    }

    /// Constructs a [`NativeImage`] from validated raw bytes.
    pub fn from_raw(
        width: u32,
        height: u32,
        layout: NativePixelLayout,
        srgb: bool,
        bytes: Vec<u8>,
    ) -> Result<Self, String> {
        let expected = checked_byte_len(width, height, layout)?;
        if bytes.len() != expected {
            return Err(format!(
                "native image buffer length {} != expected {} for {}×{} {}",
                bytes.len(),
                expected,
                width,
                height,
                layout.label()
            ));
        }
        Ok(Self { width, height, layout, srgb, bytes })
    }

    /// Compacts an `Image16` (RGBA16) into its reliable native layout guided by [`SourceFacts`].
    ///
    /// Never infers 8-bit or grayscale solely from flat/neutral pixel content when `facts`
    /// indicates 16-bit or RGB precision. Falls back to `Rgb16` or `Rgba16` whenever any pixel
    /// carries extra precision, color difference, or a non-opaque 4th channel.
    pub fn from_rgba16_with_facts(img: &Image16, facts: &SourceFacts) -> Self {
        let (w, h) = (img.width, img.height);
        let expected_u16 = (w as usize)
            .checked_mul(h as usize)
            .and_then(|n| n.checked_mul(4))
            .unwrap_or(usize::MAX);
        if w == 0 || h == 0 || img.data.len() != expected_u16 {
            return Self {
                width: w,
                height: h,
                layout: NativePixelLayout::Rgba16,
                srgb: img.srgb,
                bytes: bytemuck::cast_slice(&img.data).to_vec(),
            };
        }

        let want_gray = facts.color_model != SourceColorModel::Rgb;
        let want_8 = facts.bits_per_sample <= 8;

        // Verify in one pass whether alpha is uniformly opaque and whether requested
        // 8-bit / grayscale compaction is 100% lossless on every sample.
        let [alpha, color, fine] = img.data.par_chunks(PART * 4).map(unlike).reduce(|| [0; 3], |a, b| [a[0] | b[0], a[1] | b[1], a[2] | b[2]]);
        let opaque_alpha = alpha == 0;
        let exact_8 = want_8 && fine == 0;
        let exact_gray = want_gray && color == 0;

        let layout = if !opaque_alpha {
            NativePixelLayout::Rgba16
        } else if exact_gray && exact_8 {
            NativePixelLayout::Gray8
        } else if exact_gray {
            NativePixelLayout::Gray16
        } else if exact_8 {
            NativePixelLayout::Rgb8
        } else {
            NativePixelLayout::Rgb16
        };

        let n = w as usize * h as usize;
        let mut bytes = vec![0u8; n * layout.bytes_per_pixel()];
        let narrow = match layout {
            NativePixelLayout::Gray8 => to_gray8,
            NativePixelLayout::Gray16 => to_gray16,
            NativePixelLayout::Rgb8 => to_rgb8,
            NativePixelLayout::Rgb16 => to_rgb16,
            NativePixelLayout::Rgba16 => |px: &[u16], out: &mut [u8]| out.copy_from_slice(bytemuck::cast_slice(px)),
        };
        bytes.par_chunks_mut(PART * layout.bytes_per_pixel()).zip(img.data.par_chunks(PART * 4)).for_each(|(out, px)| narrow(px, out));
        Self { width: w, height: h, layout, srgb: img.srgb, bytes }
    }

    /// Expands this native image into the RGBA16 working representation with checked allocation.
    pub fn to_rgba16(&self) -> Result<Image16, String> {
        let expected = checked_byte_len(self.width, self.height, self.layout)?;
        if self.bytes.len() != expected {
            return Err(format!(
                "native image buffer length {} != expected {} for {}×{} {}",
                self.bytes.len(),
                expected,
                self.width,
                self.height,
                self.layout.label()
            ));
        }
        let pixels = checked_pixel_count(self.width, self.height)?;
        let len_u16 = usize::try_from(pixels.checked_mul(4).ok_or("RGBA16 sample count overflow")?)
            .map_err(|_| "RGBA16 sample count exceeds addressable memory".to_string())?;
        let mut data = zeroed(len_u16)
            .ok_or_else(|| format!("cannot allocate RGBA16 buffer ({}×{})", self.width, self.height))?;
        data.par_chunks_mut(PART * 4)
            .zip(self.bytes.par_chunks(PART * self.layout.bytes_per_pixel()))
            .for_each(|(out, src)| self.layout.widen(src, out));
        Ok(Image16 { width: self.width, height: self.height, data, srgb: self.srgb })
    }

    /// Reads one pixel `(x, y)` as RGBA16 without expanding the full image.
    #[inline]
    pub fn pixel_rgba16(&self, x: usize, y: usize) -> [u16; 4] {
        let idx = y * self.width as usize + x;
        match self.layout {
            NativePixelLayout::Gray8 => {
                let v = self.bytes[idx] as u16 * 257;
                [v, v, v, u16::MAX]
            }
            NativePixelLayout::Gray16 => {
                let o = idx * 2;
                let v = u16::from_ne_bytes([self.bytes[o], self.bytes[o + 1]]);
                [v, v, v, u16::MAX]
            }
            NativePixelLayout::Rgb8 => {
                let o = idx * 3;
                [
                    self.bytes[o] as u16 * 257,
                    self.bytes[o + 1] as u16 * 257,
                    self.bytes[o + 2] as u16 * 257,
                    u16::MAX,
                ]
            }
            NativePixelLayout::Rgb16 => {
                let o = idx * 6;
                [
                    u16::from_ne_bytes([self.bytes[o], self.bytes[o + 1]]),
                    u16::from_ne_bytes([self.bytes[o + 2], self.bytes[o + 3]]),
                    u16::from_ne_bytes([self.bytes[o + 4], self.bytes[o + 5]]),
                    u16::MAX,
                ]
            }
            NativePixelLayout::Rgba16 => {
                let o = idx * 8;
                [
                    u16::from_ne_bytes([self.bytes[o], self.bytes[o + 1]]),
                    u16::from_ne_bytes([self.bytes[o + 2], self.bytes[o + 3]]),
                    u16::from_ne_bytes([self.bytes[o + 4], self.bytes[o + 5]]),
                    u16::from_ne_bytes([self.bytes[o + 6], self.bytes[o + 7]]),
                ]
            }
        }
    }

    /// Computes a box-reduced RGBA16 overview directly from native pixels without
    /// materializing a full-resolution RGBA16 copy. Matches `shinscan_image::reduce`.
    pub fn reduce(&self, max: u32) -> Image16 {
        let Ok(expected) = checked_byte_len(self.width, self.height, self.layout) else {
            return Image16 { width: 0, height: 0, data: Vec::new(), srgb: self.srgb };
        };
        if self.bytes.len() != expected {
            return Image16 { width: 1, height: 1, data: vec![u16::MAX; 4], srgb: self.srgb };
        }
        let f = self.width.max(self.height).div_ceil(max.max(1)).max(1) as usize;
        if f == 1 {
            return self.to_rgba16().unwrap_or_else(|_| Image16 {
                width: 0,
                height: 0,
                data: Vec::new(),
                srgb: self.srgb,
            });
        }
        let stride = self.row_stride();
        crate::reduce_rows(self.size(), f, self.srgb, |y, row| self.layout.widen(&self.bytes[y * stride..][..stride], row))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn native_layouts_round_trip_exact_samples_and_never_narrow_flat_16bit_pages() {
        // 1. Flat white page with 16-bit RGB SourceFacts must stay Rgb16 (never narrow to Gray8/Rgb8).
        let flat = Image16 { width: 16, height: 12, data: vec![65_535; 16 * 12 * 4], srgb: true };
        let facts_rgb16 = SourceFacts::confirmed(600.0, 16, SourceColorModel::Rgb, "test");
        let n_rgb16 = NativeImage::from_rgba16_with_facts(&flat, &facts_rgb16);
        assert_eq!(n_rgb16.layout, NativePixelLayout::Rgb16);
        assert_eq!(n_rgb16.to_rgba16().unwrap().data, flat.data);

        // 2. Gray8 exact round-trip (1 byte/px).
        let mut g8_data = vec![65_535u16; 13 * 7 * 4];
        for (i, px) in g8_data.chunks_exact_mut(4).enumerate() {
            let v = ((i * 19) % 256) as u16 * 257;
            px[..3].fill(v);
        }
        let g8_img = Image16 { width: 13, height: 7, data: g8_data, srgb: true };
        let facts_g8 = SourceFacts::confirmed(300.0, 8, SourceColorModel::Gray, "test");
        let n_g8 = NativeImage::from_rgba16_with_facts(&g8_img, &facts_g8);
        assert_eq!(n_g8.layout, NativePixelLayout::Gray8);
        assert_eq!(n_g8.byte_len(), 13 * 7);
        assert_eq!(n_g8.to_rgba16().unwrap().data, g8_img.data);

        // 3. Gray16 with meaningful low bytes (2 bytes/px).
        let mut g16_data = vec![65_535u16; 11 * 9 * 4];
        for (i, px) in g16_data.chunks_exact_mut(4).enumerate() {
            let v = 1000 + (i as u16 * 37);
            px[..3].fill(v);
        }
        let g16_img = Image16 { width: 11, height: 9, data: g16_data, srgb: false };
        let facts_g16 = SourceFacts::confirmed(600.0, 16, SourceColorModel::Gray, "test");
        let n_g16 = NativeImage::from_rgba16_with_facts(&g16_img, &facts_g16);
        assert_eq!(n_g16.layout, NativePixelLayout::Gray16);
        assert!(!n_g16.srgb);
        assert_eq!(n_g16.to_rgba16().unwrap().data, g16_img.data);

        // 4. RGB8 exact round-trip (3 bytes/px).
        let mut r8_data = vec![65_535u16; 9 * 5 * 4];
        for (i, px) in r8_data.chunks_exact_mut(4).enumerate() {
            px[0] = ((i * 7) % 256) as u16 * 257;
            px[1] = ((i * 13 + 5) % 256) as u16 * 257;
            px[2] = ((i * 29 + 11) % 256) as u16 * 257;
        }
        let r8_img = Image16 { width: 9, height: 5, data: r8_data, srgb: true };
        let facts_r8 = SourceFacts::confirmed(300.0, 8, SourceColorModel::Rgb, "test");
        let n_r8 = NativeImage::from_rgba16_with_facts(&r8_img, &facts_r8);
        assert_eq!(n_r8.layout, NativePixelLayout::Rgb8);
        assert_eq!(n_r8.byte_len(), 9 * 5 * 3);
        assert_eq!(n_r8.to_rgba16().unwrap().data, r8_img.data);

        // 5. Extra / non-opaque 4th channel (e.g. IR) forces Rgba16 preservation.
        let mut ir_img = r8_img.clone();
        ir_img.data[3] = 12_345;
        let n_ir = NativeImage::from_rgba16_with_facts(&ir_img, &facts_r8);
        assert_eq!(n_ir.layout, NativePixelLayout::Rgba16);
        assert_eq!(n_ir.to_rgba16().unwrap().data, ir_img.data);
    }

    #[test]
    fn native_reduce_matches_image16_reduce_exactly() {
        let mut data = vec![65_535u16; 65 * 49 * 4];
        for (i, px) in data.chunks_exact_mut(4).enumerate() {
            px[0] = ((i * 17) % 256) as u16 * 257;
            px[1] = ((i * 31) % 256) as u16 * 257;
            px[2] = ((i * 47) % 256) as u16 * 257;
        }
        let img = Image16 { width: 65, height: 49, data, srgb: true };
        let native = NativeImage::from_rgba16_with_facts(&img, &SourceFacts::confirmed(300.0, 8, SourceColorModel::Rgb, "t"));
        assert_eq!(native.reduce(20).data, crate::reduce(&img, 20).data);
    }

    #[test]
    fn checked_arithmetic_rejects_zero_and_overflow() {
        assert!(checked_pixel_count(0, 100).is_err());
        assert!(checked_byte_len(u32::MAX, u32::MAX, NativePixelLayout::Rgba16).is_err());
        assert!(checked_rgba16_bytes(u32::MAX, u32::MAX).is_err());
        assert_eq!(checked_byte_len(4961, 7016, NativePixelLayout::Rgb8).unwrap(), 4961 * 7016 * 3);
    }
}
