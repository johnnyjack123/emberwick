//! Device setup (D3D11 -> D2D -> DWrite -> DComp) and small drawing utilities.

use windows::Win32::Foundation::{HMODULE, RECT};
use windows::Win32::Graphics::Direct2D::Common::{
    D2D_POINT_2U, D2D_RECT_F, D2D_RECT_U, D2D_SIZE_U, D2D1_ALPHA_MODE,
    D2D1_ALPHA_MODE_PREMULTIPLIED, D2D1_BORDER_MODE_HARD, D2D1_BORDER_MODE_SOFT,
    D2D1_COMPOSITE_MODE_SOURCE_OVER, D2D1_GRADIENT_STOP, D2D1_PIXEL_FORMAT,
};
use windows::Win32::Graphics::Direct2D::*;
use windows::Win32::Graphics::Direct3D::{
    D3D_DRIVER_TYPE_HARDWARE, D3D_DRIVER_TYPE_WARP, D3D_FEATURE_LEVEL_10_0, D3D_FEATURE_LEVEL_10_1,
    D3D_FEATURE_LEVEL_11_0, D3D_FEATURE_LEVEL_11_1,
};
use windows::Win32::Graphics::Direct3D11::*;
use windows::Win32::Graphics::DirectComposition::{
    DCompositionCreateDevice2, IDCompositionDesktopDevice,
};
use windows::Win32::Graphics::DirectWrite::{
    DWRITE_FACTORY_TYPE_SHARED, DWriteCreateFactory, IDWriteFactory2,
};
use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_SAMPLE_DESC};
use windows::Win32::Graphics::Dxgi::{
    IDXGIAdapter, IDXGIAdapter3, IDXGIDevice, IDXGIFactory2, IDXGISurface,
};
use windows::Win32::Graphics::Imaging::*;
use windows::Win32::System::Com::{
    CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx,
};
use windows::core::{Interface, Result};
use windows_numerics::{Matrix3x2, Vector2};

use crate::theme::{Color, mix};

/// Rectangle in DIPs (left, top, right, bottom).
pub type Rect = D2D_RECT_F;

pub fn v2(x: f32, y: f32) -> Vector2 {
    Vector2 { x, y }
}

pub fn rect(l: f32, t: f32, r: f32, b: f32) -> Rect {
    D2D_RECT_F {
        left: l,
        top: t,
        right: r,
        bottom: b,
    }
}

/// Rectangle from origin and size.
pub fn xywh(x: f32, y: f32, w: f32, h: f32) -> Rect {
    rect(x, y, x + w, y + h)
}

pub fn rrect(r: Rect, radius: f32) -> D2D1_ROUNDED_RECT {
    D2D1_ROUNDED_RECT {
        rect: r,
        radiusX: radius,
        radiusY: radius,
    }
}

pub fn inflate(r: Rect, d: f32) -> Rect {
    rect(r.left - d, r.top - d, r.right + d, r.bottom + d)
}

/// Convenience accessors for [`Rect`].
pub trait RectExt {
    fn width(&self) -> f32;
    fn height(&self) -> f32;
    fn contains(&self, p: Vector2) -> bool;
    fn center(&self) -> Vector2;
    fn offset(&self, dx: f32, dy: f32) -> Rect;
    fn intersects(&self, o: &Rect) -> bool;
    fn is_empty(&self) -> bool;
}

impl RectExt for Rect {
    fn width(&self) -> f32 {
        self.right - self.left
    }
    fn height(&self) -> f32 {
        self.bottom - self.top
    }
    fn contains(&self, p: Vector2) -> bool {
        p.x >= self.left && p.x < self.right && p.y >= self.top && p.y < self.bottom
    }
    fn center(&self) -> Vector2 {
        v2(
            (self.left + self.right) * 0.5,
            (self.top + self.bottom) * 0.5,
        )
    }
    fn offset(&self, dx: f32, dy: f32) -> Rect {
        rect(
            self.left + dx,
            self.top + dy,
            self.right + dx,
            self.bottom + dy,
        )
    }
    fn intersects(&self, o: &Rect) -> bool {
        self.left < o.right && o.left < self.right && self.top < o.bottom && o.top < self.bottom
    }
    fn is_empty(&self) -> bool {
        self.right <= self.left || self.bottom <= self.top
    }
}

