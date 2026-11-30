//! Windows Media Foundation: video re-encoding to H.264 MP4, GIF to MP4, and poster frames.
//! Hardware encoders are used when the machine has them. Everything here blocks, so callers run
//! it on a worker thread.

use std::path::Path;

use image::{DynamicImage, RgbaImage};
use windows::Win32::Media::MediaFoundation::*;
use windows::Win32::System::Com::{COINIT_MULTITHREADED, CoInitializeEx, CoUninitialize};
use windows::Win32::System::Variant::VT_EMPTY;
use windows_core::{GUID, HSTRING, Interface, PCWSTR};

/// Largest encoded size and frame rate for wallpapers.
const OUT_W: u32 = 1920;
const OUT_H: u32 = 1080;
const MAX_FPS: u32 = 30;
/// GIFs shorter than this per frame are slowed to it (many GIFs claim 0 or 10 ms).
const MIN_GIF_FRAME_MS: u32 = 20;
const DEFAULT_GIF_FRAME_MS: u32 = 100;

fn err(what: &str, e: windows_core::Error) -> String {
    format!("{what} ({e})")
}

/// Media Foundation (and COM) for the lifetime of the value.
struct Mf {
    com: bool,
}

impl Mf {
    fn start() -> Result<Mf, String> {
        if !dlls_present() {
            return Err("Media Foundation isn't installed (on Windows N, add the Media Feature Pack)".into());
        }
        // S_FALSE / RPC_E_CHANGED_MODE just mean this thread already has COM.
        let com = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) }.is_ok();
        unsafe { MFStartup(MF_VERSION, MFSTARTUP_FULL) }.map_err(|e| err("Media Foundation isn't available", e))?;
        Ok(Mf { com })
    }
}

/// build.rs delay-loads these DLLs so Terse still starts on Windows N editions and Windows Server,
/// which ship without Media Foundation. Load them up front: a missing DLL then becomes an error
/// here instead of a crash at the first Media Foundation call. They stay loaded once found.
fn dlls_present() -> bool {
    use windows::Win32::System::LibraryLoader::{LOAD_LIBRARY_SEARCH_SYSTEM32, LoadLibraryExW};
    ["mfplat.dll", "mf.dll", "mfreadwrite.dll"].iter().all(|dll| {
        unsafe { LoadLibraryExW(&HSTRING::from(*dll), None, LOAD_LIBRARY_SEARCH_SYSTEM32) }.is_ok()
    })
}

impl Drop for Mf {
    fn drop(&mut self) {
        unsafe {
            let _ = MFShutdown();
            if self.com {
                CoUninitialize();
            }
        }
    }
}

fn pack(hi: u32, lo: u32) -> u64 {
    (hi as u64) << 32 | lo as u64
}

fn unpack(v: u64) -> (u32, u32) {
    ((v >> 32) as u32, v as u32)
}

/// Fit `(w, h)` inside the output size without upscaling, rounded down to even numbers.
fn fit_even(w: u32, h: u32) -> (u32, u32) {
    let scale = (OUT_W as f32 / w as f32).min(OUT_H as f32 / h as f32).min(1.0);
    let even = |v: f32| ((v.round() as u32).max(2)) & !1;
    (even(w as f32 * scale), even(h as f32 * scale))
}

/// A rate that suits the picture: roughly 0.07 bits per pixel per frame, 1-6 Mbps.
fn bitrate(w: u32, h: u32, fps: u32) -> u32 {
    ((w as f64 * h as f64 * fps as f64 * 0.07) as u32).clamp(1_000_000, 6_000_000)
}

fn attributes(n: u32) -> Result<IMFAttributes, String> {
    let mut a = None;
    unsafe { MFCreateAttributes(&mut a, n) }.map_err(|e| err("MFCreateAttributes", e))?;
    a.ok_or_else(|| "MFCreateAttributes returned nothing".to_string())
}

fn wide(path: &Path) -> HSTRING {
    HSTRING::from(path.as_os_str())
}

// ------------------------------------------------------------------ video -> mp4

