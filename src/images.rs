//! Inline images (iTerm2's protocol): `OSC 1337 ; File=<args> : <base64>`.
//!
//! Only images marked `inline=1` are shown; the protocol's other use, saving
//! a file to disk, is deliberately not implemented. Decoding is done by the
//! `image` crate (PNG, JPEG, GIF, WebP, BMP). Animated GIF, PNG and WebP
//! files play.

use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use base64::Engine;

/// A decoded picture, shared by the terminal that shows it and the GPU.
pub struct Image {
    /// Unique for the life of the app.
    pub id: u64,
    pub width: u32,
    pub height: u32,
    /// Straight-alpha RGBA.
    pub rgba: Vec<u8>,
}

/// A moving picture: its frames, each an image of the same size, and when
/// each one ends, counted from the start of a loop.
pub struct Animation {
    pub frames: Vec<std::sync::Arc<Image>>,
    ends: Vec<Duration>,
}

impl Animation {
    /// The frame to show `elapsed` after the animation started (it loops
    /// forever), and how long until the next one is due.
    pub fn frame_at(&self, elapsed: Duration) -> (&std::sync::Arc<Image>, Duration) {
        let total = self.ends.last().copied().unwrap_or(Duration::from_millis(100)).max(Duration::from_millis(1));
        let into = Duration::from_nanos((elapsed.as_nanos() % total.as_nanos()) as u64);
        let index = self.ends.partition_point(|end| *end <= into).min(self.frames.len() - 1);
        (&self.frames[index], self.ends[index].saturating_sub(into).max(Duration::from_millis(1)))
    }

    /// Decoded size of all frames, in bytes.
    pub fn bytes(&self) -> usize {
        self.frames.iter().map(|f| f.rgba.len()).sum()
    }
}

/// Animations larger than this per side, or needing more memory than this
/// for all their frames, are shown as a still of their first frame.
const MAX_ANIMATED_SIDE: u32 = 2048;
const MAX_ANIMATION_BYTES: usize = 192 << 20;

/// Decode an image file that may be animated (GIF, APNG, animated WebP).
/// Returns its first frame and, if it moves, the whole animation.
pub fn decode_animated(bytes: &[u8]) -> Option<(Image, Option<Animation>)> {
    use image::codecs::{gif::GifDecoder, png::PngDecoder, webp::WebPDecoder};
    use image::{AnimationDecoder, ImageDecoder, ImageFormat};
    let cursor = || std::io::Cursor::new(bytes);
    let small = |size: (u32, u32)| size.0.max(size.1) <= MAX_ANIMATED_SIDE;
    let frames = match image::guess_format(bytes).ok()? {
        ImageFormat::Gif => GifDecoder::new(cursor()).ok().filter(|d| small(d.dimensions())).map(|d| d.into_frames()),
        ImageFormat::Png => PngDecoder::new(cursor())
            .ok()
            .filter(|d| small(d.dimensions()) && d.is_apng().unwrap_or(false))
            .and_then(|d| d.apng().ok())
            .map(|d| d.into_frames()),
        ImageFormat::WebP => WebPDecoder::new(cursor())
            .ok()
            .filter(|d| small(d.dimensions()) && d.has_animation())
            .map(|d| d.into_frames()),
        _ => None,
    };

    let mut animation = Animation { frames: Vec::new(), ends: Vec::new() };
    let (mut clock, mut budget) = (Duration::ZERO, MAX_ANIMATION_BYTES);
    // A frame that fails to decode ends the animation there.
    for frame in frames.into_iter().flatten().map_while(Result::ok).take(2000) {
        let (numer, denom) = frame.delay().numer_denom_ms();
        let mut delay = Duration::from_secs_f64(numer as f64 / denom.max(1) as f64 / 1000.0);
        // Like browsers: "as fast as possible" means ten frames a second.
        if delay < Duration::from_millis(11) {
            delay = Duration::from_millis(100);
        }
        let pixels = frame.into_buffer();
        let (width, height) = pixels.dimensions();
        let rgba = pixels.into_raw();
        if rgba.len() > budget || width == 0 || height == 0 {
            break;
        }
        budget -= rgba.len();
        clock += delay;
        animation.frames.push(std::sync::Arc::new(from_rgba(width, height, rgba)));
        animation.ends.push(clock);
    }
    if animation.frames.len() < 2 {
        return decode(bytes).map(|image| (image, None));
    }
    let first = &animation.frames[0];
    let still = from_rgba(first.width, first.height, first.rgba.clone());
    Some((still, Some(animation)))
}

/// Longest side kept; larger pictures are scaled down when they arrive.
const MAX_SIDE: u32 = 4096;

/// One requested dimension of an image.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Dim {
    Auto,
    Cells(f32),
    Pixels(f32),
    Percent(f32),
}

#[derive(Clone, PartialEq, Debug)]
pub struct Args {
    pub inline: bool,
    pub width: Dim,
    pub height: Dim,
    pub preserve_aspect: bool,
}