/// Snaps a DIP coordinate to the nearest device pixel, so hairlines and the
/// caret stay crisp at fractional scale factors like 175 %.
pub fn snap(v: f32, scale: f32) -> f32 {
    (v * scale).round() / scale
}

/// All device objects of one process. Cloning is cheap (COM reference counts),
/// which lets windows and offscreen renderers share one device.
#[derive(Clone)]
pub struct Gfx {
    pub d3d: ID3D11Device,
    pub d3d_ctx: ID3D11DeviceContext,
    pub adapter: IDXGIAdapter,
    pub dxgi_factory: IDXGIFactory2,
    pub d2d_factory: ID2D1Factory1,
    pub d2d_device: ID2D1Device,
    pub dc: ID2D1DeviceContext,
    pub dwrite: IDWriteFactory2,
    pub dcomp: IDCompositionDesktopDevice,
    /// One mutable brush reused for every solid fill: D2D batches draws better
    /// with fewer brush objects, and it avoids per-frame allocations.
    pub brush: ID2D1SolidColorBrush,
}

impl Gfx {
    pub fn new() -> Result<Self> {
        Self::with_driver(false)
    }

    /// `warp` selects the software rasteriser; useful to tell driver
    /// behaviour apart from D2D behaviour in memory investigations.
    pub fn with_driver(warp: bool) -> Result<Self> {
        unsafe {
            let mut d3d = None;
            let mut ctx = None;
            // BGRA support is mandatory for D2D interop.
            let flags = D3D11_CREATE_DEVICE_BGRA_SUPPORT;
            D3D11CreateDevice(
                None,
                if warp {
                    D3D_DRIVER_TYPE_WARP
                } else {
                    D3D_DRIVER_TYPE_HARDWARE
                },
                HMODULE::default(),
                flags,
                Some(&[
                    D3D_FEATURE_LEVEL_11_1,
                    D3D_FEATURE_LEVEL_11_0,
                    D3D_FEATURE_LEVEL_10_1,
                    D3D_FEATURE_LEVEL_10_0,
                ]),
                D3D11_SDK_VERSION,
                Some(&mut d3d),
                None,
                Some(&mut ctx),
            )?;
            let d3d: ID3D11Device = d3d.unwrap();
            let d3d_ctx = ctx.unwrap();
            let dxgi_device: IDXGIDevice = d3d.cast()?;
            let adapter = dxgi_device.GetAdapter()?;
            let dxgi_factory: IDXGIFactory2 = adapter.GetParent()?;

            let d2d_factory: ID2D1Factory1 =
                D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, None)?;
            let d2d_device = d2d_factory.CreateDevice(&dxgi_device)?;
            let dc = d2d_device.CreateDeviceContext(D2D1_DEVICE_CONTEXT_OPTIONS_NONE)?;
            // Text on transparent / composited surfaces must not use ClearType.
            dc.SetTextAntialiasMode(D2D1_TEXT_ANTIALIAS_MODE_GRAYSCALE);

            let dwrite: IDWriteFactory2 = DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED)?;
            let dcomp: IDCompositionDesktopDevice = DCompositionCreateDevice2(&dxgi_device)?;
            let brush = dc.CreateSolidColorBrush(
                &Color {
                    r: 1.0,
                    g: 1.0,
                    b: 1.0,
                    a: 1.0,
                },
                None,
            )?;

