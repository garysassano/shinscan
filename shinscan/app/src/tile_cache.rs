//! Bounded full-detail tile viewport planner, LRU decoded tile cache, generation-guarded
//! invalidation, GPU residency breakdown, and optional disposable indexed disk tile cache
//! (Stage 4: restore 1:1 full detail when zooming oversized or small-adapter scans).

use std::collections::HashMap;
use std::fs::{self, File, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use shinscan_image::{Image16, View, crc32_bytes, upload_rows, zlib_compress_fast, zlib_decompress};

/// Default tile edge in pixels (benchmarked against 256 px).
pub const DEFAULT_TILE_SIZE: u32 = 512;
/// Default CPU byte cap for the decoded tile cache (64 MiB).
pub const DEFAULT_TILE_CACHE_BYTES: u64 = 64 << 20;
/// Maximum GPU texture bytes reserved for a single full-detail viewport window (64 MiB =
/// ~8.4 megapixels of RGBA16, comfortably larger than a 4K viewport + 512 px border).
pub const MAX_DETAIL_TEX_BYTES: u64 = 64 << 20;

/// Slot discriminator so main (After) and comparison (Before) tiles never collide.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum TileSlot {
    Main = 0,
    Before = 1,
}

/// Unique key for a single decoded full-resolution tile.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct TileKey {
    pub source_rev: u64,
    pub slot: TileSlot,
    pub tile_size: u32,
    pub tx: u32,
    pub ty: u32,
}

/// Visible full-resolution pixel window + tile border to upload at 1:1 on the GPU.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DetailRegion {
    pub x: u32,
    pub y: u32,
    pub width: u32,
    pub height: u32,
    pub tile_size: u32,
    pub tx0: u32,
    pub tx1: u32,
    pub ty0: u32,
    pub ty1: u32,
}

impl DetailRegion {
    /// Texture residency in bytes (`Rgba16Uint`, 8 bytes/px).
    pub fn gpu_bytes(&self) -> u64 {
        (self.width as u64).saturating_mul(self.height as u64).saturating_mul(8)
    }

    /// True if this uploaded detail region already covers the full visible full-image rect
    /// `(vx0, vy0, vx1, vy1)`, allowing panning within the tile border with zero GPU uploads.
    pub fn contains_visible(&self, vis: [u32; 4]) -> bool {
        vis[0] >= self.x
            && vis[1] >= self.y
            && vis[2] <= self.x.saturating_add(self.width)
            && vis[3] <= self.y.saturating_add(self.height)
    }

    /// Number of tiles spanning this region.
    pub fn tile_count(&self) -> usize {
        self.tx1.saturating_sub(self.tx0) as usize * self.ty1.saturating_sub(self.ty0) as usize
    }
}

/// Computes the full-image visible pixel rectangle `[x0, y0, x1, y1]` for `draw_view` inside a
/// viewport of `viewport_px` target pixels. Returns `None` if nothing of the image is visible.
pub fn visible_image_rect(full_size: (u32, u32), viewport_px: (f32, f32), draw_view: View) -> Option<[u32; 4]> {
    if full_size.0 == 0
        || full_size.1 == 0
        || viewport_px.0 <= 0.0
        || viewport_px.1 <= 0.0
        || !draw_view.zoom.is_finite()
        || draw_view.zoom <= 0.0
    {
        return None;
    }
    let half_w = viewport_px.0 * 0.5 / draw_view.zoom;
    let half_h = viewport_px.1 * 0.5 / draw_view.zoom;
    // Pad by 1 full-res pixel on each side so bilinear taps at viewport edges stay inside the
    // uploaded detail window.
    let x0 = (draw_view.center[0] - half_w - 1.0).floor().max(0.0) as u32;
    let y0 = (draw_view.center[1] - half_h - 1.0).floor().max(0.0) as u32;
    let x1 = (draw_view.center[0] + half_w + 1.0).ceil().clamp(0.0, full_size.0 as f32) as u32;
    let y1 = (draw_view.center[1] + half_h + 1.0).ceil().clamp(0.0, full_size.1 as f32) as u32;
    if x1 <= x0 || y1 <= y0 {
        return None;
    }
    Some([x0, y0, x1, y1])
}

