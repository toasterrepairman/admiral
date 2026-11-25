//! Emote image decoding, kept free of GTK so it can be checked from a plain
//! binary. Every frame comes out as straight-alpha RGBA8 the size of the whole
//! canvas, however the file stores it.
use std::fmt;
use std::io::Cursor;
use std::time::Duration;

use image::{AnimationDecoder, ImageDecoder};

/// The most pixels a canvas may have.
const MAX_CANVAS_PIXELS: u64 = 1024 * 1024;
/// The most pixels all the frames of one file may add up to.
const MAX_FRAME_PIXELS: u64 = 32 * 1024 * 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Format {
    Png,
    Gif,
    WebP,
}

/// How long the single frame of a still image stays on screen.
pub const FOREVER: Duration = Duration::from_millis(u32::MAX as u64);

#[derive(Clone, Debug)]
pub struct DecodedFrame {
    /// How long the frame stays on screen.
    pub delay: Duration,
    /// Straight-alpha RGBA8 pixels, `width * 4` bytes per row.
    pub rgba: Vec<u8>,
}

#[derive(Clone, Debug)]
pub struct Decoded {
    pub format: Format,
    pub width: u32,
    pub height: u32,
    /// Complete frames in display order.
    pub frames: Vec<DecodedFrame>,
}

#[derive(Debug)]
pub enum Error {
    Image(image::ImageError),
    Unsupported(String),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::Image(error) => write!(f, "{error}"),
            Error::Unsupported(what) => write!(f, "unsupported image: {what}"),
        }
    }
}

impl std::error::Error for Error {}

impl From<image::ImageError> for Error {
    fn from(error: image::ImageError) -> Self {
        Error::Image(error)
    }
}

/// Decodes a PNG, GIF or WebP emote file.
pub fn decode(bytes: &[u8]) -> Result<Decoded, Error> {
    let format = image::guess_format(bytes)
        .map_err(|_| Error::Unsupported("not a PNG, GIF or WebP".into()))?;
    match format {
        // One frame. (APNG would show its first frame; none of the three
        // providers serves it.)
        image::ImageFormat::Png => still(bytes, Format::Png, image::ImageFormat::Png),
        // The frame iterator of `image` lays the frames of a GIF out itself,
        // disposal included.
        image::ImageFormat::Gif => compose(
            image::codecs::gif::GifDecoder::new(Cursor::new(bytes))?,
            Format::Gif,
        ),
        image::ImageFormat::WebP => webp::decode(bytes),
        other => Err(Error::Unsupported(format!("{other:?}"))),
    }
}

/// Reads a decoder that yields whole frames.
fn still(bytes: &[u8], format: Format, kind: image::ImageFormat) -> Result<Decoded, Error> {
    let image = image::load_from_memory_with_format(bytes, kind)?.into_rgba8();
    let (width, height) = (image.width(), image.height());
    check_canvas(width, height)?;
    Ok(Decoded {
        format,
        width,
        height,
        frames: vec![DecodedFrame {
            delay: FOREVER,
            rgba: image.into_raw(),
        }],
    })
}

/// Collects the frames a decoder yields. `image` hands over the frames of a
/// GIF whole, disposal included.
fn compose<'a, D>(decoder: D, format: Format) -> Result<Decoded, Error>
where
    D: ImageDecoder + AnimationDecoder<'a>,
{
    let (width, height) = decoder.dimensions();
    check_canvas(width, height)?;
    let mut canvas = image::RgbaImage::new(width, height);
    let mut frames = Vec::new();
    for frame in decoder.into_frames() {
        let frame = frame?;
        let (numer, denom) = frame.delay().numer_denom_ms();
        let ms = f64::from(numer) / f64::from(denom.max(1));
        // Browsers treat a GIF frame of 10 ms or less as 100 ms.
        let delay_ms = if format == Format::Gif && ms <= 10.0 {
            100.0
        } else {
            ms
        };
        image::imageops::replace(
            &mut canvas,
            frame.buffer(),
            i64::from(frame.left()),
            i64::from(frame.top()),
        );
        frames.push(DecodedFrame {
            delay: Duration::from_secs_f64(delay_ms / 1000.0),
            rgba: canvas.clone().into_raw(),
        });
    }
    if frames.is_empty() {
        return Err(Error::Unsupported("no frames".into()));
    }
    check_total(width, height, frames.len())?;
    Ok(Decoded {
        format,
        width,
        height,
        frames,
    })
}

