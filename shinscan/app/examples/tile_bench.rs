//! Stage 4 release benchmark: compares 256 px vs 512 px full-detail zoom tiles,
//! resident tile extraction vs direct verified-master reads (PNG & TIFF) vs disposable
//! indexed disk tile cache codecs (Raw, Flate1, ShuffleDeltaFlate1 with exact-white omission).

use std::time::Instant;

use shinscan::tile_cache::{
    DEFAULT_TILE_CACHE_BYTES, DiskTileCache, MAX_DETAIL_TEX_BYTES, TileCache, TileDiskCodec,
    TileSlot, plan_detail_viewport, visible_image_rect,
};
use shinscan_image::{Image16, NativeImage, SourceFacts, View};

fn pct(sorted: &[f64], p: f64) -> f64 {
    if sorted.is_empty() {
        return 0.0;
    }
    let idx = ((sorted.len() - 1) as f64 * p).round() as usize;
    sorted[idx.min(sorted.len() - 1)]
}

fn make_a4_1200_page() -> Image16 {
    // 1200 dpi A4: 9921 x 14031 (~1.06 GiB RGBA16) with realistic white margins, text bands,
    // halftone photo block, and colored stamp to exercise exact-white tile omission & codecs.
    let (w, h) = (9921u32, 14031u32);
    let mut data = vec![65_535u16; w as usize * h as usize * 4];
    for y in 900..13_100usize {
        let row = &mut data[y * w as usize * 4..(y + 1) * w as usize * 4];
        if (y / 48) % 3 == 0 {
            // Crisp dark text lines across left-to-center body.
            for x in 900..6800usize {
                if (x / 12 + y / 6) % 5 == 0 {
                    let o = x * 4;
                    row[o] = 6_000;
                    row[o + 1] = 6_200;
                    row[o + 2] = 6_500;
                }
            }
        }
        if (3500..7500).contains(&y) {
            // Smooth photo gradient + subtle paper grain.
            for x in 4200..8600usize {
                let o = x * 4;
                let gx = ((x - 4200) * 60_000 / 4400) as u16;
                let gy = ((y - 3500) * 60_000 / 4000) as u16;
                let n = (((x * 131 + y * 317) & 0xFF) as u16).saturating_mul(16);
                row[o] = gx.saturating_add(n);
                row[o + 1] = gy.saturating_add(n);
                row[o + 2] = (gx / 2 + gy / 2).saturating_add(n);
            }
        }
    }
    Image16 { width: w, height: h, data, srgb: true }
}

fn bench_pan_sweep(img: &Image16, tile_size: u32, max_dim: u32) {
    let full = img.size();
    let overview = (full.0.div_ceil(2), full.1.div_ceil(2));
    let viewport = (1200.0f32, 840.0f32);
    let mut cache = TileCache::new(DEFAULT_TILE_CACHE_BYTES);
    let mut current_region = None;
    let mut latencies_ms = Vec::new();
    let mut uploads = 0u64;

    // 60-step smooth diagonal & zigzag pan across the 1200 dpi page at 1:1 zoom (160 px/step).
    for step in 0..60usize {
        let cx = 1200.0 + ((step % 15) as f32) * 480.0;
        let cy = 1200.0 + ((step / 15) as f32) * 2800.0 + ((step % 3) as f32) * 140.0;
        let view = View { center: [cx, cy], zoom: 1.0 };
        let t0 = Instant::now();
        let vis = visible_image_rect(full, viewport, view).unwrap();
        let reuse = current_region.as_ref().is_some_and(|r: &shinscan::tile_cache::DetailRegion| r.contains_visible(vis));
        if !reuse {
            if let Some(region) = plan_detail_viewport(full, overview, viewport, view, tile_size, 1, max_dim, MAX_DETAIL_TEX_BYTES) {
                let _buf = cache.assemble_region(img, 1, TileSlot::Main, &region);
                current_region = Some(region);
                uploads += 1;
            }
        }
        latencies_ms.push(t0.elapsed().as_secs_f64() * 1e3);
    }
    latencies_ms.sort_by(f64::total_cmp);
    let st = cache.stats();
    println!(
        "tile_size={tile_size} max_dim={max_dim}: uploads={uploads}/60 hits={} misses={} evictions={} white_omitted={} peak_cache={:.1}MiB p50={:.2}ms p95={:.2}ms max={:.2}ms",
        st.hits,
        st.misses,
        st.evictions,
        st.white_omitted,
        st.peak_bytes as f64 / (1024.0 * 1024.0),
        pct(&latencies_ms, 0.50),
        pct(&latencies_ms, 0.95),
        latencies_ms.last().copied().unwrap_or(0.0),
    );
}

