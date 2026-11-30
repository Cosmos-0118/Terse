//! Turns a wallpaper the user picked (image, GIF or video) into something the Start Page can
//! show cheaply, stored in the theme's `assets/` folder:
//!
//! - images are capped at 2560x1440 and re-encoded (JPEG, or lossless WebP when they have
//!   transparency), so a 15 MB 8K PNG becomes a few hundred KB;
//! - GIFs and videos become muted, looping-friendly H.264 MP4 plus a poster image, so playback
//!   runs on the GPU's video decoder instead of holding raw frames in memory (`mf.rs`);
//! - files are named after a hash of their content, so picking the same file twice reuses it;
//! - 3-5 dominant colours are extracted for "match the top bar to the wallpaper".

use std::fs;
use std::io::{BufReader, Read};
use std::path::{Path, PathBuf};
use std::time::Duration;

use image::imageops::FilterType;
use image::{DynamicImage, GenericImageView};

use crate::model::themes::Wallpaper;

mod mf;

/// Largest wallpaper size kept (images are scaled down to fit, never up).
pub const MAX_W: u32 = 2560;
pub const MAX_H: u32 = 1440;
const JPEG_QUALITY: u8 = 85;
const PALETTE_COLOURS: usize = 5;

const IMAGE_EXTS: [&str; 5] = ["png", "jpg", "jpeg", "bmp", "webp"];
const VIDEO_EXTS: [&str; 6] = ["mp4", "mov", "m4v", "wmv", "avi", "webm"];

/// 64-bit FNV-1a of the file's bytes, as 16 hex digits (names the stored copy).
fn content_hash(path: &Path) -> std::io::Result<String> {
    let mut reader = BufReader::new(fs::File::open(path)?);
    let mut buf = vec![0u8; 1 << 16];
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    loop {
        let n = reader.read(&mut buf)?;
        if n == 0 {
            break;
        }
        for &b in &buf[..n] {
            h = (h ^ b as u64).wrapping_mul(0x0000_0100_0000_01b3);
        }
    }
    Ok(format!("{h:016x}"))
}

fn ext_of(path: &Path) -> String {
    path.extension()
        .and_then(|e| e.to_str())
        .map(str::to_ascii_lowercase)
        .unwrap_or_default()
}

/// File extensions the picker offers.
pub fn supported_exts() -> Vec<&'static str> {
    IMAGE_EXTS.iter().chain(["gif"].iter()).chain(VIDEO_EXTS.iter()).copied().collect()
}

/// Copies `src` into `<theme dir>/assets/` in its optimised form and describes the result.
pub fn ingest(src: &Path, theme_dir: &Path) -> Result<Wallpaper, String> {
    let ext = ext_of(src);
    let hash = content_hash(src).map_err(|e| format!("Couldn't read the file: {e}"))?;
    let assets = theme_dir.join("assets");
    fs::create_dir_all(&assets).map_err(|e| format!("Couldn't create the assets folder: {e}"))?;
    match ext.as_str() {
        e if IMAGE_EXTS.contains(&e) => {
            let img = image::open(src).map_err(|e| format!("Couldn't read the image: {e}"))?;
            ingest_image(img, &hash, &assets)
        }
        "gif" => ingest_gif(src, &hash, &assets),
        e if VIDEO_EXTS.contains(&e) => ingest_video(src, &ext, &hash, &assets),
        _ => Err(format!("Unsupported file type .{ext}")),
    }
}

/// [`ingest`] on its own thread with a deadline, so a stuck Media Foundation codec can't leave
/// the UI waiting forever (the stuck thread is abandoned).
pub fn ingest_with_timeout(src: PathBuf, theme_dir: PathBuf, limit: Duration) -> Result<Wallpaper, String> {
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let _ = tx.send(ingest(&src, &theme_dir));
    });
    rx.recv_timeout(limit)
        .unwrap_or_else(|_| Err("Converting took too long and was stopped".into()))
}

/// Scale `img` down to fit [`MAX_W`] x [`MAX_H`].
pub fn fit(img: DynamicImage) -> DynamicImage {
    let (w, h) = img.dimensions();
    if w <= MAX_W && h <= MAX_H {
        img
    } else {
        img.resize(MAX_W, MAX_H, FilterType::Lanczos3)
    }
}