fn check_canvas(width: u32, height: u32) -> Result<(), Error> {
    if u64::from(width) * u64::from(height) > MAX_CANVAS_PIXELS {
        return Err(Error::Unsupported(format!("{width}x{height} canvas")));
    }
    Ok(())
}

fn check_total(width: u32, height: u32, frames: usize) -> Result<(), Error> {
    if u64::from(width) * u64::from(height) * frames as u64 > MAX_FRAME_PIXELS {
        return Err(Error::Unsupported(format!(
            "{frames} frames of {width}x{height}"
        )));
    }
    Ok(())
}

/// An unsigned 24-bit little-endian number.
fn u24(bytes: [u8; 3]) -> u32 {
    u32::from_le_bytes([bytes[0], bytes[1], bytes[2], 0])
}

/// Splits the first chunk off a list of RIFF chunks: its kind, its body and
/// the chunks after it. A chunk is a kind, a little-endian size and a body,
/// padded to an even length; a body that runs past the end makes the list
/// empty.
fn first_chunk(bytes: &[u8]) -> Option<(&[u8; 4], &[u8], &[u8])> {
    let kind: &[u8; 4] = bytes.get(..4)?.try_into().ok()?;
    let size = u32::from_le_bytes(bytes.get(4..8)?.try_into().ok()?) as usize;
    let body = bytes.get(8..8 + size)?;
    let mut after = 8 + size;
    // The pad byte of an odd-sized body is left out by some encoders; a kind
    // is always four printable characters, a pad byte never.
    if size & 1 == 1
        && bytes
            .get(after)
            .is_some_and(|byte| !(0x20..=0x7e).contains(byte))
    {
        after += 1;
    }
    Some((kind, body, bytes.get(after..).unwrap_or(&[])))
}

mod webp {
    use super::{
        Decoded, DecodedFrame, Error, Format, check_canvas, check_total, first_chunk, u24,
    };
    use std::time::Duration;