/// Plans a 1:1 full-resolution tile-aligned detail region when zoomed to `>= 1.0` on an image
/// whose overview GPU texture was box-reduced (`full_size != overview_tex_size`).
///
/// Returns `None` when:
/// - `draw_view.zoom < 1.0` (Fit / zoomed-out stays on the overview texture),
/// - `full_size == overview_tex_size` (the overview texture already holds 1:1 full pixels), or
/// - the visible full-image span itself exceeds `max_dim` or `max_detail_bytes` (falls back to
///   the overview texture rather than clipping visible image area to backdrop).
pub fn plan_detail_viewport(
    full_size: (u32, u32),
    overview_tex_size: (u32, u32),
    viewport_px: (f32, f32),
    draw_view: View,
    tile_size: u32,
    border_tiles: u32,
    max_dim: u32,
    max_detail_bytes: u64,
) -> Option<DetailRegion> {
    if draw_view.zoom < 1.0 || full_size == overview_tex_size {
        return None;
    }
    let tile_size = tile_size.max(64);
    let max_dim = max_dim.max(64);
    let vis = visible_image_rect(full_size, viewport_px, draw_view)?;
    let vis_w = vis[2] - vis[0];
    let vis_h = vis[3] - vis[1];
    // Never clip visible image content on tiny adapters or giant monitors: fall back to overview.
    if vis_w > max_dim
        || vis_h > max_dim
        || (vis_w as u64).saturating_mul(vis_h as u64).saturating_mul(8) > max_detail_bytes
    {
        return None;
    }
    let grid_w = full_size.0.div_ceil(tile_size);
    let grid_h = full_size.1.div_ceil(tile_size);
    let base_tx0 = vis[0] / tile_size;
    let base_ty0 = vis[1] / tile_size;
    let base_tx1 = vis[2].div_ceil(tile_size).min(grid_w);
    let base_ty1 = vis[3].div_ceil(tile_size).min(grid_h);

    // Try requested border first, then shrink border down to 0 if needed to respect limits.
    for b in (0..=border_tiles).rev() {
        let tx0 = base_tx0.saturating_sub(b);
        let ty0 = base_ty0.saturating_sub(b);
        let tx1 = base_tx1.saturating_add(b).min(grid_w);
        let ty1 = base_ty1.saturating_add(b).min(grid_h);
        let x = tx0 * tile_size;
        let y = ty0 * tile_size;
        let x1 = (tx1 * tile_size).min(full_size.0);
        let y1 = (ty1 * tile_size).min(full_size.1);
        let w = x1.saturating_sub(x);
        let h = y1.saturating_sub(y);
        if w > 0
            && h > 0
            && w <= max_dim
            && h <= max_dim
            && (w as u64).saturating_mul(h as u64).saturating_mul(8) <= max_detail_bytes
        {
            return Some(DetailRegion { x, y, width: w, height: h, tile_size, tx0, tx1, ty0, ty1 });
        }
    }

    // Tile-aligned rounding exceeded limits while raw visible rect fits: use exact visible rect.
    Some(DetailRegion {
        x: vis[0],
        y: vis[1],
        width: vis_w,
        height: vis_h,
        tile_size,
        tx0: base_tx0,
        tx1: base_tx1,
        ty0: base_ty0,
        ty1: base_ty1,
    })
}

/// Converts a full-resolution `draw_view` (already including any Embed sheet or Split offset)
/// into texel coordinates of the uploaded 1:1 `DetailRegion`.
pub fn detail_view_for_region(draw_view: View, region: DetailRegion) -> View {
    View {
        center: [draw_view.center[0] - region.x as f32, draw_view.center[1] - region.y as f32],
        zoom: draw_view.zoom,
    }
}

/// Monotonic generation guard used to discard late/stale tile work after a pan, edit,
/// rotation, or page change.
#[derive(Debug, Default)]
pub struct TileGeneration {
    epoch: AtomicU64,
}

impl TileGeneration {
    pub fn new() -> Self {
        Self { epoch: AtomicU64::new(1) }
    }

    pub fn current(&self) -> u64 {
        self.epoch.load(Ordering::Acquire)
    }

    pub fn bump(&self) -> u64 {
        self.epoch.fetch_add(1, Ordering::AcqRel) + 1
    }

    pub fn is_current(&self, token: u64) -> bool {
        self.current() == token
    }
}

/// Decoded full-resolution tile payload. Exact-white tiles (`R=G=B=65535`) take zero pixel bytes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TilePixels {
    /// Every pixel in the tile is exact white (`[65535, 65535, 65535, 65535]`).
    White { width: u32, height: u32 },
    /// Packed RGBA16 samples (`width * height * 4` `u16`s).
    Rgba16 { width: u32, height: u32, data: Arc<[u16]> },
}

impl TilePixels {
    pub fn byte_cost(&self) -> u64 {
        match self {
            TilePixels::White { .. } => 0,
            TilePixels::Rgba16 { data, .. } => (data.len() as u64).saturating_mul(2),
        }
    }

    pub fn size(&self) -> (u32, u32) {
        match self {
            TilePixels::White { width, height } | TilePixels::Rgba16 { width, height, .. } => (*width, *height),
        }
    }

