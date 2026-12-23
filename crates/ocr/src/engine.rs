//! Engine-agnostic OCR types and the `OcrEngine` trait.
//!
//! Nothing in here knows about ONNX or PaddleOCR, so a second backend
//! (e.g. Windows.Media.Ocr) can implement the same trait and the overlay code
//! never has to care which engine produced the boxes.

use std::sync::{Arc, Mutex, PoisonError};

use crate::cancel::CancelToken;
use crate::error::OcrError;
use crate::queue::WorkQueue;

/// A position in image pixels. For a screen capture taken at native
/// resolution these are physical pixels relative to the captured area.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Point {
    pub x: f32,
    pub y: f32,
}

impl Point {
    pub const fn new(x: f32, y: f32) -> Self {
        Self { x, y }
    }

    pub fn lerp(self, other: Point, t: f32) -> Point {
        Point::new(
            self.x + (other.x - self.x) * t,
            self.y + (other.y - self.y) * t,
        )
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

/// Axis-aligned rectangle in image pixels, e.g. the bounds of a selection.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Rect {
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
}

impl Rect {
    pub const fn new(x: f32, y: f32, width: f32, height: f32) -> Self {
        Self {
            x,
            y,
            width,
            height,
        }
    }

    fn corners(&self) -> Quad {
        let (x1, y1) = (self.x + self.width, self.y + self.height);
        [
            Point::new(self.x, self.y),
            Point::new(x1, self.y),
            Point::new(x1, y1),
            Point::new(self.x, y1),
        ]
    }