/// Parse the `key=value;key=value` part of a `File=` sequence.
pub fn parse_args(args: &str) -> Args {
    let mut out = Args { inline: false, width: Dim::Auto, height: Dim::Auto, preserve_aspect: true };
    let dim = |v: &str| {
        let number = |s: &str| s.trim().parse::<f32>().ok().filter(|n| n.is_finite() && *n > 0.0);
        if let Some(px) = v.strip_suffix("px") {
            number(px).map_or(Dim::Auto, Dim::Pixels)
        } else if let Some(percent) = v.strip_suffix('%') {
            number(percent).map_or(Dim::Auto, Dim::Percent)
        } else {
            number(v).map_or(Dim::Auto, Dim::Cells)
        }
    };
    for (key, value) in args.split(';').filter_map(|pair| pair.split_once('=')) {
        match key.trim() {
            "inline" => out.inline = value.trim() == "1",
            "width" => out.width = dim(value),
            "height" => out.height = dim(value),
            "preserveAspectRatio" => out.preserve_aspect = value.trim() != "0",
            _ => {}
        }
    }
    out
}

/// Decode base64 leniently: padding optional, whitespace ignored.
pub fn decode_base64(data: &[u8]) -> Option<Vec<u8>> {
    use base64::engine::{DecodePaddingMode, GeneralPurpose, GeneralPurposeConfig};
    let config = GeneralPurposeConfig::new().with_decode_padding_mode(DecodePaddingMode::Indifferent);
    let engine = GeneralPurpose::new(&base64::alphabet::STANDARD, config);
    let clean: Vec<u8> = data.iter().copied().filter(|b| !b.is_ascii_whitespace()).collect();
    engine.decode(clean).ok()
}

fn next_id() -> u64 {
    static NEXT_ID: AtomicU64 = AtomicU64::new(1);
    NEXT_ID.fetch_add(1, Ordering::Relaxed)
}

/// An image from pixels already decoded (straight-alpha RGBA).
pub fn from_rgba(width: u32, height: u32, rgba: Vec<u8>) -> Image {
    Image { id: next_id(), width, height, rgba }
}

/// Decode an image file. Returns `None` for anything that is not an image
/// in a supported format, or is unreasonably large.
pub fn decode(bytes: &[u8]) -> Option<Image> {
    let mut reader = image::ImageReader::new(std::io::Cursor::new(bytes)).with_guessed_format().ok()?;
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(16_384);
    limits.max_image_height = Some(16_384);
    limits.max_alloc = Some(512 << 20);
    reader.limits(limits);
    let mut picture = reader.decode().ok()?;
    if picture.width().max(picture.height()) > MAX_SIDE {
        picture = picture.resize(MAX_SIDE, MAX_SIDE, image::imageops::FilterType::Triangle);
    }
    let rgba = picture.into_rgba8();
    let (width, height) = rgba.dimensions();
    if width == 0 || height == 0 {
        return None;
    }
    Some(from_rgba(width, height, rgba.into_raw()))
}