    /// Extracts tile `(tx, ty)` from a resident `Image16`, omitting exact-white tiles.
    pub fn extract_from_image(img: &Image16, tile_size: u32, tx: u32, ty: u32) -> Self {
        let x0 = tx.saturating_mul(tile_size).min(img.width);
        let y0 = ty.saturating_mul(tile_size).min(img.height);
        let tw = tile_size.min(img.width.saturating_sub(x0));
        let th = tile_size.min(img.height.saturating_sub(y0));
        if tw == 0 || th == 0 {
            return TilePixels::White { width: tw, height: th };
        }
        let img_w = img.width as usize;
        let tw_us = tw as usize;
        let th_us = th as usize;
        // Fast check for exact white before allocating (common on document margins & blanks).
        let mut all_white = true;
        'white: for row in 0..th_us {
            let off = ((y0 as usize + row) * img_w + x0 as usize) * 4;
            let slice = &img.data[off..off + tw_us * 4];
            for px in slice.chunks_exact(4) {
                if px[0] != 65_535 || px[1] != 65_535 || px[2] != 65_535 {
                    all_white = false;
                    break 'white;
                }
            }
        }
        if all_white {
            return TilePixels::White { width: tw, height: th };
        }
        let mut buf = vec![0u16; tw_us * th_us * 4];
        for row in 0..th_us {
            let src_off = ((y0 as usize + row) * img_w + x0 as usize) * 4;
            let dst_off = row * tw_us * 4;
            buf[dst_off..dst_off + tw_us * 4].copy_from_slice(&img.data[src_off..src_off + tw_us * 4]);
        }
        TilePixels::Rgba16 { width: tw, height: th, data: Arc::from(buf) }
    }
}

struct CacheEntry {
    pixels: TilePixels,
    bytes: u64,
    last_used: u64,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct TileCacheStats {
    pub hits: u64,
    pub misses: u64,
    pub evictions: u64,
    pub white_omitted: u64,
    pub stale_discards: u64,
    pub resident_bytes: u64,
    pub peak_bytes: u64,
    pub entry_count: usize,
    pub disk_writes_bytes: u64,
    pub disk_reads_bytes: u64,
    pub disk_corrupt_recoveries: u64,
}

/// Byte-limited LRU decoded tile cache with exact-white omission and generation-guarded inserts.
pub struct TileCache {
    max_bytes: u64,
    tick: u64,
    entries: HashMap<TileKey, CacheEntry>,
    stats: TileCacheStats,
}

impl TileCache {
    pub fn new(max_bytes: u64) -> Self {
        Self {
            max_bytes: max_bytes.max(1 << 20), // floor at 1 MiB unless explicitly overridden via new_exact
            tick: 0,
            entries: HashMap::new(),
            stats: TileCacheStats::default(),
        }
    }

    /// Constructor allowing arbitrarily small byte limits for deterministic eviction tests.
    pub fn new_exact(max_bytes: u64) -> Self {
        Self { max_bytes, tick: 0, entries: HashMap::new(), stats: TileCacheStats::default() }
    }

    pub fn stats(&self) -> TileCacheStats {
        TileCacheStats { entry_count: self.entries.len(), ..self.stats }
    }

    pub fn max_bytes(&self) -> u64 {
        self.max_bytes
    }

    /// Invalidates all tiles belonging to a slot when its source revision changes.
    pub fn invalidate_slot_except(&mut self, slot: TileSlot, keep_rev: u64) {
        let mut freed = 0u64;
        self.entries.retain(|k, v| {
            let keep = k.slot != slot || k.source_rev == keep_rev;
            if !keep {
                freed = freed.saturating_add(v.bytes);
            }
            keep
        });
        self.stats.resident_bytes = self.stats.resident_bytes.saturating_sub(freed);
    }

    pub fn clear(&mut self) {
        self.entries.clear();
        self.stats.resident_bytes = 0;
    }

    fn next_tick(&mut self) -> u64 {
        self.tick = self.tick.wrapping_add(1);
        self.tick
    }

    /// Inserts a tile only if `token` still matches `epoch`; stale late completions are discarded.
    pub fn insert_if_current(&mut self, epoch: &TileGeneration, token: u64, key: TileKey, pixels: TilePixels) -> bool {
        if !epoch.is_current(token) {
            self.stats.stale_discards += 1;
            return false;
        }
        self.insert(key, pixels);
        true
    }

    pub fn insert(&mut self, key: TileKey, pixels: TilePixels) {
        if let Some(old) = self.entries.remove(&key) {
            self.stats.resident_bytes = self.stats.resident_bytes.saturating_sub(old.bytes);
        }
        let bytes = pixels.byte_cost();
        if bytes == 0 {
            self.stats.white_omitted += 1;
        }
        // If a single tile exceeds the entire cache cap, don't store it in the cache.
        if bytes > self.max_bytes {
            return;
        }
        self.evict_to_fit(bytes);
        let tick = self.next_tick();
        self.entries.insert(key, CacheEntry { pixels, bytes, last_used: tick });
        self.stats.resident_bytes = self.stats.resident_bytes.saturating_add(bytes);
        if self.stats.resident_bytes > self.stats.peak_bytes {
            self.stats.peak_bytes = self.stats.resident_bytes;
        }
    }

    fn evict_to_fit(&mut self, needed: u64) {
        while self.stats.resident_bytes.saturating_add(needed) > self.max_bytes {
            let victim = self
                .entries
                .iter()
                .filter(|(_, e)| e.bytes > 0)
                .min_by_key(|(_, e)| e.last_used)
                .map(|(k, _)| *k);
            let Some(k) = victim else {
                break;
            };
            if let Some(e) = self.entries.remove(&k) {
                self.stats.resident_bytes = self.stats.resident_bytes.saturating_sub(e.bytes);
                self.stats.evictions += 1;
            }
        }
    }