/// First video stream's `(width, height, fps)` of a media source.
fn video_info(source: &IMFMediaSource) -> Result<(u32, u32, u32), String> {
    unsafe {
        let pd = source.CreatePresentationDescriptor().map_err(|e| err("No presentation descriptor", e))?;
        let count = pd.GetStreamDescriptorCount().map_err(|e| err("No streams", e))?;
        for i in 0..count {
            let (mut selected, mut sd) = (Default::default(), None);
            pd.GetStreamDescriptorByIndex(i, &mut selected, &mut sd).map_err(|e| err("Stream", e))?;
            let Some(sd) = sd else { continue };
            let Ok(handler) = sd.GetMediaTypeHandler() else { continue };
            if handler.GetMajorType().ok() != Some(MFMediaType_Video) {
                continue;
            }
            let mt = handler.GetCurrentMediaType().map_err(|e| err("Media type", e))?;
            let (w, h) = unpack(mt.GetUINT64(&MF_MT_FRAME_SIZE).map_err(|e| err("Frame size", e))?);
            let fps = mt
                .GetUINT64(&MF_MT_FRAME_RATE)
                .ok()
                .map(unpack)
                .filter(|&(n, d)| n > 0 && d > 0)
                .map_or(30, |(n, d)| (n as f32 / d as f32).round() as u32);
            return Ok((w, h, fps.clamp(1, MAX_FPS)));
        }
    }
    Err("The file has no video".into())
}

/// Re-encodes `src` as H.264 MP4 without audio, at most 1080p and 30 fps.
pub fn video_to_mp4(src: &Path, out: &Path) -> Result<(), String> {
    let _mf = Mf::start()?;
    unsafe {
        let resolver = MFCreateSourceResolver().map_err(|e| err("Source resolver", e))?;
        let (mut kind, mut obj) = (MF_OBJECT_INVALID, None);
        let url = wide(src);
        resolver
            .CreateObjectFromURL(PCWSTR(url.as_ptr()), MF_RESOLUTION_MEDIASOURCE.0 as u32, None, &mut kind, &mut obj)
            .map_err(|e| err("Windows can't open this video", e))?;
        let source: IMFMediaSource = obj.ok_or("No media source")?.cast().map_err(|e| err("Not a media source", e))?;

        let result = (|| {
            let (sw, sh, fps) = video_info(&source)?;
            let (w, h) = fit_even(sw, sh);
            let profile = MFCreateTranscodeProfile().map_err(|e| err("Transcode profile", e))?;
            let video = attributes(6)?;
            video.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_H264).map_err(|e| err("Subtype", e))?;
            video.SetUINT32(&MF_MT_AVG_BITRATE, bitrate(w, h, fps)).map_err(|e| err("Bitrate", e))?;
            video.SetUINT64(&MF_MT_FRAME_SIZE, pack(w, h)).map_err(|e| err("Size", e))?;
            video.SetUINT64(&MF_MT_FRAME_RATE, pack(fps, 1)).map_err(|e| err("Rate", e))?;
            video.SetUINT64(&MF_MT_PIXEL_ASPECT_RATIO, pack(1, 1)).map_err(|e| err("Aspect", e))?;
            profile.SetVideoAttributes(&video).map_err(|e| err("Video attributes", e))?;
            // No audio attributes: the audio track is left out.
            let container = attributes(1)?;
            container
                .SetGUID(&MF_TRANSCODE_CONTAINERTYPE, &MFTranscodeContainerType_MPEG4)
                .map_err(|e| err("Container", e))?;
            profile.SetContainerAttributes(&container).map_err(|e| err("Container attributes", e))?;

            let dest = wide(out);
            let topology = MFCreateTranscodeTopology(&source, PCWSTR(dest.as_ptr()), &profile)
                .map_err(|e| err("This video can't be converted", e))?;
            run_session(&topology)
        })();
        let _ = source.Shutdown();
        if result.is_err() {
            let _ = std::fs::remove_file(out);
        }
        result
    }
}

/// Plays `topology` to the end and reports the first failure.
unsafe fn run_session(topology: &IMFTopology) -> Result<(), String> {
    unsafe {
        let session = MFCreateMediaSession(None).map_err(|e| err("Media session", e))?;
        let outcome = (|| {
            session.SetTopology(0, topology).map_err(|e| err("SetTopology", e))?;
            let start = windows::Win32::System::Com::StructuredStorage::PROPVARIANT::default();
            debug_assert_eq!(start.Anonymous.Anonymous.vt, VT_EMPTY);
            session.Start(&GUID::zeroed(), &start).map_err(|e| err("Start", e))?;
            wait_for(&session, MESessionEnded.0 as u32)
        })();
        // The output file is finalised while the session closes: wait for that before shutting down.
        if session.Close().is_ok() {
            let _ = wait_for(&session, MESessionClosed.0 as u32);
        }
        let _ = session.Shutdown();
        outcome
    }
}

/// Reads session events until `target` arrives; any error event or failing status is returned.
unsafe fn wait_for(session: &IMFMediaSession, target: u32) -> Result<(), String> {
    loop {
        let ev = unsafe { session.GetEvent(MF_EVENT_FLAG_NONE) }.map_err(|e| err("GetEvent", e))?;
        let status = unsafe { ev.GetStatus() }.map_err(|e| err("Status", e))?;
        if status.is_err() {
            return Err(err("Conversion failed", windows_core::Error::from(status)));
        }
        let kind = unsafe { ev.GetType() }.map_err(|e| err("Event type", e))?;
        if kind == target {
            return Ok(());
        }
        if kind == MEError.0 as u32 {
            return Err("Conversion failed".to_string());
        }
    }
}