/// How many pixels wide and high to show an image, given what was asked.
/// `natural` is the picture's own size, `cell` one cell's size, `grid` the
/// terminal's size in cells and `room` the width left on the cursor's line,
/// all in pixels except `grid`. `scale` is pixels per point.
pub fn display_size(
    args: &Args,
    natural: (f32, f32),
    cell: (f32, f32),
    grid: (usize, usize),
    room: f32,
    scale: f32,
) -> (f32, f32) {
    let (nw, nh) = (natural.0 * scale, natural.1 * scale);
    let resolve = |dim: Dim, cell: f32, cells: usize| match dim {
        Dim::Auto => None,
        Dim::Cells(n) => Some(n * cell),
        Dim::Pixels(px) => Some(px * scale),
        Dim::Percent(p) => Some(p / 100.0 * cells as f32 * cell),
    };
    let wanted = (resolve(args.width, cell.0, grid.0), resolve(args.height, cell.1, grid.1));
    let (mut w, mut h) = match wanted {
        (None, None) => (nw, nh),
        (Some(w), None) => (w, w * nh / nw),
        (None, Some(h)) => (h * nw / nh, h),
        (Some(w), Some(h)) if args.preserve_aspect => {
            let fit = (w / nw).min(h / nh);
            (nw * fit, nh * fit)
        }
        (Some(w), Some(h)) => (w, h),
    };
    // Never wider than the space left on the line.
    if w > room {
        if args.preserve_aspect || wanted.1.is_none() {
            h *= room / w;
        }
        w = room;
    }
    (w.max(1.0), h.max(1.0))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_arguments() {
        let args = parse_args("name=Zm9v;size=123;width=40;height=50%;preserveAspectRatio=0;inline=1");
        assert_eq!(args, Args { inline: true, width: Dim::Cells(40.0), height: Dim::Percent(50.0), preserve_aspect: false });
        let args = parse_args("width=120px;height=auto");
        assert_eq!((args.inline, args.width, args.height, args.preserve_aspect), (false, Dim::Pixels(120.0), Dim::Auto, true));
        assert_eq!(parse_args("width=-3;height=bogus").width, Dim::Auto);
    }

    #[test]
    fn sizes_images() {
        let args = |s: &str| parse_args(s);
        let size = |a: &str, natural| display_size(&args(a), natural, (10.0, 20.0), (80, 24), 800.0, 2.0);
        // Its own size, in points.
        assert_eq!(size("", (100.0, 50.0)), (200.0, 100.0));
        // Too wide: scaled down to the line, keeping its shape.
        assert_eq!(size("", (1000.0, 500.0)), (800.0, 400.0));
        // One dimension given: the other follows.
        assert_eq!(size("width=20", (100.0, 50.0)), (200.0, 100.0));
        assert_eq!(size("height=2", (100.0, 50.0)), (80.0, 40.0));
        assert_eq!(size("width=50%", (100.0, 100.0)), (400.0, 400.0));
        assert_eq!(size("width=30px", (100.0, 50.0)), (60.0, 30.0));
        // Both given: fitted inside, or stretched if asked.
        assert_eq!(size("width=20;height=20", (100.0, 50.0)), (200.0, 100.0));
        assert_eq!(size("width=20;height=20;preserveAspectRatio=0", (100.0, 50.0)), (200.0, 400.0));
    }

    #[test]
    fn decodes_animations() {
        use image::codecs::gif::{GifEncoder, Repeat};
        use image::{Delay, Frame, RgbaImage};
        // Three 4x2 frames: red for 50 ms, green for 200 ms, blue with no
        // delay given (which plays at ten frames a second).
        let colours = [[255, 0, 0, 255], [0, 255, 0, 255], [0, 0, 255, 255]];
        let delays = [50, 200, 0];
        let mut gif = Vec::new();
        {
            let mut encoder = GifEncoder::new(&mut gif);
            encoder.set_repeat(Repeat::Infinite).unwrap();
            for (colour, delay) in colours.iter().zip(delays) {
                let pixels = RgbaImage::from_pixel(4, 2, image::Rgba(*colour));
                encoder.encode_frame(Frame::from_parts(pixels, 0, 0, Delay::from_numer_denom_ms(delay, 1))).unwrap();
            }
        }
        let (still, animation) = decode_animated(&gif).unwrap();
        let animation = animation.unwrap();
        assert_eq!((still.width, still.height, animation.frames.len()), (4, 2, 3));
        assert_eq!(&still.rgba[..4], &colours[0]);
        assert_eq!(animation.bytes(), 3 * 4 * 2 * 4);

        let ms = Duration::from_millis;
        let at = |t: u64| {
            let (frame, wait) = animation.frame_at(ms(t));
            (<[u8; 4]>::try_from(&frame.rgba[..4]).unwrap(), wait)
        };
        assert_eq!(at(0), (colours[0], ms(50)));
        assert_eq!(at(49), (colours[0], ms(1)));
        assert_eq!(at(50), (colours[1], ms(200)));
        assert_eq!(at(249), (colours[1], ms(1)));
        assert_eq!(at(250), (colours[2], ms(100)));
        // It loops: 350 ms is the start again.
        assert_eq!(at(350), (colours[0], ms(50)));
        assert_eq!(at(350 * 1000 + 60), (colours[1], ms(190)));
        // The plain decoder still gives the first frame.
        assert_eq!(&decode(&gif).unwrap().rgba[..4], &colours[0]);
    }

    #[test]
    fn decodes_images_and_rejects_junk() {
        // A 2x1 PNG: one red pixel, one half-transparent blue one.
        let mut png = Vec::new();
        {
            let mut encoder = png::Encoder::new(&mut png, 2, 1);
            encoder.set_color(png::ColorType::Rgba);
            encoder.set_depth(png::BitDepth::Eight);
            encoder.write_header().unwrap().write_image_data(&[255, 0, 0, 255, 0, 0, 255, 128]).unwrap();
        }
        let encoded = base64::engine::general_purpose::STANDARD.encode(&png);
        // Line breaks and missing padding are tolerated.
        let sloppy = format!("{}\n{}", &encoded[..10], encoded[10..].trim_end_matches('='));
        let image = decode(&decode_base64(sloppy.as_bytes()).unwrap()).unwrap();
        assert_eq!((image.width, image.height), (2, 1));
        assert_eq!(image.rgba, [255, 0, 0, 255, 0, 0, 255, 128]);
        assert!(decode(b"not an image").is_none());
        // A still image is not an animation.
        assert!(decode_animated(&png).unwrap().1.is_none());
        assert!(decode(&png[..20]).is_none());
        assert!(decode_base64(b"***").is_none());
    }
}