    /// Gets a tile from cache or extracts it from `img` on miss.
    pub fn get_or_extract(
        &mut self,
        img: &Image16,
        source_rev: u64,
        slot: TileSlot,
        tile_size: u32,
        tx: u32,
        ty: u32,
    ) -> TilePixels {
        let key = TileKey { source_rev, slot, tile_size, tx, ty };
        let tick = self.next_tick();
        if let Some(e) = self.entries.get_mut(&key) {
            e.last_used = tick;
            self.stats.hits += 1;
            return e.pixels.clone();
        }
        self.stats.misses += 1;
        let pixels = TilePixels::extract_from_image(img, tile_size, tx, ty);
        self.insert(key, pixels.clone());
        pixels
    }

    /// Assembles the full-resolution RGBA16 pixel buffer for `region` from cached tiles,
    /// extracting only missing tiles from `img`. Returns `region.width * region.height * 4` u16s.
    pub fn assemble_region(
        &mut self,
        img: &Image16,
        source_rev: u64,
        slot: TileSlot,
        region: &DetailRegion,
    ) -> Vec<u16> {
        let rw = region.width as usize;
        let rh = region.height as usize;
        let mut out = vec![65_535u16; rw * rh * 4];
        let ts = region.tile_size;
        for ty in region.ty0..region.ty1 {
            let tile_y0 = ty * ts;
            let copy_y0 = tile_y0.max(region.y);
            let copy_y1 = (tile_y0 + ts).min(region.y + region.height).min(img.height);
            if copy_y1 <= copy_y0 {
                continue;
            }
            for tx in region.tx0..region.tx1 {
                let tile_x0 = tx * ts;
                let copy_x0 = tile_x0.max(region.x);
                let copy_x1 = (tile_x0 + ts).min(region.x + region.width).min(img.width);
                if copy_x1 <= copy_x0 {
                    continue;
                }
                let tile = self.get_or_extract(img, source_rev, slot, ts, tx, ty);
                match tile {
                    TilePixels::White { .. } => {
                        // `out` is already initialized to exact white (65535).
                    }
                    TilePixels::Rgba16 { width: tw, data, .. } => {
                        let tw = tw as usize;
                        let src_x = (copy_x0 - tile_x0) as usize;
                        let dst_x = (copy_x0 - region.x) as usize;
                        let cols = (copy_x1 - copy_x0) as usize;
                        for y in copy_y0..copy_y1 {
                            let sy = (y - tile_y0) as usize;
                            let dy = (y - region.y) as usize;
                            let src_off = (sy * tw + src_x) * 4;
                            let dst_off = (dy * rw + dst_x) * 4;
                            out[dst_off..dst_off + cols * 4]
                                .copy_from_slice(&data[src_off..src_off + cols * 4]);
                        }
                    }
                }
            }
        }
        out
    }
}

/// Separate GPU residency accounting across overviews, 1:1 detail windows, staging uploads,
/// thumbnails, and in-flight buffers.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct GpuResidencyBreakdown {
    pub main_overview_bytes: u64,
    pub main_detail_bytes: u64,
    pub before_overview_bytes: u64,
    pub before_detail_bytes: u64,
    pub staging_chunk_bytes: u64,
    pub thumbnails_bytes: u64,
    pub in_flight_bytes: u64,
}

impl GpuResidencyBreakdown {
    /// Resident GPU scan textures (overview + active 1:1 detail windows for both slots).
    pub fn scan_texture_bytes(&self) -> u64 {
        self.main_overview_bytes
            .saturating_add(self.main_detail_bytes)
            .saturating_add(self.before_overview_bytes)
            .saturating_add(self.before_detail_bytes)
    }

    /// Total estimated GPU + staging residency including thumbnails and in-flight uploads.
    pub fn total_bytes(&self) -> u64 {
        self.scan_texture_bytes()
            .saturating_add(self.staging_chunk_bytes)
            .saturating_add(self.thumbnails_bytes)
            .saturating_add(self.in_flight_bytes)
    }

    /// Computes staging upload chunk size (at most ~64 MiB) for uploading a texture of width `w`.
    pub fn staging_for_width(w: u32, h: u32) -> u64 {
        if w == 0 || h == 0 {
            return 0;
        }
        let rows = upload_rows(w).min(h);
        (rows as u64).saturating_mul(w as u64).saturating_mul(8)
    }
}

// =============================================================================
// Disposable Indexed Disk Tile Cache (experiment & recovery-tested implementation)
// =============================================================================

const DISK_CACHE_MAGIC: &[u8; 8] = b"SSTC0001";
const ENTRY_FLAG_WHITE: u8 = 1;

/// Encoding strategy for the optional disposable indexed disk tile cache.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TileDiskCodec {
    Raw = 0,
    Flate1 = 1,
    ShuffleDeltaFlate1 = 2,
}

