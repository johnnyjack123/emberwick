//! Engine-agnostic OCR types and the `OcrEngine` trait.
//!
//! Nothing in here knows about ONNX or PaddleOCR, so a second backend
//! (e.g. Windows.Media.Ocr) can implement the same trait and the overlay code
//! never has to care which engine produced the boxes.

use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Point {
    pub x: f32,
    pub y: f32,
}

impl Point {
    pub const fn new(x: f32, y: f32) -> Self {
        Self { x, y }
    }

    pub fn lerp(self, other: Point, t: f32) -> Point {
        Point::new(self.x + (other.x - self.x) * t, self.y + (other.y - self.y) * t)
    }

    pub fn dist(self, other: Point) -> f32 {
        ((self.x - other.x).powi(2) + (self.y - other.y).powi(2)).sqrt()
    }
}

/// Corners in the order top-left, top-right, bottom-right, bottom-left, where
/// "top-left" is relative to the text direction, not the screen. Screen text is
/// axis-aligned in practice, but scans are slightly rotated, so a quad and not
/// a rect is the honest representation.
pub type Quad = [Point; 4];

pub fn quad_center(q: &Quad) -> Point {
    Point::new(
        (q[0].x + q[1].x + q[2].x + q[3].x) / 4.0,
        (q[0].y + q[1].y + q[2].y + q[3].y) / 4.0,
    )
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Word {
    pub text: String,
    pub quad: Quad,
    pub confidence: f32,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct TextLine {
    pub text: String,
    pub confidence: f32,
    pub quad: Quad,
    pub words: Vec<Word>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PixelFormat {
    Rgb8,
    /// What Windows Graphics Capture and GDI hand out; supported directly so
    /// the overlay can pass its capture buffer without a 16 MB conversion copy.
    Bgra8,
}

impl PixelFormat {
    pub const fn bytes_per_pixel(self) -> usize {
        match self {
            PixelFormat::Rgb8 => 3,
            PixelFormat::Bgra8 => 4,
        }
    }
}

/// Borrowed view of an 8-bit image. The engine only ever samples from it, so
/// the caller keeps ownership of the (potentially large) capture buffer.
#[derive(Clone, Copy, Debug)]
pub struct ImageView<'a> {
    pub data: &'a [u8],
    pub width: u32,
    pub height: u32,
    /// Bytes per row; captures are often padded.
    pub stride: usize,
    pub format: PixelFormat,
}

impl<'a> ImageView<'a> {
    pub fn new(data: &'a [u8], width: u32, height: u32, stride: usize, format: PixelFormat) -> Self {
        assert!(stride >= width as usize * format.bytes_per_pixel());
        assert!(data.len() >= stride * height.saturating_sub(1) as usize + width as usize * format.bytes_per_pixel());
        Self { data, width, height, stride, format }
    }

    pub fn rgb(data: &'a [u8], width: u32, height: u32) -> Self {
        Self::new(data, width, height, width as usize * 3, PixelFormat::Rgb8)
    }

    /// Pixel as `[b, g, r]`, because PaddleOCR models were trained on
    /// OpenCV-decoded (BGR) images.
    #[inline]
    pub fn bgr(&self, x: u32, y: u32) -> [u8; 3] {
        let i = y as usize * self.stride + x as usize * self.format.bytes_per_pixel();
        let d = &self.data[i..];
        match self.format {
            PixelFormat::Rgb8 => [d[2], d[1], d[0]],
            PixelFormat::Bgra8 => [d[0], d[1], d[2]],
        }
    }
}

pub trait OcrEngine {
    /// Detects and recognizes all text in `image`. Lines come back in reading
    /// order (top to bottom, then left to right within a visual row); words
    /// carry their own quads so the UI can select individual words.
    fn recognize(&mut self, image: &ImageView<'_>) -> anyhow::Result<Vec<TextLine>>;
}