    /// A frame as its `ANMF` chunk describes it.
    struct Frame<'a> {
        x: u32,
        y: u32,
        width: u32,
        height: u32,
        delay: Duration,
        /// Whether it is alpha-blended over the canvas; otherwise it is
        /// written over it.
        blend: bool,
        /// Whether its rectangle is cleared after it has been shown.
        dispose: bool,
        /// Its sub-chunks.
        data: &'a [u8],
    }

    /// A rectangle of the canvas.
    struct Rectangle {
        x: u32,
        y: u32,
        width: u32,
        height: u32,
    }

    pub fn decode(bytes: &[u8]) -> Result<Decoded, Error> {
        // `guess_format` has seen "RIFF" and "WEBP".
        let mut rest = bytes.get(12..).ok_or_else(|| truncated())?;
        let mut canvas = None;
        let mut frames = Vec::new();
        while let Some((kind, body, tail)) = first_chunk(rest) {
            rest = tail;
            match kind {
                // The canvas size is stored minus one.
                b"VP8X" => {
                    let field = |at: usize| {
                        body.get(at..at + 3)
                            .and_then(|bytes| <[u8; 3]>::try_from(bytes).ok())
                            .map(u24)
                    };
                    if let (Some(width), Some(height)) = (field(4), field(7)) {
                        canvas = Some((width + 1, height + 1));
                    }
                }
                b"ANMF" => frames.push(frame(body)?),
                _ => {}
            }
        }
        match canvas {
            // The frames of an animation are laid out here: `image` leaves a
            // disposed frame on the canvas unless it is told a background
            // colour, and clears the wrong pixels of a frame without alpha.
            Some(canvas) if !frames.is_empty() => animate(canvas, frames),
            // A still, simple or extended.
            _ => super::still(bytes, Format::WebP, image::ImageFormat::WebP),
        }
    }

    fn truncated() -> Error {
        Error::Unsupported("truncated WebP".into())
    }

    /// Reads an `ANMF` body. The offsets are stored halved, the sizes minus
    /// one; the flags hold "do not blend" in bit 1 and "dispose to
    /// background" in bit 0.
    fn frame(body: &[u8]) -> Result<Frame<'_>, Error> {
        if body.len() < 16 {
            return Err(truncated());
        }
        let field = |at: usize| u32::from_le_bytes([body[at], body[at + 1], body[at + 2], 0]);
        let flags = body[15];
        Ok(Frame {
            x: field(0) * 2,
            y: field(3) * 2,
            width: field(6) + 1,
            height: field(9) + 1,
            delay: Duration::from_millis(u64::from(field(12))),
            blend: flags & 0x02 == 0,
            dispose: flags & 0x01 != 0,
            data: &body[16..],
        })
    }

    /// Decodes the data of a frame, an optional alpha chunk and one bitstream
    /// chunk, into straight-alpha pixels.
    fn pixels(frame: &Frame) -> Result<Vec<u8>, Error> {
        let mut file = b"RIFF\0\0\0\0WEBP".to_vec();
        let mut chunks = Vec::new();
        let (mut alpha, mut lossless, mut bitstream) = (false, false, false);
        let mut rest = frame.data;
        while let Some((kind, body, tail)) = first_chunk(rest) {
            rest = tail;
            match kind {
                b"ALPH" => alpha = true,
                b"VP8L" => {
                    lossless = true;
                    bitstream = true;
                }
                b"VP8 " => bitstream = true,
                _ => continue,
            }
            chunks.extend_from_slice(kind);
            chunks.extend_from_slice(&(body.len() as u32).to_le_bytes());
            chunks.extend_from_slice(body);
            // Every chunk is padded to an even length.
            chunks.extend(std::iter::repeat_n(0, body.len() & 1));
        }
        if !bitstream {
            return Err(Error::Unsupported("WebP frame without a bitstream".into()));
        }
        if !lossless {
            // A lossy frame needs the extended header, as `image` takes the
            // alpha of one from its flags.
            file.extend_from_slice(b"VP8X");
            file.extend_from_slice(&10u32.to_le_bytes());
            file.push(if alpha { 0x10 } else { 0 });
            file.extend_from_slice(&[0; 3]);
            for edge in [frame.width, frame.height] {
                file.extend_from_slice(&(edge - 1).to_le_bytes()[..3]);
            }
        }
        file.extend_from_slice(&chunks);
        let size = (file.len() - 8) as u32;
        file[4..8].copy_from_slice(&size.to_le_bytes());
        let rgba =
            image::load_from_memory_with_format(&file, image::ImageFormat::WebP)?.into_rgba8();
        if (rgba.width(), rgba.height()) != (frame.width, frame.height) {
            return Err(Error::Unsupported(
                "WebP frame that disagrees with its header".into(),
            ));
        }
        Ok(rgba.into_raw())
    }

    /// Shows the frames in turn on a transparent canvas, as the WebP
    /// specification says: dispose of the frame before, blend or write over,
    /// show, and remember this frame's disposal. The background colour of the
    /// file is a hint that is left unused, so that a disposed rectangle shows
    /// what is behind the emote.
    fn animate((width, height): (u32, u32), frames: Vec<Frame<'_>>) -> Result<Decoded, Error> {
        check_canvas(width, height)?;
        check_total(width, height, frames.len())?;
        let row_bytes = width as usize * 4;
        let mut canvas = vec![0; row_bytes * height as usize];
        let mut shown = Vec::with_capacity(frames.len());
        let mut disposed: Option<Rectangle> = None;
        for frame in frames {
            let rectangle = Rectangle {
                x: frame.x,
                y: frame.y,
                width: frame.width,
                height: frame.height,
            };
            let rgba = pixels(&frame)?;
            if let Some(before) = disposed.take() {
                clear(&mut canvas, row_bytes, height, &before);
            }
            // A frame that reaches past the canvas is cut off there.
            let x = (frame.x as usize).min(row_bytes / 4);
            let y = (frame.y as usize).min(height as usize);
            let to = (x + frame.width as usize).min(row_bytes / 4);
            let bottom = (y + frame.height as usize).min(height as usize);
            let rows = canvas.chunks_exact_mut(row_bytes).take(bottom).skip(y);
            for (row, line) in rows.enumerate() {
                let source = &rgba[row * frame.width as usize * 4..][..frame.width as usize * 4];
                for (target, source) in line[x * 4..to * 4]
                    .chunks_exact_mut(4)
                    .zip(source.chunks_exact(4))
                {
                    if frame.blend {
                        blend(source, target);
                    } else {
                        target.copy_from_slice(source);
                    }
                }
            }
            shown.push(DecodedFrame {
                delay: frame.delay,
                rgba: canvas.clone(),
            });
            if frame.dispose {
                disposed = Some(rectangle);
            }
        }
        Ok(Decoded {
            format: Format::WebP,
            width,
            height,
            frames: shown,
        })
    }

    /// Makes a rectangle of the canvas transparent, cut off at its edges.
    fn clear(canvas: &mut [u8], row_bytes: usize, height: u32, rectangle: &Rectangle) {
        let x = (rectangle.x as usize).min(row_bytes / 4);
        let y = (rectangle.y as usize).min(height as usize);
        let to = (x + rectangle.width as usize).min(row_bytes / 4);
        let bottom = (y + rectangle.height as usize).min(height as usize);
        for line in canvas.chunks_exact_mut(row_bytes).take(bottom).skip(y) {
            line[x * 4..to * 4].fill(0);
        }
    }

    /// Blends one straight-alpha pixel over another, by the formula of the
    /// specification: the result's alpha is `a + b * (1 - a / 255)` and each
    /// colour `(source * a + target * b * (1 - a / 255)) / alpha`, for the
    /// source alpha `a` and the target alpha `b`.
    fn blend(source: &[u8], target: &mut [u8]) {
        let a = u32::from(source[3]);
        let b = u32::from(target[3]) * (255 - a) / 255;
        let alpha = a + b;
        target[3] = alpha as u8;
        if alpha == 0 {
            target[..3].fill(0);
            return;
        }
        for colour in 0..3 {
            target[colour] =
                ((u32::from(source[colour]) * a + u32::from(target[colour]) * b) / alpha) as u8;
        }
    }
}

impl Decoded {
    pub fn is_animated(&self) -> bool {
        self.frames.len() > 1
    }

    /// Decoded pixels held in memory for all frames, in bytes.
    pub fn rgba_bytes(&self) -> usize {
        self.frames.iter().map(|frame| frame.rgba.len()).sum()
    }

    /// Shortest and longest frame delay.
    pub fn delay_range(&self) -> Option<(Duration, Duration)> {
        let mut delays = self.frames.iter().map(|frame| frame.delay);
        let first = delays.next()?;
        Some(delays.fold((first, first), |(low, high), delay| {
            (low.min(delay), high.max(delay))
        }))
    }

    /// Time one pass through all frames takes.
    pub fn loop_duration(&self) -> Duration {
        self.frames
            .iter()
            .fold(Duration::ZERO, |sum, frame| sum.saturating_add(frame.delay))
    }
}
