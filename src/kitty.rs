//! The kitty graphics protocol: `APC G <keys> ; <base64 data> ST`.
//!
//! This module parses the control keys and decodes pixel data; the terminal
//! keeps the images and places them. Supported: transmitting PNG or raw
//! RGB/RGBA data directly (optionally zlib-compressed, optionally in
//! chunks), displaying with a size in cells or a source rectangle, queries,
//! and deleting. Not supported: reading files or shared memory named by the
//! program, animation, and Unicode placeholders.

use crate::images::{self, Image};

/// The keys of one command. Unknown keys are ignored; missing ones are 0.
#[derive(Clone, Default, Debug, PartialEq)]
pub struct Command {
    /// `a`: t transmit, T transmit and display, p display, d delete, q query.
    pub action: u8,
    /// `f`: 24 (RGB), 32 (RGBA, the default) or 100 (PNG).
    pub format: u32,
    /// `t`: d (direct, the default), or a file/shared-memory medium.
    pub medium: u8,
    /// `o`: z if the data is zlib-compressed.
    pub compression: u8,
    /// `s`, `v`: size of raw pixel data.
    pub width: u32,
    pub height: u32,
    /// `i`, `I`, `p`: image id, image number, placement id.
    pub id: u32,
    pub number: u32,
    pub placement: u32,
    /// `m`: more chunks follow.
    pub more: bool,
    /// `q`: 1 suppresses OK replies, 2 all replies.
    pub quiet: u32,
    /// `c`, `r`: size to display at, in cells.
    pub cols: u32,
    pub rows: u32,
    /// `x`, `y`, `w`, `h`: part of the image to show, in pixels.
    pub source: (u32, u32, u32, u32),
    /// `C`: 1 leaves the cursor where it was.
    pub keep_cursor: bool,
    /// `d`: what to delete.
    pub delete: u8,
}

/// Parse the `key=value,key=value` part.
pub fn parse(control: &[u8]) -> Command {
    let mut c = Command { action: b't', format: 32, medium: b'd', delete: b'a', ..Command::default() };
    for pair in control.split(|b| *b == b',') {
        let Some(eq) = pair.iter().position(|b| *b == b'=') else { continue };
        let (key, value) = (&pair[..eq], &pair[eq + 1..]);
        let letter = value.first().copied().unwrap_or(0);
        let number = std::str::from_utf8(value).ok().and_then(|v| v.parse::<u32>().ok()).unwrap_or(0);
        match key {
            b"a" => c.action = letter,
            b"f" => c.format = number,
            b"t" => c.medium = letter,
            b"o" => c.compression = letter,
            b"s" => c.width = number,
            b"v" => c.height = number,
            b"i" => c.id = number,
            b"I" => c.number = number,
            b"p" => c.placement = number,
            b"m" => c.more = number == 1,
            b"q" => c.quiet = number,
            b"c" => c.cols = number,
            b"r" => c.rows = number,
            b"x" => c.source.0 = number,
            b"y" => c.source.1 = number,
            b"w" => c.source.2 = number,
            b"h" => c.source.3 = number,
            b"C" => c.keep_cursor = number == 1,
            b"d" => c.delete = letter,
            _ => {}
        }
    }
    c
}

/// Turn a command's (base64) payload into an image, or say why not in the
/// protocol's `CODE:message` form.
pub fn decode(command: &Command, payload: &[u8]) -> Result<Image, &'static str> {
    if command.medium != b'd' {
        // Files and shared memory named by terminal output are not read.
        return Err("ENOTSUP:only direct transmission (t=d) is supported");
    }
    let mut data = images::decode_base64(payload).ok_or("EINVAL:payload is not base64")?;
    if command.compression == b'z' {
        /// Largest image data accepted after decompression.
        const LIMIT: usize = 256 << 20;
        data = miniz_oxide::inflate::decompress_to_vec_zlib_with_limit(&data, LIMIT)
            .map_err(|_| "EINVAL:payload is not valid zlib data")?;
    }
    match command.format {
        100 => images::decode(&data).ok_or("EBADPNG:could not decode the image"),
        24 | 32 => {
            let (w, h) = (command.width as usize, command.height as usize);
            let bytes = (command.format / 8) as usize;
            if w == 0 || h == 0 || w > 16_384 || h > 16_384 || data.len() != w * h * bytes {
                return Err("EINVAL:pixel data does not match the given size");
            }
            let rgba = match bytes {
                4 => data,
                _ => data.chunks_exact(3).flat_map(|p| [p[0], p[1], p[2], 255]).collect(),
            };
            Ok(images::from_rgba(command.width, command.height, rgba))
        }
        _ => Err("EINVAL:unknown format"),
    }
}