// ------------------------------------------------------------------ poster frame

/// The first frame of a video, scaled to fit `max_w` x `max_h`.
pub fn poster(video: &Path, max_w: u32, max_h: u32) -> Result<DynamicImage, String> {
    let _mf = Mf::start()?;
    unsafe {
        let attrs = attributes(2)?;
        attrs.SetUINT32(&MF_SOURCE_READER_ENABLE_VIDEO_PROCESSING, 1).map_err(|e| err("Video processing", e))?;
        let url = wide(video);
        let reader = MFCreateSourceReaderFromURL(PCWSTR(url.as_ptr()), &attrs).map_err(|e| err("Can't open video", e))?;
        let stream = MF_SOURCE_READER_FIRST_VIDEO_STREAM.0 as u32;
        let want = MFCreateMediaType().map_err(|e| err("Media type", e))?;
        want.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video).map_err(|e| err("Major type", e))?;
        want.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_RGB32).map_err(|e| err("Subtype", e))?;
        reader.SetCurrentMediaType(stream, None, &want).map_err(|e| err("RGB output", e))?;
        let got = reader.GetCurrentMediaType(stream).map_err(|e| err("Output type", e))?;
        let (w, h) = unpack(got.GetUINT64(&MF_MT_FRAME_SIZE).map_err(|e| err("Frame size", e))?);
        // Positive stride: rows run top to bottom; negative: bottom to top.
        let stride = got.GetUINT32(&MF_MT_DEFAULT_STRIDE).map_or((w * 4) as i32, |s| s as i32);

        let mut sample = None;
        for _ in 0..60 {
            let mut flags = 0u32;
            reader
                .ReadSample(stream, 0, None, Some(&mut flags), None, Some(&mut sample))
                .map_err(|e| err("Read frame", e))?;
            if sample.is_some() || flags & MF_SOURCE_READERF_ENDOFSTREAM.0 as u32 != 0 {
                break;
            }
        }
        let buffer = sample.ok_or("The video has no frames")?.ConvertToContiguousBuffer().map_err(|e| err("Frame buffer", e))?;
        let (mut ptr, mut len) = (std::ptr::null_mut(), 0u32);
        buffer.Lock(&mut ptr, None, Some(&mut len)).map_err(|e| err("Lock", e))?;
        let row = (w * 4) as usize;
        let pitch = stride.unsigned_abs() as usize;
        let bytes = std::slice::from_raw_parts(ptr, len as usize);
        let mut rgba = Vec::with_capacity(row * h as usize);
        let ok = bytes.len() >= pitch * h as usize;
        if ok {
            for y in 0..h as usize {
                let sy = if stride < 0 { h as usize - 1 - y } else { y };
                for px in bytes[sy * pitch..sy * pitch + row].chunks_exact(4) {
                    rgba.extend_from_slice(&[px[2], px[1], px[0], 255]);
                }
            }
        }
        let _ = buffer.Unlock();
        if !ok {
            return Err("Unexpected frame layout".into());
        }
        let img = RgbaImage::from_raw(w, h, rgba).ok_or("Bad frame size")?;
        let img = DynamicImage::ImageRgba8(img);
        Ok(if w > max_w || h > max_h { img.resize(max_w, max_h, image::imageops::FilterType::Lanczos3) } else { img })
    }
}

// ------------------------------------------------------------------ gif -> mp4