            Ok(Self {
                d3d,
                d3d_ctx,
                adapter,
                dxgi_factory,
                d2d_factory,
                d2d_device,
                dc,
                dwrite,
                dcomp,
                brush,
            })
        }
    }

    pub fn adapter3(&self) -> Option<IDXGIAdapter3> {
        self.adapter.cast().ok()
    }

    /// The shared solid brush set to `c`. Only valid until the next call.
    pub fn solid(&self, c: Color) -> &ID2D1SolidColorBrush {
        unsafe { self.brush.SetColor(&c) };
        &self.brush
    }

    /// A dedicated brush, for places that need several colours at once
    /// (DirectWrite drawing effects keep a reference to their brush).
    pub fn new_brush(&self, c: Color) -> Result<ID2D1SolidColorBrush> {
        unsafe { self.dc.CreateSolidColorBrush(&c, None) }
    }

    pub fn fill_rect(&self, r: Rect, c: Color) {
        unsafe { self.dc.FillRectangle(&r, self.solid(c)) };
    }

    pub fn fill_rrect(&self, r: Rect, radius: f32, c: Color) {
        unsafe {
            self.dc
                .FillRoundedRectangle(&rrect(r, radius), self.solid(c))
        };
    }

    /// Stroke centred on the inset rectangle so a 1 DIP border stays inside `r`.
    pub fn stroke_rrect(&self, r: Rect, radius: f32, c: Color, width: f32) {
        let h = width / 2.0;
        unsafe {
            self.dc.DrawRoundedRectangle(
                &rrect(inflate(r, -h), (radius - h).max(0.0)),
                self.solid(c),
                width,
                None,
            )
        };
    }

    pub fn push_clip(&self, r: Rect) {
        unsafe { self.dc.PushAxisAlignedClip(&r, D2D1_ANTIALIAS_MODE_ALIASED) };
    }

    pub fn pop_clip(&self) {
        unsafe { self.dc.PopAxisAlignedClip() };
    }

    /// Rounded clip through a layer. Costlier than an axis-aligned clip, so
    /// only for surfaces that really need curved edges.
    pub fn push_rounded_layer(&self, r: Rect, radius: f32, opacity: f32) -> Result<()> {
        unsafe {
            let geo = self
                .d2d_factory
                .CreateRoundedRectangleGeometry(&rrect(r, radius))?;
            let params = D2D1_LAYER_PARAMETERS1 {
                contentBounds: r,
                geometricMask: std::mem::ManuallyDrop::new(Some(geo.cast()?)),
                maskAntialiasMode: D2D1_ANTIALIAS_MODE_PER_PRIMITIVE,
                maskTransform: Matrix3x2::identity(),
                opacity,
                opacityBrush: std::mem::ManuallyDrop::new(None),
                layerOptions: D2D1_LAYER_OPTIONS1_NONE,
            };
            self.dc.PushLayer(&params, None);
            Ok(())
        }
    }

    pub fn pop_layer(&self) {
        unsafe { self.dc.PopLayer() };
    }

    /// Offscreen premultiplied BGRA bitmap. `dpi` decides how many pixels one
    /// DIP covers, which is how the glow layer renders at reduced resolution
    /// while the drawing code keeps using full-screen DIP coordinates.
    pub fn create_bitmap(
        &self,
        w: u32,
        h: u32,
        dpi: f32,
        options: D2D1_BITMAP_OPTIONS,
    ) -> Result<ID2D1Bitmap1> {
        unsafe {
            let props = D2D1_BITMAP_PROPERTIES1 {
                pixelFormat: D2D1_PIXEL_FORMAT {
                    format: DXGI_FORMAT_B8G8R8A8_UNORM,
                    alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED,
                },
                dpiX: dpi,
                dpiY: dpi,
                bitmapOptions: options,
                ..Default::default()
            };
            self.dc.CreateBitmap(
                D2D_SIZE_U {
                    width: w.max(1),
                    height: h.max(1),
                },
                None,
                0,
                &props,
            )
        }
    }

    pub fn create_target_bitmap(&self, w: u32, h: u32, dpi: f32) -> Result<ID2D1Bitmap1> {
        self.create_bitmap(w, h, dpi, D2D1_BITMAP_OPTIONS_TARGET)
    }

    /// Wraps a D3D texture without copying. `alpha` is IGNORE for the desktop
    /// capture because duplication does not guarantee a meaningful alpha channel.
    pub fn bitmap_from_texture(
        &self,
        tex: &ID3D11Texture2D,
        dpi: f32,
        alpha: D2D1_ALPHA_MODE,
    ) -> Result<ID2D1Bitmap1> {
        unsafe {
            let surface: IDXGISurface = tex.cast()?;
            let props = D2D1_BITMAP_PROPERTIES1 {
                pixelFormat: D2D1_PIXEL_FORMAT {
                    format: DXGI_FORMAT_B8G8R8A8_UNORM,
                    alphaMode: alpha,
                },
                dpiX: dpi,
                dpiY: dpi,
                bitmapOptions: D2D1_BITMAP_OPTIONS_NONE,
                ..Default::default()
            };
            self.dc.CreateBitmapFromDxgiSurface(&surface, Some(&props))
        }
    }

    pub fn effect(&self, clsid: &windows::core::GUID) -> Result<ID2D1Effect> {
        unsafe { self.dc.CreateEffect(clsid) }
    }

    pub fn gaussian_blur(&self, sigma_dip: f32, hard_border: bool) -> Result<ID2D1Effect> {
        let e = self.effect(&CLSID_D2D1GaussianBlur)?;
        set_f32(
            &e,
            D2D1_GAUSSIANBLUR_PROP_STANDARD_DEVIATION.0 as u32,
            sigma_dip,
        )?;
        // BALANCED lets D2D downsample internally for large sigmas, which is
        // what keeps big blurs cheap on the Adreno.
        set_u32(
            &e,
            D2D1_GAUSSIANBLUR_PROP_OPTIMIZATION.0 as u32,
            D2D1_GAUSSIANBLUR_OPTIMIZATION_BALANCED.0 as u32,
        )?;
        let border = if hard_border {
            D2D1_BORDER_MODE_HARD
        } else {
            D2D1_BORDER_MODE_SOFT
        };
        set_u32(
            &e,
            D2D1_GAUSSIANBLUR_PROP_BORDER_MODE.0 as u32,
            border.0 as u32,
        )?;
        Ok(e)
    }

    pub fn stroke_style_round(&self) -> Result<ID2D1StrokeStyle> {
        self.stroke_style(true, true)
    }

    /// Round joins always; caps round or flat per end. Flat ends are needed
    /// where two strokes meet head-on, otherwise their round caps overlap and
    /// the doubled alpha shows as a hot spot.
    pub fn stroke_style(&self, round_start: bool, round_end: bool) -> Result<ID2D1StrokeStyle> {
        self.stroke_style_join(round_start, round_end, D2D1_LINE_JOIN_ROUND)
    }

    pub fn stroke_style_join(
        &self,
        round_start: bool,
        round_end: bool,
        join: D2D1_LINE_JOIN,
    ) -> Result<ID2D1StrokeStyle> {
        let cap = |r: bool| {
            if r {
                D2D1_CAP_STYLE_ROUND
            } else {
                D2D1_CAP_STYLE_FLAT
            }
        };
        unsafe {
            self.d2d_factory
                .CreateStrokeStyle(
                    &D2D1_STROKE_STYLE_PROPERTIES1 {
                        startCap: cap(round_start),
                        endCap: cap(round_end),
                        dashCap: D2D1_CAP_STYLE_ROUND,
                        lineJoin: join,
                        miterLimit: 10.0,
                        dashStyle: D2D1_DASH_STYLE_SOLID,
                        dashOffset: 0.0,
                        transformType: D2D1_STROKE_TRANSFORM_TYPE_NORMAL,
                    },
                    None,
                )?
                .cast()
        }
    }

    /// One full turn through four colours with WRAP extend mode.
    /// Animated gradients then only move the brush's start/end points every
    /// frame instead of creating new gradient textures (which cost ~0.1 ms
    /// each on the Adreno driver and churn D2D's resource cache).
    pub fn cycle_brush(&self, colors: &[Color; 4]) -> Result<ID2D1LinearGradientBrush> {
        const N: usize = 16;
        let stops: Vec<(f32, Color)> = (0..=N)
            .map(|i| {
                let u = i as f32 / N as f32 * 4.0;
                let k = (u.floor() as usize) % 4;
                let f = u - u.floor();
                let f = 0.5 - 0.5 * (f * std::f32::consts::PI).cos();
                (i as f32 / N as f32, mix(colors[k], colors[(k + 1) % 4], f))
            })
            .collect();
        self.gradient_brush(v2(0.0, 0.0), v2(1.0, 0.0), &stops, D2D1_EXTEND_MODE_WRAP)
    }

    fn stop_collection(
        &self,
        stops: &[(f32, Color)],
        extend: D2D1_EXTEND_MODE,
    ) -> Result<ID2D1GradientStopCollection1> {
        let st: Vec<_> = stops
            .iter()
            .map(|(p, c)| D2D1_GRADIENT_STOP {
                position: *p,
                color: *c,
            })
            .collect();
        unsafe {
            self.dc.CreateGradientStopCollection(
                &st,
                D2D1_COLOR_SPACE_SRGB,
                D2D1_COLOR_SPACE_SRGB,
                D2D1_BUFFER_PRECISION_8BPC_UNORM_SRGB,
                extend,
                D2D1_COLOR_INTERPOLATION_MODE_PREMULTIPLIED,
            )
        }
    }

    pub fn gradient_brush(
        &self,
        p0: Vector2,
        p1: Vector2,
        stops: &[(f32, Color)],
        extend: D2D1_EXTEND_MODE,
    ) -> Result<ID2D1LinearGradientBrush> {
        let coll = self.stop_collection(stops, extend)?;
        unsafe {
            self.dc.CreateLinearGradientBrush(
                &D2D1_LINEAR_GRADIENT_BRUSH_PROPERTIES {
                    startPoint: p0,
                    endPoint: p1,
                },
                None,
                &coll,
            )
        }
    }

    pub fn linear_gradient(
        &self,
        p0: Vector2,
        p1: Vector2,
        stops: &[(f32, Color)],
    ) -> Result<ID2D1LinearGradientBrush> {
        self.gradient_brush(p0, p1, stops, D2D1_EXTEND_MODE_CLAMP)
    }

    pub fn radial_gradient(
        &self,
        center: Vector2,
        rx: f32,
        ry: f32,
        stops: &[(f32, Color)],
    ) -> Result<ID2D1RadialGradientBrush> {
        let coll = self.stop_collection(stops, D2D1_EXTEND_MODE_CLAMP)?;
        unsafe {
            self.dc.CreateRadialGradientBrush(
                &D2D1_RADIAL_GRADIENT_BRUSH_PROPERTIES {
                    center,
                    gradientOriginOffset: v2(0.0, 0.0),
                    radiusX: rx,
                    radiusY: ry,
                },
                None,
                &coll,
            )
        }
    }

    pub fn rounded_rect_geometry(
        &self,
        r: D2D1_ROUNDED_RECT,
    ) -> Result<ID2D1RoundedRectangleGeometry> {
        unsafe { self.d2d_factory.CreateRoundedRectangleGeometry(&r) }
    }

    /// Path geometry from a builder closure; keeps Begin/End/Close boilerplate in one place.
    pub fn path(&self, build: impl FnOnce(&ID2D1GeometrySink)) -> Result<ID2D1PathGeometry1> {
        unsafe {
            let path = self.d2d_factory.CreatePathGeometry()?;
            let sink = path.Open()?;
            build(&sink);
            sink.Close()?;
            Ok(path)
        }
    }

    /// Soft drop shadow for a rounded rect, rendered once and cached by the
    /// caller. Call it between BeginDraw and EndDraw: it renders through the
    /// device context and then restores target, DPI and transform.
    pub fn make_shadow(
        &self,
        w: f32,
        h: f32,
        radius: f32,
        sigma: f32,
        color: Color,
        dpi: f32,
    ) -> Result<Shadow> {
        unsafe {
            let pad = sigma * 3.0;
            let scale = dpi / 96.0;
            let pw = ((w + 2.0 * pad) * scale).ceil() as u32;
            let ph = ((h + 2.0 * pad) * scale).ceil() as u32;
            let shape = self.create_target_bitmap(pw, ph, dpi)?;
            let out = self.create_target_bitmap(pw, ph, dpi)?;
            let old_target = self.dc.GetTarget().ok();
            let (mut ox, mut oy) = (0.0, 0.0);
            self.dc.GetDpi(&mut ox, &mut oy);
            let old_tf = get_transform(&self.dc);

            self.dc.SetTarget(&shape);
            self.dc.SetDpi(dpi, dpi);
            self.dc.SetTransform(&Matrix3x2::identity());
            self.dc.Clear(Some(&Color {
                r: 0.0,
                g: 0.0,
                b: 0.0,
                a: 0.0,
            }));
            self.dc.FillRoundedRectangle(
                &rrect(rect(pad, pad, pad + w, pad + h), radius),
                self.solid(color),
            );

            let blur = self.gaussian_blur(sigma, false)?;
            blur.SetInput(0, &shape, true);
            self.dc.SetTarget(&out);
            self.dc.Clear(Some(&Color {
                r: 0.0,
                g: 0.0,
                b: 0.0,
                a: 0.0,
            }));
            self.dc.DrawImage(
                &blur.GetOutput()?,
                None,
                None,
                D2D1_INTERPOLATION_MODE_LINEAR,
                D2D1_COMPOSITE_MODE_SOURCE_OVER,
            );

            if let Some(t) = &old_target {
                self.dc.SetTarget(t);
            }
            self.dc.SetDpi(ox, oy);
            self.dc.SetTransform(&old_tf);
            Ok(Shadow {
                bitmap: out,
                pad,
                w,
                h,
            })
        }
    }

    /// Soft drop shadow under a small rounded rect at `r`: rounded rings of
    /// falling alpha that stack up to a Gaussian edge profile (`sigma` DIPs,
    /// `color` with its alpha at the peak). Unlike [`Self::make_shadow`] it
    /// needs no blur effect, whose shader setup and intermediate textures
    /// cost a tooltip +2.8 MB private and 8 ms the first time (measured).
    /// Meant to be covered by an opaque shape: inside `r` it is approximate.
    pub fn ring_shadow(&self, r: Rect, radius: f32, sigma: f32, color: Color) {
        // Normal CDF, logistic approximation (error below 1 %).
        let cdf = |x: f32| 1.0 / (1.0 + (-1.702 * x).exp());
        // Shadow alpha at distance `d` outside the edge.
        let profile = |d: f32| color.a * (1.0 - cdf(d / sigma));
        let steps = (sigma * 3.0).ceil() as i32;
        // Ring k covers everything closer than k DIPs to the edge. Drawn
        // outermost first, each tops up what the rings outside it already
        // cover to the profile in the middle of its own band.
        let mut covered = 0.0;
        for k in (0..=steps).rev() {
            let d = k as f32;
            let want = profile(d - 0.5);
            let a = 1.0 - (1.0 - want) / (1.0 - covered);
            self.fill_rrect(inflate(r, d), radius + d, Color { a, ..color });
            covered = want;
        }
    }

    /// Tileable grain like Fluent acrylic's noise layer; generated, not shipped.
    pub fn noise_brush(&self, dpi: f32) -> Result<ID2D1BitmapBrush1> {
        let n = 128u32;
        let mut px = vec![0u8; (n * n * 4) as usize];
        let mut s: u32 = 0x9E37_79B9;
        for p in px.chunks_mut(4) {
            s ^= s << 13;
            s ^= s >> 17;
            s ^= s << 5;
            let v = (s & 0xff) as u8;
            p.copy_from_slice(&[v, v, v, 255]);
        }
        unsafe {
            let props = D2D1_BITMAP_PROPERTIES1 {
                pixelFormat: D2D1_PIXEL_FORMAT {
                    format: DXGI_FORMAT_B8G8R8A8_UNORM,
                    alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED,
                },
                dpiX: dpi,
                dpiY: dpi,
                bitmapOptions: D2D1_BITMAP_OPTIONS_NONE,
                ..Default::default()
            };
            let bmp = self.dc.CreateBitmap(
                D2D_SIZE_U {
                    width: n,
                    height: n,
                },
                Some(px.as_ptr() as *const _),
                n * 4,
                &props,
            )?;
            self.dc.CreateBitmapBrush(
                &bmp,
                Some(&D2D1_BITMAP_BRUSH_PROPERTIES1 {
                    extendModeX: D2D1_EXTEND_MODE_WRAP,
                    extendModeY: D2D1_EXTEND_MODE_WRAP,
                    interpolationMode: D2D1_INTERPOLATION_MODE_NEAREST_NEIGHBOR,
                }),
                None,
            )
        }
    }

    /// Copies a D2D bitmap to the CPU and writes it as PNG via WIC.
    /// WIC is only touched in snapshot/verification paths so live windows
    /// do not pay for loading the imaging codecs.
    pub fn save_png(&self, bmp: &ID2D1Bitmap1, path: &str, crop: Option<RECT>) -> Result<()> {
        unsafe {
            let size = bmp.GetPixelSize();
            let (mut dx, mut dy) = (0.0, 0.0);
            bmp.GetDpi(&mut dx, &mut dy);
            let r = crop.unwrap_or(RECT {
                left: 0,
                top: 0,
                right: size.width as i32,
                bottom: size.height as i32,
            });
            let w = (r.right - r.left).max(1) as u32;
            let h = (r.bottom - r.top).max(1) as u32;
            let cpu = self.create_bitmap(
                w,
                h,
                dx,
                D2D1_BITMAP_OPTIONS_CPU_READ | D2D1_BITMAP_OPTIONS_CANNOT_DRAW,
            )?;
            cpu.CopyFromBitmap(
                Some(&D2D_POINT_2U { x: 0, y: 0 }),
                bmp,
                Some(&D2D_RECT_U {
                    left: r.left as u32,
                    top: r.top as u32,
                    right: r.right as u32,
                    bottom: r.bottom as u32,
                }),
            )?;
            let mapped = cpu.Map(D2D1_MAP_OPTIONS_READ)?;
            let data =
                std::slice::from_raw_parts(mapped.bits, (mapped.pitch * h) as usize).to_vec();
            let pitch = mapped.pitch;
            cpu.Unmap()?;
            write_png(path, w, h, pitch, &data)
        }
    }

    /// Reads back a region of a D3D texture as (width, height, pitch, BGRA bytes).
    pub fn texture_region_bgra(
        &self,
        tex: &ID3D11Texture2D,
        r: RECT,
    ) -> Result<(u32, u32, u32, Vec<u8>)> {
        unsafe {
            let w = (r.right - r.left).max(1) as u32;
            let h = (r.bottom - r.top).max(1) as u32;
            let desc = D3D11_TEXTURE2D_DESC {
                Width: w,
                Height: h,
                MipLevels: 1,
                ArraySize: 1,
                Format: DXGI_FORMAT_B8G8R8A8_UNORM,
                SampleDesc: DXGI_SAMPLE_DESC {
                    Count: 1,
                    Quality: 0,
                },
                Usage: D3D11_USAGE_STAGING,
                BindFlags: 0,
                CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32,
                MiscFlags: 0,
            };
            let mut staging = None;
            self.d3d.CreateTexture2D(&desc, None, Some(&mut staging))?;
            let staging = staging.unwrap();
            let src_box = D3D11_BOX {
                left: r.left as u32,
                top: r.top as u32,
                front: 0,
                right: r.right as u32,
                bottom: r.bottom as u32,
                back: 1,
            };
            self.d3d_ctx
                .CopySubresourceRegion(&staging, 0, 0, 0, 0, tex, 0, Some(&src_box));
            let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
            self.d3d_ctx
                .Map(&staging, 0, D3D11_MAP_READ, 0, Some(&mut mapped))?;
            let data = std::slice::from_raw_parts(
                mapped.pData as *const u8,
                (mapped.RowPitch * h) as usize,
            )
            .to_vec();
            let pitch = mapped.RowPitch;
            self.d3d_ctx.Unmap(&staging, 0);
            Ok((w, h, pitch, data))
        }
    }
}