impl TileDiskCodec {
    pub fn label(self) -> &'static str {
        match self {
            TileDiskCodec::Raw => "raw",
            TileDiskCodec::Flate1 => "flate1",
            TileDiskCodec::ShuffleDeltaFlate1 => "shuffle_delta_flate1",
        }
    }
}

/// Reversible 16-bit byte-shuffle + horizontal delta encoding for RGBA16 tiles.
/// Splits each `u16` sample into high-byte plane followed by low-byte plane and applies
/// wrapping horizontal byte differencing within each plane.
pub fn encode_shuffle_delta16(samples: &[u16]) -> Vec<u8> {
    let n = samples.len();
    let mut out = vec![0u8; n * 2];
    let (hi_plane, lo_plane) = out.split_at_mut(n);
    let mut prev_hi = 0u8;
    let mut prev_lo = 0u8;
    for (i, &s) in samples.iter().enumerate() {
        let hi = (s >> 8) as u8;
        let lo = s as u8;
        hi_plane[i] = hi.wrapping_sub(prev_hi);
        lo_plane[i] = lo.wrapping_sub(prev_lo);
        prev_hi = hi;
        prev_lo = lo;
    }
    out
}

/// Exact inverse of [`encode_shuffle_delta16`].
pub fn decode_shuffle_delta16(bytes: &[u8]) -> Result<Vec<u16>, String> {
    if bytes.len() % 2 != 0 {
        return Err("odd byte count in shuffle-delta16 payload".into());
    }
    let n = bytes.len() / 2;
    let (hi_plane, lo_plane) = bytes.split_at(n);
    let mut out = vec![0u16; n];
    let mut prev_hi = 0u8;
    let mut prev_lo = 0u8;
    for i in 0..n {
        prev_hi = prev_hi.wrapping_add(hi_plane[i]);
        prev_lo = prev_lo.wrapping_add(lo_plane[i]);
        out[i] = ((prev_hi as u16) << 8) | (prev_lo as u16);
    }
    Ok(out)
}

#[derive(Clone, Copy, Debug)]
struct DiskTileIndexEntry {
    offset: u64,
    len: u32,
    crc32: u32,
    width: u16,
    height: u16,
    flags: u8,
}

/// Disposable, CRC32-validated, size-bounded indexed tile cache stored on disk.
/// Disabled by default in production unless benchmarked faster than direct master reads.
pub struct DiskTileCache {
    path: PathBuf,
    source_rev: u64,
    width: u32,
    height: u32,
    tile_size: u32,
    codec: TileDiskCodec,
    grid_w: u32,
    grid_h: u32,
    index: Vec<DiskTileIndexEntry>,
    bytes_written: u64,
    bytes_read: u64,
}