/// Encodes an animated GIF as a silent H.264 MP4 (frame timing preserved).
pub fn gif_to_mp4(src: &Path, out: &Path) -> Result<(), String> {
    use image::AnimationDecoder;
    let _mf = Mf::start()?;
    let file = std::fs::File::open(src).map_err(|e| e.to_string())?;
    let decoder = image::codecs::gif::GifDecoder::new(std::io::BufReader::new(file))
        .map_err(|e| format!("Couldn't read the GIF: {e}"))?;
    let mut frames = decoder.into_frames();
    let first = frames.next().ok_or("The GIF has no frames")?.map_err(|e| e.to_string())?;
    let (sw, sh) = first.buffer().dimensions();
    let (w, h) = fit_even(sw, sh);
    let fps = MAX_FPS;

    unsafe {
        let attrs = attributes(2)?;
        attrs.SetUINT32(&MF_SINK_WRITER_DISABLE_THROTTLING, 1).map_err(|e| err("Throttling", e))?;
        let dest = wide(out);
        let writer = MFCreateSinkWriterFromURL(PCWSTR(dest.as_ptr()), None, &attrs).map_err(|e| err("Can't create the MP4", e))?;

        let common = |t: &IMFMediaType, subtype: &GUID| -> Result<(), String> {
            t.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video).map_err(|e| err("Major", e))?;
            t.SetGUID(&MF_MT_SUBTYPE, subtype).map_err(|e| err("Subtype", e))?;
            t.SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32).map_err(|e| err("Interlace", e))?;
            t.SetUINT64(&MF_MT_FRAME_SIZE, pack(w, h)).map_err(|e| err("Size", e))?;
            t.SetUINT64(&MF_MT_FRAME_RATE, pack(fps, 1)).map_err(|e| err("Rate", e))?;
            t.SetUINT64(&MF_MT_PIXEL_ASPECT_RATIO, pack(1, 1)).map_err(|e| err("Aspect", e))?;
            Ok(())
        };
        let out_type = MFCreateMediaType().map_err(|e| err("Media type", e))?;
        common(&out_type, &MFVideoFormat_H264)?;
        out_type.SetUINT32(&MF_MT_AVG_BITRATE, bitrate(w, h, fps)).map_err(|e| err("Bitrate", e))?;
        let stream = writer.AddStream(&out_type).map_err(|e| err("AddStream", e))?;
        let in_type = MFCreateMediaType().map_err(|e| err("Media type", e))?;
        common(&in_type, &MFVideoFormat_RGB32)?;
        // Top-down rows.
        in_type.SetUINT32(&MF_MT_DEFAULT_STRIDE, w * 4).map_err(|e| err("Stride", e))?;
        writer.SetInputMediaType(stream, &in_type, None).map_err(|e| err("This machine can't encode H.264", e))?;
        writer.BeginWriting().map_err(|e| err("BeginWriting", e))?;

        let mut t100ns: i64 = 0;
        let mut write = |frame: image::Frame| -> Result<(), String> {
            let (num, den) = frame.delay().numer_denom_ms();
            let ms = if den == 0 || num == 0 { DEFAULT_GIF_FRAME_MS } else { (num / den).max(MIN_GIF_FRAME_MS) };
            let img = if frame.buffer().dimensions() == (w, h) {
                frame.into_buffer()
            } else {
                image::imageops::resize(frame.buffer(), w, h, image::imageops::FilterType::Lanczos3)
            };
            let len = (w * h * 4) as usize;
            let buf = MFCreateMemoryBuffer(len as u32).map_err(|e| err("Buffer", e))?;
            let mut ptr = std::ptr::null_mut();
            buf.Lock(&mut ptr, None, None).map_err(|e| err("Lock", e))?;
            let dst = std::slice::from_raw_parts_mut(ptr, len);
            for (d, p) in dst.chunks_exact_mut(4).zip(img.pixels()) {
                // BGRA, composited over black where the GIF is transparent.
                let a = p.0[3] as u32;
                let c = |v: u8| ((v as u32 * a) / 255) as u8;
                d.copy_from_slice(&[c(p.0[2]), c(p.0[1]), c(p.0[0]), 255]);
            }
            let _ = buf.Unlock();
            buf.SetCurrentLength(len as u32).map_err(|e| err("Length", e))?;
            let sample = MFCreateSample().map_err(|e| err("Sample", e))?;
            sample.AddBuffer(&buf).map_err(|e| err("AddBuffer", e))?;
            sample.SetSampleTime(t100ns).map_err(|e| err("Time", e))?;
            let dur = ms as i64 * 10_000;
            sample.SetSampleDuration(dur).map_err(|e| err("Duration", e))?;
            writer.WriteSample(stream, &sample).map_err(|e| err("WriteSample", e))?;
            t100ns += dur;
            Ok(())
        };
        let result = (|| {
            write(first)?;
            for frame in frames {
                write(frame.map_err(|e| e.to_string())?)?;
            }
            Ok(())
        })();
        let result = result.and_then(|()| writer.Finalize().map_err(|e| err("Finalize", e)));
        if result.is_err() {
            drop(writer);
            let _ = std::fs::remove_file(out);
        }
        result
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sizes_fit_and_stay_even() {
        assert_eq!(fit_even(3840, 2160), (1920, 1080));
        assert_eq!(fit_even(1000, 501), (1000, 500));
        assert_eq!(fit_even(640, 360), (640, 360));
    }

    #[test]
    fn bitrate_is_bounded() {
        assert_eq!(bitrate(16, 16, 1), 1_000_000);
        assert_eq!(bitrate(1920, 1080, 30), 4_354_560);
        assert_eq!(bitrate(7680, 4320, 60), 6_000_000);
    }
}