/// A pre-rendered soft shadow for a `w` x `h` rounded rect.
#[derive(Clone)]
pub struct Shadow {
    pub bitmap: ID2D1Bitmap1,
    /// Blur margin around the shape on every side (DIPs).
    pub pad: f32,
    pub w: f32,
    pub h: f32,
}

impl Shadow {
    /// Draws the shadow for a shape at `r` (same size as created), shifted down by `dy`.
    pub fn draw(&self, gfx: &Gfx, r: Rect, dy: f32, opacity: f32) {
        let dest = rect(
            r.left - self.pad,
            r.top - self.pad + dy,
            r.right + self.pad,
            r.bottom + self.pad + dy,
        );
        unsafe {
            gfx.dc.DrawBitmap(
                &self.bitmap,
                Some(&dest),
                opacity,
                D2D1_INTERPOLATION_MODE_LINEAR,
                None,
                None,
            )
        };
    }
}

/// Uniform Catmull-Rom spline through `pts`, flattened on the CPU into
/// pieces of about `step` DIPs. Flattening ourselves (instead of handing D2D
/// Beziers) lets callers trim the curve by arc length for retract animations.
pub fn catmull_rom(pts: &[Vector2], step: f32) -> Vec<Vector2> {
    let n = pts.len();
    let mut flat = Vec::with_capacity(n * 4);
    if n == 0 {
        return flat;
    }
    flat.push(pts[0]);
    for i in 0..n.saturating_sub(1) {
        let p0 = if i == 0 { pts[0] } else { pts[i - 1] };
        let p1 = pts[i];
        let p2 = pts[i + 1];
        let p3 = if i + 2 < n { pts[i + 2] } else { pts[n - 1] };
        let len = ((p2.x - p1.x).powi(2) + (p2.y - p1.y).powi(2)).sqrt();
        let steps = ((len / step).ceil() as usize).clamp(1, 24);
        for k in 1..=steps {
            let t = k as f32 / steps as f32;
            let (t2, t3) = (t * t, t * t * t);
            let f = |a: f32, b: f32, c: f32, d: f32| {
                0.5 * ((2.0 * b)
                    + (-a + c) * t
                    + (2.0 * a - 5.0 * b + 4.0 * c - d) * t2
                    + (-a + 3.0 * b - 3.0 * c + d) * t3)
            };
            flat.push(v2(f(p0.x, p1.x, p2.x, p3.x), f(p0.y, p1.y, p2.y, p3.y)));
        }
    }
    flat
}