/// Writes `img` to `<assets>/<stem>.jpg` (opaque) or `.webp` (has transparency); returns the file name.
fn save_still(img: DynamicImage, stem: &str, assets: &Path) -> Result<String, String> {
    let translucent = img.color().has_alpha() && img.to_rgba8().pixels().any(|p| p.0[3] < 255);
    if translucent {
        let name = format!("{stem}.webp");
        img.to_rgba8()
            .save_with_format(assets.join(&name), image::ImageFormat::WebP)
            .map_err(|e| format!("Couldn't write the image: {e}"))?;
        Ok(name)
    } else {
        let name = format!("{stem}.jpg");
        let file = fs::File::create(assets.join(&name)).map_err(|e| format!("Couldn't write the image: {e}"))?;
        let enc = image::codecs::jpeg::JpegEncoder::new_with_quality(std::io::BufWriter::new(file), JPEG_QUALITY);
        img.to_rgb8()
            .write_with_encoder(enc)
            .map_err(|e| format!("Couldn't write the image: {e}"))?;
        Ok(name)
    }
}

fn ingest_image(img: DynamicImage, hash: &str, assets: &Path) -> Result<Wallpaper, String> {
    let img = fit(img);
    let palette = palette_of(&img);
    let file = save_still(img, hash, assets)?;
    Ok(Wallpaper {
        file: format!("assets/{file}"),
        kind: "image".into(),
        poster: None,
        palette,
        note: None,
    })
}

fn ingest_gif(src: &Path, hash: &str, assets: &Path) -> Result<Wallpaper, String> {
    // The first frame doubles as the poster and as the fallback when video encoding isn't available.
    let first = {
        use image::AnimationDecoder;
        let file = fs::File::open(src).map_err(|e| e.to_string())?;
        let dec = image::codecs::gif::GifDecoder::new(BufReader::new(file)).map_err(|e| format!("Couldn't read the GIF: {e}"))?;
        let frame = dec.into_frames().next().ok_or("The GIF has no frames")?.map_err(|e| e.to_string())?;
        DynamicImage::ImageRgba8(frame.into_buffer())
    };
    let first = fit(first);
    let palette = palette_of(&first);
    match mf::gif_to_mp4(src, &assets.join(format!("{hash}.mp4"))) {
        Ok(()) => {
            let poster = save_still(first, &format!("{hash}-poster"), assets)?;
            Ok(Wallpaper {
                file: format!("assets/{hash}.mp4"),
                kind: "video".into(),
                poster: Some(format!("assets/{poster}")),
                palette,
                note: None,
            })
        }
        Err(why) => {
            let file = save_still(first, hash, assets)?;
            Ok(Wallpaper {
                file: format!("assets/{file}"),
                kind: "image".into(),
                poster: None,
                palette,
                note: Some(format!("Used the GIF's first frame: {why}")),
            })
        }
    }
}

fn ingest_video(src: &Path, ext: &str, hash: &str, assets: &Path) -> Result<Wallpaper, String> {
    let out = assets.join(format!("{hash}.mp4"));
    let (file, mut note) = match mf::video_to_mp4(src, &out) {
        Ok(()) => (format!("assets/{hash}.mp4"), None),
        Err(why) if ext == "mp4" || ext == "m4v" || ext == "webm" => {
            // Chromium plays these natively; keep the original rather than fail.
            let name = format!("{hash}.{}", if ext == "webm" { "webm" } else { "mp4" });
            fs::copy(src, assets.join(&name)).map_err(|e| format!("Couldn't copy the video: {e}"))?;
            (format!("assets/{name}"), Some(format!("Kept the original video: {why}")))
        }
        Err(why) => return Err(format!("Couldn't convert the video: {why}")),
    };
    let (poster, palette) = match mf::poster(&assets.join(file.trim_start_matches("assets/")), MAX_W, MAX_H) {
        Ok(img) => {
            let palette = palette_of(&img);
            let name = save_still(img, &format!("{hash}-poster"), assets)?;
            (Some(format!("assets/{name}")), palette)
        }
        Err(why) => {
            note = Some(note.map_or_else(|| format!("No preview frame: {why}"), |n| format!("{n}; no preview frame: {why}")));
            (None, Vec::new())
        }
    };
    Ok(Wallpaper { file, kind: "video".into(), poster, palette, note })
}

