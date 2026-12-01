//! Sixel graphics (`DCS … q … ST`), the DEC bitmap format still spoken by
//! many tools (ImageMagick, libsixel, gnuplot, chafa).
//!
//! The data is a stream of characters, each six pixels tall, with commands
//! to pick colours, repeat, and move to the next band. The decoder turns
//! it into an RGBA image; pixels never drawn stay transparent.

/// Largest picture accepted, per side.
const MAX_SIDE: usize = 4096;

/// The VT340's default colours, in percent.
const DEFAULT_PALETTE: [[u8; 3]; 16] = [
    [0, 0, 0], [20, 20, 80], [80, 13, 13], [20, 80, 20], [80, 20, 80], [20, 80, 80], [80, 80, 20],
    [53, 53, 53], [26, 26, 26], [33, 33, 60], [60, 26, 26], [33, 60, 33], [60, 33, 60], [33, 60, 60],
    [60, 60, 33], [80, 80, 80],
];

/// What the numbers being read belong to.
#[derive(Clone, Copy, PartialEq)]
enum Reading {
    Nothing,
    /// `!n`: repeat the next sixel n times.
    Repeat,
    /// `#n` or `#n;type;a;b;c`: select or define a colour.
    Color,
    /// `"pan;pad;width;height`: raster attributes.
    Raster,
}

pub struct Decoder {
    palette: Vec<[u8; 3]>,
    color: usize,
    /// RGBA, `width` pixels per row.
    pixels: Vec<u8>,
    width: usize,
    height: usize,
    /// Size the data declared, if it did.
    declared: (usize, usize),
    /// Furthest pixel actually drawn.
    used: (usize, usize),
    x: usize,
    y: usize,
    repeat: usize,
    reading: Reading,
    numbers: Vec<usize>,
    /// Whether the number being read has any digits yet.
    digits: bool,
}

impl Default for Decoder {
    fn default() -> Decoder {
        let scale = |c: [u8; 3]| c.map(|v| (v as u32 * 255 / 100) as u8);
        let mut palette: Vec<[u8; 3]> = DEFAULT_PALETTE.iter().map(|c| scale(*c)).collect();
        palette.resize(256, [0, 0, 0]);
        Decoder {
            palette,
            color: 0,
            pixels: Vec::new(),
            width: 0,
            height: 0,
            declared: (0, 0),
            used: (0, 0),
            x: 0,
            y: 0,
            repeat: 1,
            reading: Reading::Nothing,
            numbers: Vec::new(),
            digits: false,
        }
    }
}

impl Decoder {
    /// Feed one byte of sixel data.
    pub fn put(&mut self, byte: u8) {
        if self.reading != Reading::Nothing {
            match byte {
                b'0'..=b'9' => {
                    if !self.digits {
                        self.numbers.push(0);
                        self.digits = true;
                    }
                    let n = self.numbers.last_mut().unwrap();
                    *n = n.saturating_mul(10).saturating_add((byte - b'0') as usize).min(1 << 20);
                    return;
                }
                b';' => {
                    if !self.digits {
                        self.numbers.push(0);
                    }
                    self.digits = false;
                    return;
                }
                _ => self.finish_numbers(),
            }
        }
        match byte {
            b'!' => self.start(Reading::Repeat),
            b'#' => self.start(Reading::Color),
            b'"' => self.start(Reading::Raster),
            b'$' => self.x = 0,
            b'-' => {
                self.x = 0;
                self.y += 6;
            }
            0x3f..=0x7e => {
                let count = std::mem::replace(&mut self.repeat, 1);
                self.sixel(byte - 0x3f, count);
            }
            _ => {}
        }
    }

    fn start(&mut self, reading: Reading) {
        self.reading = reading;
        self.numbers.clear();
        self.digits = false;
    }

    fn finish_numbers(&mut self) {
        let n = |i: usize| self.numbers.get(i).copied().unwrap_or(0);
        match std::mem::replace(&mut self.reading, Reading::Nothing) {
            Reading::Repeat => self.repeat = n(0).clamp(1, MAX_SIDE),
            Reading::Color => {
                let index = n(0) % self.palette.len();
                if self.numbers.len() >= 5 {
                    self.palette[index] = match n(1) {
                        1 => hls_to_rgb(n(2), n(3), n(4)),
                        _ => [n(2), n(3), n(4)].map(|v| (v.min(100) * 255 / 100) as u8),
                    };
                }
                self.color = index;
            }
            Reading::Raster => {
                self.declared = (n(2).min(MAX_SIDE), n(3).min(MAX_SIDE));
                self.reserve(self.declared.0, self.declared.1);
            }
            Reading::Nothing => {}
        }
    }

    /// Grow the canvas to hold at least `width` x `height` pixels.
    fn reserve(&mut self, width: usize, height: usize) {
        let (width, height) = (width.min(MAX_SIDE), height.min(MAX_SIDE));
        if width > self.width {
            // Widen in steps, so a picture drawn column by column does not
            // reallocate for every one.
            let wider = width.max(self.width * 2).clamp(64, MAX_SIDE);
            let mut pixels = vec![0u8; wider * self.height * 4];
            for row in 0..self.height {
                let old = &self.pixels[row * self.width * 4..(row + 1) * self.width * 4];
                pixels[row * wider * 4..row * wider * 4 + old.len()].copy_from_slice(old);
            }
            (self.pixels, self.width) = (pixels, wider);
        }
        if height > self.height {
            self.height = height;
            self.pixels.resize(self.width * height * 4, 0);
        }
    }