pub fn set_f32(e: &ID2D1Effect, idx: u32, v: f32) -> Result<()> {
    unsafe { e.SetValue(idx, D2D1_PROPERTY_TYPE_FLOAT, &v.to_le_bytes()) }
}

pub fn set_u32(e: &ID2D1Effect, idx: u32, v: u32) -> Result<()> {
    unsafe { e.SetValue(idx, D2D1_PROPERTY_TYPE_ENUM, &v.to_le_bytes()) }
}

pub fn get_transform(dc: &ID2D1DeviceContext) -> Matrix3x2 {
    let mut m = Matrix3x2::identity();
    unsafe { dc.GetTransform(&mut m) };
    m
}

/// Forces alpha to 255 and writes PNG. Snapshots are composed onto an
/// opaque background; dropping alpha keeps the files viewable everywhere.
pub fn write_png(path: &str, w: u32, h: u32, pitch: u32, bgra: &[u8]) -> Result<()> {
    let png = encode_png(w, h, pitch, bgra)?;
    // Encoded in memory and written through the guard (atomically), instead of
    // letting WIC open the file itself.
    emberwick_core::files::write(path, png).map_err(|e| {
        windows::core::Error::new(windows::Win32::Foundation::E_FAIL, e.to_string())
    })
}

/// [`write_png`] without the file: the PNG bytes.
pub fn encode_png(w: u32, h: u32, pitch: u32, bgra: &[u8]) -> Result<Vec<u8>> {
    use windows::Win32::System::Com::STREAM_SEEK_END;
    use windows::Win32::System::Com::StructuredStorage::{
        CreateStreamOnHGlobal, GetHGlobalFromStream,
    };
    use windows::Win32::System::Memory::{GlobalLock, GlobalUnlock};
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        let wic: IWICImagingFactory =
            CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER)?;
        let stream = CreateStreamOnHGlobal(Default::default(), true)?;
        let encoder = wic.CreateEncoder(&GUID_ContainerFormatPng, std::ptr::null())?;
        encoder.Initialize(&stream, WICBitmapEncoderNoCache)?;
        let mut frame = None;
        let mut bag = None;
        encoder.CreateNewFrame(&mut frame, &mut bag)?;
        let frame = frame.unwrap();
        frame.Initialize(bag.as_ref())?;
        frame.SetSize(w, h)?;
        let mut fmt = GUID_WICPixelFormat32bppBGRA;
        frame.SetPixelFormat(&mut fmt)?;
        let mut buf = bgra.to_vec();
        for y in 0..h as usize {
            for x in 0..w as usize {
                buf[y * pitch as usize + x * 4 + 3] = 255;
            }
        }
        frame.WritePixels(h, pitch, &buf)?;
        frame.Commit()?;
        encoder.Commit()?;
        // The HGLOBAL may be larger than what was written; the stream's end is the size.
        let mut len = 0u64;
        stream.Seek(0, STREAM_SEEK_END, Some(&mut len))?;
        let memory = GetHGlobalFromStream(&stream)?;
        let ptr = GlobalLock(memory) as *const u8;
        if ptr.is_null() {
            return Err(windows::core::Error::from_thread());
        }
        let out = std::slice::from_raw_parts(ptr, len as usize).to_vec();
        let _ = GlobalUnlock(memory);
        Ok(out)
    }
}
