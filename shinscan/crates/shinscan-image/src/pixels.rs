//! A page's pixels to read, however they are stored. What only looks at a page reads the scan in
//! its own few bytes per pixel, a row at a time, instead of a copy at the full 16 bits.

use std::sync::Arc;

use rayon::prelude::*;

use crate::{Image16, NativeImage, NativePixelLayout};

#[derive(Clone, Copy)]
pub struct Pixels<'a> {
    pub width: u32,
    pub height: u32,
    pub srgb: bool,
    store: Store<'a>,
}

#[derive(Clone, Copy)]
enum Store<'a> {
    Wide(&'a [u16]),
    Packed(NativePixelLayout, &'a [u8]),
}

impl<'a> From<&'a Image16> for Pixels<'a> {
    fn from(i: &'a Image16) -> Self {
        Self { width: i.width, height: i.height, srgb: i.srgb, store: Store::Wide(&i.data) }
    }
}

impl<'a> From<&'a NativeImage> for Pixels<'a> {
    fn from(i: &'a NativeImage) -> Self {
        Self { width: i.width, height: i.height, srgb: i.srgb, store: Store::Packed(i.layout, &i.bytes) }
    }
}

impl<'a> From<&'a Arc<Image16>> for Pixels<'a> {
    fn from(i: &'a Arc<Image16>) -> Self {
        (&**i).into()
    }
}

impl<'a> From<&'a Arc<NativeImage>> for Pixels<'a> {
    fn from(i: &'a Arc<NativeImage>) -> Self {
        (&**i).into()
    }
}

impl<'a> Pixels<'a> {
    pub fn size(&self) -> (u32, u32) {
        (self.width, self.height)
    }

    /// How many there are.
    pub fn count(&self) -> usize {
        match self.store {
            Store::Wide(data) => data.len() / 4,
            Store::Packed(layout, bytes) => bytes.len() / layout.bytes_per_pixel(),
        }
    }

    #[inline(always)]
    pub fn at(&self, x: usize, y: usize) -> [u16; 4] {
        self.nth(y * self.width as usize + x)
    }

    /// The `i`th, row after row.
    #[inline(always)]
    pub fn nth(&self, i: usize) -> [u16; 4] {
        match self.store {
            Store::Wide(data) => data[i * 4..][..4].try_into().unwrap(),
            Store::Packed(layout, bytes) => layout.pixel(bytes, i),
        }
    }