    /// Whether the rectangle and the quad share any area or edge. Exact for
    /// rotated quads (separating axis test); a line that merely passes
    /// through a selection without a corner inside it still counts.
    pub fn intersects_quad(&self, q: &Quad) -> bool {
        let r = self.corners();
        let separated_along = |poly: &Quad| {
            (0..4).any(|i| {
                let (a, b) = (poly[i], poly[(i + 1) % 4]);
                let axis = Point::new(a.y - b.y, b.x - a.x);
                if axis.x == 0.0 && axis.y == 0.0 {
                    return false;
                }
                let project = |p: &Quad| {
                    p.iter()
                        .map(|c| c.x * axis.x + c.y * axis.y)
                        .fold((f32::MAX, f32::MIN), |(lo, hi), v| (lo.min(v), hi.max(v)))
                };
                let ((r0, r1), (q0, q1)) = (project(&r), project(q));
                r1 < q0 || q1 < r0
            })
        };
        !separated_along(&r) && !separated_along(q)
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Word {
    pub text: String,
    pub quad: Quad,
    pub confidence: f32,
}

#[derive(Clone, Debug, PartialEq)]
pub struct TextLine {
    pub text: String,
    /// Mean character probability, 0..=1.
    pub confidence: f32,
    pub quad: Quad,
    /// Words with their own quads, so the overlay can select single words.
    pub words: Vec<Word>,
}

/// A detected text line that has not been read yet.
#[derive(Clone, Debug, PartialEq)]
pub struct LineBox {
    pub quad: Quad,
    /// Detector confidence, 0..=1.
    pub score: f32,
}

impl LineBox {
    /// Length along the text direction divided by height. Recognition cost
    /// grows with it, which is why work queues order lines by it.
    pub fn aspect(&self) -> f32 {
        let (w, h) = crate::imgops::quad_size(&self.quad);
        w / h.max(1.0)
    }
}

/// Outcome of reading one detected line.
#[derive(Clone, Debug, PartialEq)]
pub struct LineResult {
    /// Index into the detected boxes.
    pub index: usize,
    /// `None` if the box turned out not to be text (an icon, a border) and
    /// the overlay should stop highlighting it.
    pub line: Option<TextLine>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PixelFormat {
    Rgb8,
    /// What Windows Graphics Capture and GDI hand out; supported directly so
    /// the overlay can pass its capture buffer without a conversion copy.
    /// The alpha byte is ignored.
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

fn check_layout(
    len: usize,
    width: u32,
    height: u32,
    stride: usize,
    format: PixelFormat,
) -> Result<(), OcrError> {
    let row = width as usize * format.bytes_per_pixel();
    if width == 0 || height == 0 {
        return Err(OcrError::InvalidImage(pilotlight_core::tr!(
            "Bildgröße {width}×{height}",
            "image size {width}×{height}",
            width = width,
            height = height
        )));
    }
    if stride < row {
        return Err(OcrError::InvalidImage(pilotlight_core::tr!(
            "Zeilenabstand {stride} kleiner als Zeilenbreite {row}",
            "stride {stride} smaller than row width {row}",
            stride = stride,
            row = row
        )));
    }
    let needed = stride * (height as usize - 1) + row;
    if len < needed {
        return Err(OcrError::InvalidImage(pilotlight_core::tr!(
            "Puffer hat {len} statt mindestens {needed} Bytes",
            "buffer has {len} instead of at least {needed} bytes",
            len = len,
            needed = needed
        )));
    }
    Ok(())
}

/// Borrowed view of an 8-bit image. The engine only ever samples from it, so
/// the caller keeps ownership of the (potentially large) capture buffer.
#[derive(Clone, Copy, Debug)]
pub struct ImageView<'a> {
    pub(crate) data: &'a [u8],
    pub(crate) width: u32,
    pub(crate) height: u32,
    pub(crate) stride: usize,
    pub(crate) format: PixelFormat,
    pub(crate) dpi_scale: f32,
}

impl<'a> ImageView<'a> {
    /// `stride` is the byte distance between rows; captures are often padded.
    pub fn new(
        data: &'a [u8],
        width: u32,
        height: u32,
        stride: usize,
        format: PixelFormat,
    ) -> Result<Self, OcrError> {
        check_layout(data.len(), width, height, stride, format)?;
        Ok(Self {
            data,
            width,
            height,
            stride,
            format,
            dpi_scale: 1.0,
        })
    }

    pub fn bgra(data: &'a [u8], width: u32, height: u32, stride: usize) -> Result<Self, OcrError> {
        Self::new(data, width, height, stride, PixelFormat::Bgra8)
    }

    pub fn rgb(data: &'a [u8], width: u32, height: u32) -> Result<Self, OcrError> {
        Self::new(data, width, height, width as usize * 3, PixelFormat::Rgb8)
    }

    /// Display scaling the content was rendered at (1.0 = 100 %, 1.5 =
    /// 150 %). Larger UI text survives stronger downscaling, so engines may
    /// run detection at a lower resolution; see [`crate::DetParams`].
    pub fn with_dpi_scale(mut self, dpi_scale: f32) -> Self {
        self.dpi_scale = if dpi_scale.is_finite() && dpi_scale > 0.0 {
            dpi_scale
        } else {
            1.0
        };
        self
    }

    pub fn width(&self) -> u32 {
        self.width
    }

    pub fn height(&self) -> u32 {
        self.height
    }

    pub fn stride(&self) -> usize {
        self.stride
    }

    pub fn format(&self) -> PixelFormat {
        self.format
    }

    pub fn dpi_scale(&self) -> f32 {
        self.dpi_scale
    }

    pub fn data(&self) -> &'a [u8] {
        self.data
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

/// Shared, owned image for work that outlives the caller's stack frame (the
/// OCR session thread). Wraps the caller's buffer in an `Arc` instead of
/// copying it, so the overlay and the OCR worker read the same capture.
#[derive(Clone)]
pub struct Frame {
    pixels: Arc<dyn AsRef<[u8]> + Send + Sync>,
    width: u32,
    height: u32,
    stride: usize,
    format: PixelFormat,
    dpi_scale: f32,
}

impl Frame {
    pub fn new(
        pixels: Arc<dyn AsRef<[u8]> + Send + Sync>,
        width: u32,
        height: u32,
        stride: usize,
        format: PixelFormat,
    ) -> Result<Self, OcrError> {
        check_layout((*pixels).as_ref().len(), width, height, stride, format)?;
        Ok(Self {
            pixels,
            width,
            height,
            stride,
            format,
            dpi_scale: 1.0,
        })
    }

    /// See [`ImageView::with_dpi_scale`].
    pub fn with_dpi_scale(mut self, dpi_scale: f32) -> Self {
        self.dpi_scale = if dpi_scale.is_finite() && dpi_scale > 0.0 {
            dpi_scale
        } else {
            1.0
        };
        self
    }

    pub fn width(&self) -> u32 {
        self.width
    }

    pub fn height(&self) -> u32 {
        self.height
    }

    pub fn view(&self) -> ImageView<'_> {
        ImageView {
            data: (*self.pixels).as_ref(),
            width: self.width,
            height: self.height,
            stride: self.stride,
            format: self.format,
            dpi_scale: self.dpi_scale,
        }
    }
}

impl std::fmt::Debug for Frame {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Frame")
            .field("width", &self.width)
            .field("height", &self.height)
            .field("stride", &self.stride)
            .field("format", &self.format)
            .field("dpi_scale", &self.dpi_scale)
            .finish_non_exhaustive()
    }
}

/// An OCR backend, split into the two stages the overlay needs separately.
pub trait OcrEngine: Send {
    /// Finds text lines without reading them, in reading order (rows top to
    /// bottom, left to right within a row). Detection is several times
    /// faster than recognition, so the overlay can show text regions early.
    fn detect(
        &mut self,
        image: &ImageView<'_>,
        cancel: &CancelToken,
    ) -> Result<Vec<LineBox>, OcrError>;

    /// Reads the lines of `boxes` in the order `queue` hands them out, until
    /// it runs dry or is cancelled (then `Err(Cancelled)`). Every finished
    /// batch goes to `sink`, possibly from several worker threads at once.
    fn recognize(
        &mut self,
        image: &ImageView<'_>,
        boxes: &[LineBox],
        queue: &WorkQueue,
        sink: &(dyn Fn(Vec<LineResult>) + Sync),
    ) -> Result<(), OcrError>;

    /// Detects and reads everything, blocking. Lines come back in reading
    /// order; boxes that turned out not to be text are left out.
    fn read_all(&mut self, image: &ImageView<'_>) -> Result<Vec<TextLine>, OcrError> {
        let cancel = CancelToken::new();
        let boxes = self.detect(image, &cancel)?;
        let queue = WorkQueue::new(&boxes, true, cancel);
        let results = Mutex::new(Vec::with_capacity(boxes.len()));
        self.recognize(image, &boxes, &queue, &|batch| {
            results
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .extend(batch);
        })?;
        let mut results = results.into_inner().unwrap_or_else(PoisonError::into_inner);
        results.sort_by_key(|r| r.index);
        Ok(results.into_iter().filter_map(|r| r.line).collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn quad(x0: f32, y0: f32, x1: f32, y1: f32) -> Quad {
        [
            Point::new(x0, y0),
            Point::new(x1, y0),
            Point::new(x1, y1),
            Point::new(x0, y1),
        ]
    }

    #[test]
    fn rect_hits_line_passing_through_without_corner_inside() {
        let r = Rect::new(100.0, 100.0, 50.0, 50.0);
        assert!(r.intersects_quad(&quad(0.0, 110.0, 400.0, 130.0)));
        assert!(!r.intersects_quad(&quad(0.0, 160.0, 400.0, 180.0)));
        assert!(!r.intersects_quad(&quad(151.0, 110.0, 400.0, 130.0)));
    }

    #[test]
    fn rect_vs_rotated_quad_uses_exact_geometry() {
        // A 45-degree diamond whose bounding box overlaps the rect corner,
        // while the diamond itself does not.
        let diamond = [
            Point::new(20.0, 0.0),
            Point::new(40.0, 20.0),
            Point::new(20.0, 40.0),
            Point::new(0.0, 20.0),
        ];
        assert!(!Rect::new(35.0, 35.0, 10.0, 10.0).intersects_quad(&diamond));
        assert!(Rect::new(25.0, 25.0, 10.0, 10.0).intersects_quad(&diamond));
    }

    #[test]
    fn image_layout_is_validated() {
        let px = vec![0u8; 10 * 4 * 3];
        assert!(ImageView::bgra(&px, 10, 3, 40).is_ok());
        assert!(ImageView::bgra(&px, 10, 4, 40).is_err(), "too short");
        assert!(
            ImageView::bgra(&px, 10, 3, 39).is_err(),
            "stride below row size"
        );
        assert!(ImageView::bgra(&px, 0, 3, 40).is_err(), "empty");
        let padded = vec![0u8; 48 * 2 + 40];
        assert!(
            ImageView::bgra(&padded, 10, 3, 48).is_ok(),
            "last row needs no padding"
        );
    }
}