impl DiskTileCache {
    /// Builds a disposable indexed tile file for `img`, respecting `max_disk_bytes`.
    pub fn create(
        path: impl AsRef<Path>,
        img: &Image16,
        source_rev: u64,
        tile_size: u32,
        codec: TileDiskCodec,
        max_disk_bytes: u64,
    ) -> Result<Self, String> {
        let path = path.as_ref().to_path_buf();
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).map_err(|e| format!("{}: {e}", parent.display()))?;
        }
        let grid_w = img.width.div_ceil(tile_size);
        let grid_h = img.height.div_ceil(tile_size);
        let n_tiles = (grid_w as usize).checked_mul(grid_h as usize).ok_or("tile grid overflow")?;

        let mut file = OpenOptions::new()
            .create(true)
            .truncate(true)
            .read(true)
            .write(true)
            .open(&path)
            .map_err(|e| format!("{}: {e}", path.display()))?;

        // Header: 8 magic + 8 rev + 4 w + 4 h + 4 tile_size + 1 codec + 3 pad = 32 bytes.
        let mut header = [0u8; 32];
        header[0..8].copy_from_slice(DISK_CACHE_MAGIC);
        header[8..16].copy_from_slice(&source_rev.to_le_bytes());
        header[16..20].copy_from_slice(&img.width.to_le_bytes());
        header[20..24].copy_from_slice(&img.height.to_le_bytes());
        header[24..28].copy_from_slice(&tile_size.to_le_bytes());
        header[28] = codec as u8;
        file.write_all(&header).map_err(|e| e.to_string())?;
        let mut cursor = header.len() as u64;

        let mut index = Vec::with_capacity(n_tiles);
        for ty in 0..grid_h {
            for tx in 0..grid_w {
                let tile = TilePixels::extract_from_image(img, tile_size, tx, ty);
                match tile {
                    TilePixels::White { width, height } => {
                        index.push(DiskTileIndexEntry {
                            offset: cursor,
                            len: 0,
                            crc32: 0,
                            width: width as u16,
                            height: height as u16,
                            flags: ENTRY_FLAG_WHITE,
                        });
                    }
                    TilePixels::Rgba16 { width, height, data } => {
                        let payload = match codec {
                            TileDiskCodec::Raw => bytemuck::cast_slice(&data).to_vec(),
                            TileDiskCodec::Flate1 => zlib_compress_fast(bytemuck::cast_slice(&data))?,
                            TileDiskCodec::ShuffleDeltaFlate1 => {
                                let shuffled = encode_shuffle_delta16(&data);
                                zlib_compress_fast(&shuffled)?
                            }
                        };
                        let next_total = cursor.saturating_add(payload.len() as u64);
                        if next_total > max_disk_bytes {
                            let _ = fs::remove_file(&path);
                            return Err(format!(
                                "tile cache size {} exceeds cap {}",
                                next_total, max_disk_bytes
                            ));
                        }
                        let crc32 = crc32_bytes(&payload);
                        file.write_all(&payload).map_err(|e| e.to_string())?;
                        index.push(DiskTileIndexEntry {
                            offset: cursor,
                            len: payload.len() as u32,
                            crc32,
                            width: width as u16,
                            height: height as u16,
                            flags: 0,
                        });
                        cursor = next_total;
                    }
                }
            }
        }
        file.flush().map_err(|e| e.to_string())?;
        Ok(Self {
            path,
            source_rev,
            width: img.width,
            height: img.height,
            tile_size,
            codec,
            grid_w,
            grid_h,
            index,
            bytes_written: cursor,
            bytes_read: 0,
        })
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn bytes_written(&self) -> u64 {
        self.bytes_written
    }

    pub fn bytes_read(&self) -> u64 {
        self.bytes_read
    }

    /// Reads and CRC32-validates a single tile. Returns `Err` on revision mismatch, missing file,
    /// truncation, or bit-flip corruption so callers can recover cleanly from the master.
    pub fn read_tile(&mut self, expected_rev: u64, tx: u32, ty: u32) -> Result<TilePixels, String> {
        if expected_rev != self.source_rev {
            return Err("tile cache invalidated by revision change".into());
        }
        if tx >= self.grid_w || ty >= self.grid_h {
            return Err("tile coordinates out of bounds".into());
        }
        let entry = self.index[(ty * self.grid_w + tx) as usize];
        if (entry.flags & ENTRY_FLAG_WHITE) != 0 {
            return Ok(TilePixels::White { width: entry.width as u32, height: entry.height as u32 });
        }
        let mut f = File::open(&self.path).map_err(|e| e.to_string())?;
        let mut hdr = [0u8; 32];
        f.read_exact(&mut hdr).map_err(|e| e.to_string())?;
        if &hdr[0..8] != DISK_CACHE_MAGIC {
            return Err("corrupt tile cache header magic".into());
        }
        let file_rev = u64::from_le_bytes(hdr[8..16].try_into().unwrap());
        let file_w = u32::from_le_bytes(hdr[16..20].try_into().unwrap());
        let file_h = u32::from_le_bytes(hdr[20..24].try_into().unwrap());
        if file_rev != expected_rev || file_w != self.width || file_h != self.height {
            return Err("tile cache header mismatch".into());
        }
        f.seek(SeekFrom::Start(entry.offset)).map_err(|e| e.to_string())?;
        let mut payload = vec![0u8; entry.len as usize];
        f.read_exact(&mut payload).map_err(|e| e.to_string())?;
        self.bytes_read = self.bytes_read.saturating_add(payload.len() as u64);
        let actual_crc = crc32_bytes(&payload);
        if actual_crc != entry.crc32 {
            return Err(format!(
                "tile ({tx},{ty}) CRC32 mismatch: expected {:08x}, got {:08x}",
                entry.crc32, actual_crc
            ));
        }
        let expected_samples = entry.width as usize * entry.height as usize * 4;
        let samples: Vec<u16> = match self.codec {
            TileDiskCodec::Raw => {
                if payload.len() != expected_samples * 2 {
                    return Err("corrupt raw tile byte length".into());
                }
                bytemuck::cast_slice(&payload).to_vec()
            }
            TileDiskCodec::Flate1 => {
                let raw = zlib_decompress(&payload, expected_samples * 2)?;
                if raw.len() != expected_samples * 2 {
                    return Err("corrupt flate tile decoded length".into());
                }
                bytemuck::cast_slice(&raw).to_vec()
            }
            TileDiskCodec::ShuffleDeltaFlate1 => {
                let shuffled = zlib_decompress(&payload, expected_samples * 2)?;
                let decoded = decode_shuffle_delta16(&shuffled)?;
                if decoded.len() != expected_samples {
                    return Err("corrupt shuffle-delta tile decoded length".into());
                }
                decoded
            }
        };
        Ok(TilePixels::Rgba16 {
            width: entry.width as u32,
            height: entry.height as u32,
            data: Arc::from(samples),
        })
    }

    /// Reads tile `(tx, ty)` from disk, falling back to `master` on any corruption or
    /// invalidation and returning `(pixels, recovered_from_master)`.
    pub fn read_or_recover(&mut self, expected_rev: u64, tx: u32, ty: u32, master: &Image16) -> (TilePixels, bool) {
        match self.read_tile(expected_rev, tx, ty) {
            Ok(tile) => (tile, false),
            Err(_) => (TilePixels::extract_from_image(master, self.tile_size, tx, ty), true),
        }
    }
}