/// The part of an image a command asks for (`x`, `y`, `w`, `h`), or the
/// image itself if it asks for all of it.
pub fn crop(image: &std::sync::Arc<Image>, source: (u32, u32, u32, u32)) -> std::sync::Arc<Image> {
    let (x, y, w, h) = source;
    let (x, y) = (x.min(image.width), y.min(image.height));
    let w = if w == 0 { image.width - x } else { w.min(image.width - x) };
    let h = if h == 0 { image.height - y } else { h.min(image.height - y) };
    if (x, y, w, h) == (0, 0, image.width, image.height) || w == 0 || h == 0 {
        return image.clone();
    }
    let mut rgba = Vec::with_capacity((w * h * 4) as usize);
    for row in y..y + h {
        let start = ((row * image.width + x) * 4) as usize;
        rgba.extend_from_slice(&image.rgba[start..start + (w * 4) as usize]);
    }
    std::sync::Arc::new(images::from_rgba(w, h, rgba))
}

#[cfg(test)]
mod tests {
    use super::*;
    use base64::Engine;

    fn b64(data: &[u8]) -> Vec<u8> {
        base64::engine::general_purpose::STANDARD.encode(data).into_bytes()
    }

    #[test]
    fn parses_control_keys() {
        let c = parse(b"a=T,f=24,s=10,v=20,i=7,p=3,m=1,q=2,c=4,r=2,C=1,x=1,y=2,w=3,h=4,o=z,zz=9");
        assert_eq!((c.action, c.format, c.width, c.height, c.id, c.placement), (b'T', 24, 10, 20, 7, 3));
        assert_eq!((c.more, c.quiet, c.cols, c.rows, c.keep_cursor, c.compression), (true, 2, 4, 2, true, b'z'));
        assert_eq!(c.source, (1, 2, 3, 4));
        let c = parse(b"");
        assert_eq!((c.action, c.format, c.medium, c.delete, c.more), (b't', 32, b'd', b'a', false));
        assert_eq!(parse(b"a=d,d=I,i=5").delete, b'I');
    }

    #[test]
    fn decodes_pixel_data() {
        let rgb = [255, 0, 0, 0, 255, 0];
        let image = decode(&parse(b"f=24,s=2,v=1"), &b64(&rgb)).unwrap();
        assert_eq!((image.width, image.height, image.rgba.as_slice()), (2, 1, &[255, 0, 0, 255, 0, 255, 0, 255][..]));
        // RGBA, compressed.
        let rgba = [1u8, 2, 3, 4].repeat(6);
        let packed = miniz_oxide::deflate::compress_to_vec_zlib(&rgba, 6);
        let image = decode(&parse(b"f=32,s=3,v=2,o=z"), &b64(&packed)).unwrap();
        assert_eq!(image.rgba, rgba);
        // Wrong size, bad data, and media that would mean reading files.
        assert!(decode(&parse(b"f=24,s=3,v=1"), &b64(&rgb)).is_err());
        assert!(decode(&parse(b"f=100"), &b64(b"not a png")).err().unwrap().starts_with("EBADPNG"));
        assert!(decode(&parse(b"f=32,s=1,v=1,o=z"), &b64(b"junk")).is_err());
        assert!(decode(&parse(b"f=100,t=f"), &b64(b"/etc/passwd")).err().unwrap().starts_with("ENOTSUP"));

        let whole = std::sync::Arc::new(images::from_rgba(3, 2, (0..24).collect()));
        let part = crop(&whole, (1, 0, 2, 1));
        assert_eq!((part.width, part.height, part.rgba.as_slice()), (2, 1, &[4, 5, 6, 7, 8, 9, 10, 11][..]));
        assert_eq!(crop(&whole, (0, 0, 0, 0)).id, whole.id);
    }
}