/// Up to five dominant, distinct colours as `#rrggbb`, most common first.
pub fn palette_of(img: &DynamicImage) -> Vec<String> {
    let small = img.thumbnail(64, 64).to_rgb8();
    // 4 bits per channel buckets: count and channel sums.
    let mut buckets: std::collections::HashMap<u16, (u32, [u32; 3])> = std::collections::HashMap::new();
    for p in small.pixels() {
        let [r, g, b] = p.0;
        let key = ((r >> 4) as u16) << 8 | ((g >> 4) as u16) << 4 | (b >> 4) as u16;
        let e = buckets.entry(key).or_default();
        e.0 += 1;
        e.1[0] += r as u32;
        e.1[1] += g as u32;
        e.1[2] += b as u32;
    }
    let mut ranked: Vec<(u32, [u8; 3])> = buckets
        .into_values()
        .map(|(n, s)| (n, [(s[0] / n) as u8, (s[1] / n) as u8, (s[2] / n) as u8]))
        .collect();
    ranked.sort_by(|a, b| b.0.cmp(&a.0).then(a.1.cmp(&b.1)));
    let mut picked: Vec<[u8; 3]> = Vec::new();
    for (_, c) in ranked {
        let far = picked.iter().all(|p| {
            let d: i32 = (0..3).map(|i| (p[i] as i32 - c[i] as i32).pow(2)).sum();
            d > 48 * 48
        });
        if far {
            picked.push(c);
            if picked.len() == PALETTE_COLOURS {
                break;
            }
        }
    }
    picked.into_iter().map(|[r, g, b]| format!("#{r:02x}{g:02x}{b:02x}")).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::{Rgb, RgbImage};

    fn temp(name: &str) -> std::path::PathBuf {
        let d = std::env::temp_dir().join(format!("terse-media-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn palette_finds_distinct_colours() {
        let mut img = RgbImage::new(64, 64);
        for (x, _, p) in img.enumerate_pixels_mut() {
            *p = if x < 40 { Rgb([200, 30, 30]) } else { Rgb([20, 20, 220]) };
        }
        let pal = palette_of(&DynamicImage::ImageRgb8(img));
        assert_eq!(pal.len(), 2);
        assert_eq!(pal[0], "#c81e1e");
        assert_eq!(pal[1], "#1414dc");
    }

    #[test]
    fn big_images_are_scaled_down_and_reused_by_content() {
        let dir = temp("img");
        let src = dir.join("big.png");
        RgbImage::from_pixel(3200, 1800, Rgb([10, 120, 200])).save(&src).unwrap();
        let theme = dir.join("theme");
        let a = ingest(&src, &theme).unwrap();
        assert_eq!(a.kind, "image");
        assert!(a.file.ends_with(".jpg"));
        let out = image::open(theme.join(&a.file)).unwrap();
        assert_eq!(out.dimensions(), (2560, 1440));
        let b = ingest(&src, &theme).unwrap();
        assert_eq!(a.file, b.file, "same content, same name");
        let _ = fs::remove_dir_all(dir);
    }

    /// Needs Windows' H.264 encoder (every regular Windows 10/11 install has it).
    #[test]
    fn gif_becomes_an_upright_mp4_with_a_poster() {
        use image::codecs::gif::{GifEncoder, Repeat};
        use image::{Delay, Frame, Rgba, RgbaImage};
        let dir = temp("gif");
        let src = dir.join("anim.gif");
        {
            let mut enc = GifEncoder::new(fs::File::create(&src).unwrap());
            enc.set_repeat(Repeat::Infinite).unwrap();
            for i in 0..8u8 {
                // Red on top, blue below; the green bar moves so frames differ.
                let img = RgbaImage::from_fn(320, 240, |x, y| {
                    if (x / 40) as u8 == i { Rgba([0, 200, 0, 255]) } else if y < 120 { Rgba([220, 20, 20, 255]) } else { Rgba([20, 20, 220, 255]) }
                });
                enc.encode_frame(Frame::from_parts(img, 0, 0, Delay::from_numer_denom_ms(100, 1))).unwrap();
            }
        }
        let theme = dir.join("theme");
        let w = ingest(&src, &theme).unwrap();
        assert_eq!(w.kind, "video", "note: {:?}", w.note);
        assert!(theme.join(&w.file).metadata().unwrap().len() > 1000);
        let poster = image::open(theme.join(w.poster.as_ref().unwrap())).unwrap().to_rgb8();
        let top = poster.get_pixel(300, 10).0;
        let bottom = poster.get_pixel(300, 230).0;
        assert!(top[0] > 150 && top[2] < 100, "top should be red, got {top:?}");
        assert!(bottom[2] > 150 && bottom[0] < 100, "bottom should be blue, got {bottom:?}");
        // The MP4 itself decodes to the same orientation.
        let frame = mf::poster(&theme.join(&w.file), 640, 480).unwrap().to_rgb8();
        assert!(frame.get_pixel(300, 10).0[0] > 150, "mp4 top should be red");
        assert!(frame.get_pixel(300, 230).0[2] > 150, "mp4 bottom should be blue");
        let _ = fs::remove_dir_all(dir);
    }

    /// A converted clip goes through the video path (re-encode + poster) too.
    #[test]
    fn mp4_is_reencoded_without_audio_and_gets_a_poster() {
        use image::codecs::gif::GifEncoder;
        use image::{Delay, Frame, Rgba, RgbaImage};
        let dir = temp("mp4");
        let gif = dir.join("a.gif");
        {
            let mut enc = GifEncoder::new(fs::File::create(&gif).unwrap());
            for i in 0..6u8 {
                let img = RgbaImage::from_fn(640, 360, |x, _| Rgba([(x / 3) as u8, i * 40, 90, 255]));
                enc.encode_frame(Frame::from_parts(img, 0, 0, Delay::from_numer_denom_ms(100, 1))).unwrap();
            }
        }
        let first = ingest_with_timeout(gif, dir.join("t1"), Duration::from_secs(60)).unwrap();
        let clip = dir.join("clip.mp4");
        fs::copy(dir.join("t1").join(&first.file), &clip).unwrap();
        let w = ingest_with_timeout(clip, dir.join("t2"), Duration::from_secs(60)).unwrap();
        assert_eq!(w.kind, "video");
        assert_eq!(w.note, None, "video should have been converted, not kept as is");
        assert!(w.poster.is_some() && !w.palette.is_empty());
        let _ = fs::remove_dir_all(dir);
    }

    /// Builds a theme with a converted video wallpaper in `TERSE_DATA_DIR` for manual / end-to-end
    /// checks: `TERSE_E2E_THEME=e2e cargo test sample_theme -- --ignored`.
    #[test]
    #[ignore]
    fn sample_theme_with_video_wallpaper() {
        use image::codecs::gif::GifEncoder;
        use image::{Delay, Frame, Rgba, RgbaImage};
        let id = std::env::var("TERSE_E2E_THEME").expect("set TERSE_E2E_THEME");
        crate::model::themes::create(&id).unwrap();
        let dir = temp("sample");
        let gif = dir.join("sample.gif");
        {
            let mut enc = GifEncoder::new(fs::File::create(&gif).unwrap());
            for i in 0..12u8 {
                let img = RgbaImage::from_fn(640, 360, |x, y| Rgba([(x / 3) as u8, (y / 2) as u8, i * 20, 255]));
                enc.encode_frame(Frame::from_parts(img, 0, 0, Delay::from_numer_denom_ms(100, 1))).unwrap();
            }
        }
        let w = ingest_with_timeout(gif, crate::model::themes::dir(&id), Duration::from_secs(60)).unwrap();
        assert_eq!(w.kind, "video");
        crate::model::themes::set_wallpaper(&id, Some(&w)).unwrap();
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn rejects_unknown_types() {
        let dir = temp("bad");
        let src = dir.join("x.txt");
        fs::write(&src, "hi").unwrap();
        assert!(ingest(&src, &dir.join("t")).is_err());
        let _ = fs::remove_dir_all(dir);
    }
}