impl Drop for DiskTileCache {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.path);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn synthetic_pattern_image(w: u32, h: u32) -> Image16 {
        let mut data = vec![65_535u16; w as usize * h as usize * 4];
        for y in 0..h as usize {
            for x in 0..w as usize {
                // Leave top-right quadrant exact white to exercise exact-white tile omission.
                if x >= w as usize / 2 && y < h as usize / 2 {
                    continue;
                }
                let i = (y * w as usize + x) * 4;
                data[i] = ((x * 53 + y * 17) & 0xFFFF) as u16;
                data[i + 1] = ((x * 29 + y * 97) & 0xFFFF) as u16;
                data[i + 2] = ((x * 11 + y * 211) & 0xFFFF) as u16;
                data[i + 3] = 65_535;
            }
        }
        Image16 { width: w, height: h, data, srgb: true }
    }

    #[test]
    fn detail_viewport_restores_exact_1_to_1_pixels_and_preserves_coordinate_mapping() {
        let img = synthetic_pattern_image(2401, 1803); // odd dimensions
        let full = img.size();
        let overview = (1201, 902); // simulated factor=2 reduced overview
        let viewport = (800.0, 600.0);

        // At Fit (zoom < 1.0), stay on overview.
        let fit = View::fit(full, viewport);
        assert!(fit.zoom < 1.0);
        assert!(plan_detail_viewport(full, overview, viewport, fit, 512, 1, 16_384, MAX_DETAIL_TEX_BYTES).is_none());

        // At 1:1 (zoom == 1.0), plan full-res tiled detail region and verify every single pixel
        // matches the CPU reference at the exact full-image coordinates.
        let view_1to1 = View { center: [1100.25, 850.5], zoom: 1.0 };
        let region = plan_detail_viewport(full, overview, viewport, view_1to1, 512, 1, 16_384, MAX_DETAIL_TEX_BYTES)
            .expect("1:1 on reduced overview must engage full-detail viewport");
        let mut cache = TileCache::new(DEFAULT_TILE_CACHE_BYTES);
        let assembled = cache.assemble_region(&img, 7, TileSlot::Main, &region);

        // Verify exact 1:1 pixel identity across the entire assembled detail texture.
        for dy in 0..region.height as usize {
            for dx in 0..region.width as usize {
                let fx = region.x as usize + dx;
                let fy = region.y as usize + dy;
                let ref_px = &img.data[(fy * full.0 as usize + fx) * 4..][..4];
                let det_px = &assembled[(dy * region.width as usize + dx) * 4..][..4];
                assert_eq!(det_px, ref_px, "mismatch at full pixel ({fx},{fy})");
            }
        }

        // Verify cursor / crop / brush / redaction / Embed / Split mapping:
        // Screen pixel `local` maps in `view.wgsl` to:
        //   ip_detail = detail_view.center + (local - viewport * 0.5) / detail_view.zoom
        // Adding region origin (region.x, region.y) must equal full-image `ip_full` identically!
        let embed_offset = [142.5f32, 98.25f32];
        let draw_view = View {
            center: [view_1to1.center[0] - embed_offset[0], view_1to1.center[1] - embed_offset[1]],
            zoom: 1.0,
        };
        let embed_region = plan_detail_viewport(full, overview, viewport, draw_view, 512, 1, 16_384, MAX_DETAIL_TEX_BYTES).unwrap();
        let detail_view = detail_view_for_region(draw_view, embed_region);
        for &(lx, ly) in &[(0.0f32, 0.0f32), (400.0, 300.0), (799.0, 599.0), (123.5, 456.25)] {
            let ip_full_x = draw_view.center[0] + (lx - viewport.0 * 0.5) / draw_view.zoom;
            let ip_full_y = draw_view.center[1] + (ly - viewport.1 * 0.5) / draw_view.zoom;
            let ip_det_x = detail_view.center[0] + (lx - viewport.0 * 0.5) / detail_view.zoom;
            let ip_det_y = detail_view.center[1] + (ly - viewport.1 * 0.5) / detail_view.zoom;
            assert!((ip_det_x + embed_region.x as f32 - ip_full_x).abs() < 1e-4);
            assert!((ip_det_y + embed_region.y as f32 - ip_full_y).abs() < 1e-4);
        }

        // Verify panning within the 1-tile border needs ZERO re-uploads.
        let panned = View { center: [view_1to1.center[0] + 120.0, view_1to1.center[1] - 90.0], zoom: 1.0 };
        let vis_panned = visible_image_rect(full, viewport, panned).unwrap();
        assert!(region.contains_visible(vis_panned), "small pan must stay inside 1-tile border");
    }

    #[test]
    fn tile_cache_enforces_byte_budget_omits_exact_white_and_discards_stale_generations() {
        let img = synthetic_pattern_image(1024, 1024);
        // One 256x256 RGBA16 tile = 256 * 256 * 8 = 524,288 bytes (0.5 MiB).
        // Set budget to 2 tiles (1 MiB) to force deterministic LRU eviction.
        let tile_bytes = 256u64 * 256 * 8;
        let mut cache = TileCache::new_exact(tile_bytes * 2);
        let epoch = TileGeneration::new();

        // Top-right tile (tx=2, ty=0) is exact white -> 0 resident bytes!
        let white_tile = cache.get_or_extract(&img, 1, TileSlot::Main, 256, 2, 0);
        assert!(matches!(white_tile, TilePixels::White { .. }));
        assert_eq!(cache.stats().resident_bytes, 0);
        assert_eq!(cache.stats().white_omitted, 1);

        // Load 4 non-white tiles -> resident_bytes must never exceed 2 tiles and evictions >= 2.
        for (tx, ty) in [(0, 0), (1, 0), (0, 2), (1, 2)] {
            let _ = cache.get_or_extract(&img, 1, TileSlot::Main, 256, tx, ty);
            assert!(cache.stats().resident_bytes <= tile_bytes * 2);
        }
        assert!(cache.stats().evictions >= 2);
        assert!(cache.stats().peak_bytes <= tile_bytes * 2);

        // Generation guard: bump generation (simulating pan/edit/rotation/page switch) and ensure
        // late worker completion with old token is discarded.
        let old_token = epoch.current();
        let _new_token = epoch.bump();
        let late_key = TileKey { source_rev: 1, slot: TileSlot::Main, tile_size: 256, tx: 0, ty: 3 };
        let late_px = TilePixels::extract_from_image(&img, 256, 0, 3);
        assert!(!cache.insert_if_current(&epoch, old_token, late_key, late_px));
        assert_eq!(cache.stats().stale_discards, 1);
    }

    #[test]
    fn small_adapter_caps_detail_region_and_falls_back_cleanly() {
        let full = (9921, 14031); // 1200 dpi A4
        let overview = (1985, 2807);
        // 2048px small adapter with 1200x840 viewport at 1:1 -> fits within 2048 max_dim!
        let r_ok = plan_detail_viewport(
            full,
            overview,
            (1200.0, 840.0),
            View { center: [4000.0, 6000.0], zoom: 1.0 },
            256,
            1,
            2048,
            MAX_DETAIL_TEX_BYTES,
        )
        .expect("1200x840 fits on 2048 adapter");
        assert!(r_ok.width <= 2048 && r_ok.height <= 2048);

        // 2400x1600 viewport at 1:1 on a 2048 max_dim adapter -> safely returns None (overview fallback)
        // instead of clipping visible pixels to backdrop!
        let r_clip = plan_detail_viewport(
            full,
            overview,
            (2400.0, 1600.0),
            View { center: [4000.0, 6000.0], zoom: 1.0 },
            256,
            1,
            2048,
            MAX_DETAIL_TEX_BYTES,
        );
        assert!(r_clip.is_none());
    }

    #[test]
    fn disk_tile_cache_validates_all_codecs_recovers_from_corruption_and_invalidates_on_rev() {
        let img = synthetic_pattern_image(700, 600);
        let dir = std::env::temp_dir().join(format!("shinscan-tilecache-test-{}", std::process::id()));
        let _ = fs::create_dir_all(&dir);

        for codec in [TileDiskCodec::Raw, TileDiskCodec::Flate1, TileDiskCodec::ShuffleDeltaFlate1] {
            let p = dir.join(format!("tiles-{}.sstc", codec.label()));
            let mut dc = DiskTileCache::create(&p, &img, 42, 256, codec, 64 << 20).unwrap();
            // Verify every tile round-trips bit-for-bit identically.
            for ty in 0..3 {
                for tx in 0..3 {
                    let expected = TilePixels::extract_from_image(&img, 256, tx, ty);
                    let got = dc.read_tile(42, tx, ty).unwrap();
                    assert_eq!(got, expected, "codec {} tile ({tx},{ty}) mismatch", codec.label());
                }
            }
            // Revision change invalidates cleanly.
            assert!(dc.read_tile(43, 0, 0).is_err());

            // Corrupt a payload byte in tile (0,0) and verify CRC32 detects it and recovers from master.
            let mut raw = fs::read(&p).unwrap();
            if raw.len() > 40 {
                raw[40] ^= 0xFF;
                fs::write(&p, &raw).unwrap();
            }
            assert!(dc.read_tile(42, 0, 0).is_err(), "corrupt byte must fail CRC32");
            let (recovered, did_recover) = dc.read_or_recover(42, 0, 0, &img);
            assert!(did_recover);
            assert_eq!(recovered, TilePixels::extract_from_image(&img, 256, 0, 0));
        }

        // Cache cap enforcement rejects oversized writes cleanly.
        let p_cap = dir.join("tiles-capped.sstc");
        assert!(DiskTileCache::create(&p_cap, &img, 42, 256, TileDiskCodec::Raw, 1024).is_err());
        assert!(!p_cap.exists());
        let _ = fs::remove_dir_all(&dir);
    }
}