fn main() {
    let dir = std::env::temp_dir().join(format!("shinscan-stage4-bench-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();

    println!("== Stage 4 Tile & Master Read Benchmark (1200 dpi A4: 9921x14031) ==");
    let img = make_a4_1200_page();

    // 1. Compare 256 px vs 512 px tiles (16384 adapter and 4096 small adapter).
    bench_pan_sweep(&img, 256, 16_384);
    bench_pan_sweep(&img, 512, 16_384);
    bench_pan_sweep(&img, 256, 4096);
    bench_pan_sweep(&img, 512, 4096);

    // 2. Measure direct reads from verified masters (8-bit PNG & 16-bit TIFF) on a 600 dpi A4 page.
    let img600 = shinscan_image::reduce(&img, 7016);
    let facts8 = SourceFacts {
        dpi_x: 600.0,
        dpi_y: 600.0,
        bits_per_sample: 8,
        ..SourceFacts::default()
    };
    let facts16 = SourceFacts {
        dpi_x: 600.0,
        dpi_y: 600.0,
        bits_per_sample: 16,
        ..SourceFacts::default()
    };
    let png_path = dir.join("master-600-8bit.png");
    let tif_path = dir.join("master-600-16bit.tif");
    let nat8 = NativeImage::from_rgba16_with_facts(&img600, &facts8);
    let nat16 = NativeImage::from_rgba16_with_facts(&img600, &facts16);
    shinscan_image::save_original_native(&png_path, &nat8, 8, Some((600.0, 600.0)), true).unwrap();
    shinscan_image::save_original_native(&tif_path, &nat16, 16, Some((600.0, 600.0)), false).unwrap();

    let t_png = Instant::now();
    let (reloaded_png, _) = shinscan_image::load_master_native(&png_path, img600.size(), None, true).unwrap();
    let png_ms = t_png.elapsed().as_secs_f64() * 1e3;
    let png_bytes = std::fs::metadata(&png_path).unwrap().len();
    drop(reloaded_png);

    let t_tif = Instant::now();
    let (reloaded_tif, _) = shinscan_image::load_master_native(&tif_path, img600.size(), None, true).unwrap();
    let tif_ms = t_tif.elapsed().as_secs_f64() * 1e3;
    let tif_bytes = std::fs::metadata(&tif_path).unwrap().len();
    drop(reloaded_tif);

    println!(
        "direct_master_read (600 dpi A4 {}x{}): PNG={:.1}ms ({:.1}MiB) | TIFF16={:.1}ms ({:.1}MiB)",
        img600.width,
        img600.height,
        png_ms,
        png_bytes as f64 / (1024.0 * 1024.0),
        tif_ms,
        tif_bytes as f64 / (1024.0 * 1024.0),
    );

    // 3. Compare disposable indexed DiskTileCache codecs on 600 dpi A4 (512 px tiles).
    for codec in [TileDiskCodec::Raw, TileDiskCodec::Flate1, TileDiskCodec::ShuffleDeltaFlate1] {
        let p = dir.join(format!("cache-{}.sstc", codec.label()));
        let t_build = Instant::now();
        let mut dc = DiskTileCache::create(&p, &img600, 1, 512, codec, 512 << 20).unwrap();
        let build_ms = t_build.elapsed().as_secs_f64() * 1e3;
        let mut read_lat = Vec::new();
        for ty in 2..7u32 {
            for tx in 2..6u32 {
                let t0 = Instant::now();
                let _tile = dc.read_tile(1, tx, ty).unwrap();
                read_lat.push(t0.elapsed().as_secs_f64() * 1e3);
            }
        }
        read_lat.sort_by(f64::total_cmp);
        println!(
            "disk_tile_cache codec={:<20} build={:6.1}ms disk_write={:5.1}MiB 20-tile_read_p50={:.2}ms p95={:.2}ms total_read={:.1}ms",
            codec.label(),
            build_ms,
            dc.bytes_written() as f64 / (1024.0 * 1024.0),
            pct(&read_lat, 0.50),
            pct(&read_lat, 0.95),
            read_lat.iter().sum::<f64>(),
        );
    }

    let _ = std::fs::remove_dir_all(&dir);
}