    /// Draw one sixel (six pixels, top bit first) `count` times.
    fn sixel(&mut self, bits: u8, count: usize) {
        let (x0, x1) = (self.x.min(MAX_SIDE), (self.x + count).min(MAX_SIDE));
        self.x = x1;
        if bits == 0 || x1 <= x0 || self.y >= MAX_SIDE {
            return;
        }
        self.reserve(x1, self.y + 6);
        let [r, g, b] = self.palette[self.color];
        for bit in (0..6).filter(|bit| bits >> bit & 1 == 1) {
            let y = self.y + bit;
            if y >= self.height {
                break;
            }
            for pixel in self.pixels[(y * self.width + x0) * 4..(y * self.width + x1) * 4].chunks_exact_mut(4) {
                pixel.copy_from_slice(&[r, g, b, 255]);
            }
            self.used.1 = self.used.1.max(y + 1);
        }
        self.used.0 = self.used.0.max(x1);
    }

    /// The finished picture: width, height and RGBA pixels.
    pub fn finish(mut self) -> Option<(u32, u32, Vec<u8>)> {
        self.finish_numbers();
        let width = self.used.0.max(self.declared.0).min(self.width);
        let height = self.used.1.max(self.declared.1).min(self.height);
        if width == 0 || height == 0 || self.used == (0, 0) {
            return None;
        }
        let mut rgba = Vec::with_capacity(width * height * 4);
        for row in 0..height {
            rgba.extend_from_slice(&self.pixels[row * self.width * 4..(row * self.width + width) * 4]);
        }
        Some((width as u32, height as u32, rgba))
    }
}

/// DEC's hue-lightness-saturation: hue in degrees with blue at 0, the
/// other two in percent.
fn hls_to_rgb(h: usize, l: usize, s: usize) -> [u8; 3] {
    let (l, s) = (l.min(100) as f32 / 100.0, s.min(100) as f32 / 100.0);
    // Standard HSL has red at 0; DEC's wheel is rotated by 120 degrees.
    let h = ((h % 360) as f32 + 240.0) % 360.0;
    let c = (1.0 - (2.0 * l - 1.0).abs()) * s;
    let x = c * (1.0 - ((h / 60.0) % 2.0 - 1.0).abs());
    let (r, g, b) = match (h / 60.0) as u32 {
        0 => (c, x, 0.0),
        1 => (x, c, 0.0),
        2 => (0.0, c, x),
        3 => (0.0, x, c),
        4 => (x, 0.0, c),
        _ => (c, 0.0, x),
    };
    let m = l - c / 2.0;
    [r, g, b].map(|v| ((v + m) * 255.0).round().clamp(0.0, 255.0) as u8)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn decode(data: &str) -> Option<(u32, u32, Vec<u8>)> {
        let mut decoder = Decoder::default();
        data.bytes().for_each(|b| decoder.put(b));
        decoder.finish()
    }

    #[test]
    fn decodes_sixels() {
        // Colour 1 red, colour 2 blue (given in HLS). First band: four red
        // columns with all six pixels (`~`), then, on the same band, two
        // blue columns with only the top pixel (`@`). Second band: one red
        // sixel with the bottom pixel only (`_`).
        let (w, h, px) = decode("#1;2;100;0;0#2;1;0;50;100#1!4~$#2!2@-#1_").unwrap();
        assert_eq!((w, h), (4, 12));
        let at = |x: usize, y: usize| <[u8; 4]>::try_from(&px[(y * 4 + x) * 4..][..4]).unwrap();
        assert_eq!(at(0, 0), [0, 0, 255, 255]);
        assert_eq!(at(1, 0), [0, 0, 255, 255]);
        assert_eq!(at(2, 0), [255, 0, 0, 255]);
        assert_eq!(at(0, 1), [255, 0, 0, 255]);
        assert_eq!(at(3, 5), [255, 0, 0, 255]);
        // Second band: only its bottom pixel is set; the rest is clear.
        assert_eq!(at(0, 11), [255, 0, 0, 255]);
        assert_eq!(at(0, 6), [0, 0, 0, 0]);
        assert_eq!(at(1, 11), [0, 0, 0, 0]);

        // A declared size is honoured even where nothing is drawn.
        let (w, h, px) = decode("\"1;1;10;8#0~").unwrap();
        assert_eq!((w, h, px.len()), (10, 8, 320));
        assert_eq!(px[3], 255);
        assert_eq!(px[4 * 9 + 3], 0);

        // Nothing drawn, or nonsense: no image. Huge repeats are bounded.
        assert!(decode("").is_none());
        assert!(decode("#1;2;0;0;0$-").is_none());
        let (w, _, _) = decode("!999999999~").unwrap();
        assert_eq!(w as usize, MAX_SIDE);
    }

    #[test]
    fn converts_hls() {
        assert_eq!(hls_to_rgb(0, 50, 100), [0, 0, 255]);
        assert_eq!(hls_to_rgb(120, 50, 100), [255, 0, 0]);
        assert_eq!(hls_to_rgb(240, 50, 100), [0, 255, 0]);
        assert_eq!(hls_to_rgb(0, 100, 0), [255, 255, 255]);
    }
}