    /// `n` pixels from the `i`th on, as RGBA. `room` is only written to when they are packed.
    #[inline]
    pub fn run<'r>(&self, i: usize, n: usize, room: &'r mut Vec<u16>) -> &'r [u16]
    where
        'a: 'r,
    {
        match self.store {
            Store::Wide(data) => &data[i * 4..][..n * 4],
            Store::Packed(layout, bytes) => {
                if room.len() < n * 4 {
                    room.resize(n * 4, 0);
                }
                let each = layout.bytes_per_pixel();
                layout.widen(&bytes[i * each..][..n * each], &mut room[..n * 4]);
                &room[..n * 4]
            }
        }
    }

    /// Columns `x0..x1` of row `y` as RGBA.
    #[inline]
    pub fn row<'r>(&self, y: usize, x0: usize, x1: usize, room: &'r mut Vec<u16>) -> &'r [u16]
    where
        'a: 'r,
    {
        self.run(y * self.width as usize + x0, x1 - x0, room)
    }

    /// `n` whole rows from `y` on as RGBA, unpacked on all cores.
    pub fn rows<'r>(&self, y: usize, n: usize, room: &'r mut Vec<u16>) -> &'r [u16]
    where
        'a: 'r,
    {
        let w = self.width as usize;
        match self.store {
            Store::Wide(data) => &data[y * w * 4..][..n * w * 4],
            Store::Packed(layout, bytes) => {
                room.resize(n * w * 4, 0);
                let stride = w * layout.bytes_per_pixel();
                room.par_chunks_mut(w * 4).zip(bytes[y * stride..].par_chunks(stride)).with_min_len(16).for_each(|(out, src)| layout.widen(src, out));
                room
            }
        }
    }

    /// The samples and how they are packed, for loops that read four neighbours at a time.
    pub(crate) fn packed(&self) -> Result<&'a [u16], (NativePixelLayout, &'a [u8])> {
        match self.store {
            Store::Wide(data) => Ok(data),
            Store::Packed(layout, bytes) => Err((layout, bytes)),
        }
    }

    /// Average raw RGB (0..1) in a (2r+1)² box around (x, y), for picking the film base.
    pub fn sample(&self, x: i64, y: i64, r: i64) -> [f32; 3] {
        let mut acc = [0f64; 3];
        let mut n = 0f64;
        for yy in (y - r)..=(y + r) {
            for xx in (x - r)..=(x + r) {
                if xx < 0 || yy < 0 || xx >= self.width as i64 || yy >= self.height as i64 {
                    continue;
                }
                let p = self.at(xx as usize, yy as usize);
                for c in 0..3 {
                    acc[c] += p[c] as f64 / 65535.0;
                }
                n += 1.0;
            }
        }
        if n == 0.0 {
            return [1.0; 3];
        }
        [(acc[0] / n) as f32, (acc[1] / n) as f32, (acc[2] / n) as f32]
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::*;

    /// A turned page of colored marks on a gray lid, as a scanner delivers it.
    fn scan(gray: bool, bits: u8) -> (Image16, NativeImage) {
        let (w, h) = (620u32, 877u32);
        let (s, c) = 1.3f32.to_radians().sin_cos();
        let fine = |v: u32, i: u32| if bits == 8 { v * 257 } else { v * 257 + i % 200 };
        let data = (0..w * h).flat_map(|i| {
            let (dx, dy) = ((i % w) as f32 - 290.0, (i / w) as f32 - 420.0);
            let (x, y) = (dx * c + dy * s, dy * c - dx * s);
            let mark = x.abs() < 200.0 && y.abs() < 330.0 && (x + 200.0) % 26.0 < 9.0 && (y + 330.0) % 24.0 < 8.0;
            let p = match (x.abs() < 240.0 && y.abs() < 370.0, mark) {
                (true, true) => [40, 60 + i % 5, 150],
                (true, false) => [246, 244 - i % 3, 236],
                _ => [205, 204, 203],
            };
            let p = if gray { [p[1]; 3] } else { p };
            [fine(p[0], i) as u16, fine(p[1], i) as u16, fine(p[2], i) as u16, u16::MAX]
        }).collect();
        let img = Image16 { width: w, height: h, data, srgb: true };
        let model = if gray { SourceColorModel::Gray } else { SourceColorModel::Rgb };
        let native = NativeImage::from_rgba16_with_facts(&img, &SourceFacts::confirmed(75.0, bits, model, "test"));
        (img, native)
    }

    /// Reading the scan as it came must give the very same answers and pixels as its full copy.
    #[test]
    fn packed_pages_read_exactly_like_full_ones() {
        let dpi = 75.0;
        for (gray, bits, layout) in [(true, 8, NativePixelLayout::Gray8), (true, 16, NativePixelLayout::Gray16), (false, 8, NativePixelLayout::Rgb8), (false, 16, NativePixelLayout::Rgb16)] {
            let (wide, packed) = scan(gray, bits);
            assert_eq!(packed.layout, layout);
            let opts = PageOptions { straighten: true, crop: true, ..Default::default() };
            let fit = fit_scan(&wide, dpi, opts).0;
            assert!(fit.angle_deg.abs() > 0.5, "the page is turned: {fit:?}");
            assert_eq!(fit, fit_scan(&packed, dpi, opts).0);
            assert!(straighten(&wide, &fit).data == straighten(&packed, &fit).data);
            assert_eq!((ink(&wide), content_bounds(&wide, dpi), upright(&wide, dpi)), (ink(&packed), content_bounds(&packed, dpi), upright(&packed, dpi)));
            assert_eq!((find_items(&wide, dpi), suggest_area(&wide, dpi)), (find_items(&packed, dpi), suggest_area(&packed, dpi)));
            assert_eq!(things(&wide, dpi, &[]), things(&packed, dpi, &[]));
            let it = Item { center: [300.0, 400.0], size: [180.0, 220.0], angle_deg: 7.0 };
            assert!(cut_item(&wide, &it).data == cut_item(&packed, &it).data);
            let tone = Tone { gamma: 1.3, invert: false, ..Default::default() };
            assert!(develop_rgb16(&wide, &tone) == develop_rgb16(&packed, &tone));
            assert_eq!((histogram(&wide, &tone), auto_levels(&wide, &tone)), (histogram(&packed, &tone), auto_levels(&packed, &tone)));
            // Laid on a sheet and centered, it is packed as tightly as a finished page.
            let sheet = |px: Pixels| place_on_sheet_axes(px, (dpi, dpi), (216.0, 330.0), SheetAlign::default());
            for (from_wide, from_packed) in [(sheet((&wide).into()).1, sheet((&packed).into()).1), (centered(&wide, dpi).map(|c| c.1), centered(&packed, dpi).map(|c| c.1))] {
                let page = from_wide.expect("there is something to lay").of(&wide);
                assert!(page == from_packed.unwrap().of(&packed));
                assert_eq!(page.layout, NativeImage::compact(&page.to_rgba16().unwrap()).layout);
            }
            for q in 0..4 {
                assert!(rotate_quarters(&wide, q).data == packed.rotate_quarters(q).to_rgba16().unwrap().data);
            }
            let crop = [0.1, 0.2, 0.77, 0.9];
            assert!(crop_fraction(&wide, crop).data == packed.crop_fraction(crop).to_rgba16().unwrap().data);
            let mut turned_gray = wide.clone();
            to_gray(&mut turned_gray);
            assert!(turned_gray.data == packed.gray().unwrap().to_rgba16().unwrap().data);
        }
    }

    /// A healed spot is finer than 8 bits: the page makes room for it and nothing else changes.
    #[test]
    fn marks_on_a_packed_page_are_those_on_a_full_one() {
        let marks = [
            Mark::Stroke { points: vec![[0.3, 0.3], [0.5, 0.35]], radius: 0.02, erase: false },
            Mark::Stroke { points: vec![[0.7, 0.7]], radius: 0.03, erase: true },
            Mark::WhiteArea([[0.1, 0.5], [0.3, 0.52], [0.28, 0.6], [0.08, 0.58]]),
        ];
        for (gray, bits) in [(true, 8), (false, 8), (false, 16)] {
            let (mut wide, mut packed) = scan(gray, bits);
            for to in [0, u16::MAX] {
                burn_boxes(&mut wide, &[[0.8, 0.1, 0.95, 0.15]], to);
                burn_boxes(&mut packed, &[[0.8, 0.1, 0.95, 0.15]], to);
                assert_eq!(packed.layout.bits_per_sample(), bits, "black and white fit any page");
                assert!(packed.to_rgba16().unwrap().data == wide.data);
            }
            apply_marks(&mut wide, &marks);
            apply_marks(&mut packed, &marks);
            assert_eq!(packed.layout.bits_per_sample(), 16);
            assert!(packed.to_rgba16().unwrap().data == wide.data);
        }
    }
}
