//! `--snapshot <dir>`: renders the pill's main states offscreen, in dark and
//! light, over a synthetic desktop with an acrylic imitation, for visual
//! review without a window, microphone or network. Tooltips, which live in
//! a window of their own, are drawn onto the desktop where they would appear.

use std::path::Path;

use windows::Win32::Graphics::Direct2D::Common::{D2D_RECT_F, D2D1_COMPOSITE_MODE_SOURCE_OVER};
use windows::Win32::Graphics::Direct2D::{
    D2D1_INTERPOLATION_MODE_LINEAR, D2D1_INTERPOLATION_MODE_NEAREST_NEIGHBOR, ID2D1Bitmap1,
};
use windows::core::Result;

use emberwick_core::config::{Config, Provider, ScreenContext};
use emberwick_core::i18n::Text;
use emberwick_core::tr;
use emberwick_store::{AnswerMeta, CostSource, Tariff, TariffSource, Usage};
use emberwick_ui::gfx::{Gfx, RectExt, inflate, rect, snap, v2, xywh};
use emberwick_ui::host::render_offscreen;
use emberwick_ui::theme::{AccentPalette, Mode, Theme, rgba, with_alpha};
use emberwick_ui::tooltip::{self, Bubble, Tooltip};
use emberwick_ui::widgets::MarkdownView;
use windows::Win32::UI::Input::KeyboardAndMouse::VK_TAB;

use super::Wake;
use super::chat::{Backend, ImageSupport, no_key as no_key_text};
use super::image::{self, Pixels};
use super::options::Options;
use super::pill::{
    AttachKind, Attachment, Banner, BannerAction, BannerKind, Control, DemoInput, MAX_H, Pill,
    Setup, Turn, WIDTH,
};

pub(crate) const DPI: f32 = 144.0;
/// Desktop size in DIPs (a 1920x1200 monitor at 150 %).
pub(crate) const DESK: (f32, f32) = (1280.0, 800.0);

/// Where a window sits on the synthetic desktop.
#[derive(Clone, Copy)]
pub(crate) enum Place {
    /// The pill: centred above the taskbar.
    AboveTaskbar,
    /// Centred, its top edge this many DIPs down (the launcher).
    Top(f32),
}

// Sample conversation in the snapshot's language (`--lang`), so both are reviewed.
const ANSWER: Text = Text::new(
    "## Wetter in München\n\n\
Für **morgen** sieht es in München so aus:\n\n\
- Vormittags *bewölkt*, um die 4 °C\n\
- Nachmittags Sonne, bis 9 °C\n\
- Wind aus Südwest, schwach\n\n\
| Zeit | Temperatur | Regen |\n|---|---|---|\n\
| 9 Uhr | 4 °C | 10 % |\n| 15 Uhr | 9 °C | 5 % |\n\n\
Ein Schirm ist kaum nötig. Für Details: [Deutscher Wetterdienst](https://www.dwd.de).\n",
    "## Weather in Munich\n\n\
Here is what **tomorrow** looks like in Munich:\n\n\
- Morning *cloudy*, around 4 °C\n\
- Afternoon sunny, up to 9 °C\n\
- Light southwest wind\n\n\
| Time | Temperature | Rain |\n|---|---|---|\n\
| 9 am | 4 °C | 10 % |\n| 3 pm | 9 °C | 5 % |\n\n\
You hardly need an umbrella. For details: [Deutscher Wetterdienst](https://www.dwd.de).\n",
);

const FOLLOW_UP: Text = Text::new(
    "Gern, hier als Befehl:\n\n```powershell\nGet-Weather -Ort München -Tag morgen | Format-Table\n```\n",
    "Sure, here it is as a command:\n\n```powershell\nGet-Weather -Location Munich -Day tomorrow | Format-Table\n```\n",
);

const QUESTION: Text = Text::new(
    "Wie wird das Wetter morgen in München?",
    "What will the weather be like in Munich tomorrow?",
);
const SUMMARIZE: Text = Text::new("Fasse mir den Text zusammen", "Summarize the text for me");
const FOLLOW_UP_QUESTION: Text =
    Text::new("Und als PowerShell-Befehl?", "And as a PowerShell command?");

type Prepare = fn(&mut Pill, &Option<Pixels>);

pub fn render_all(dir: &Path, opts: &Options) -> Result<()> {
    // The output folder named on the command line, for this run only.
    let _out = emberwick_core::files::grant_output_dir(dir).map_err(|e| {
        windows::core::Error::new(windows::core::HRESULT(0x8007_0003u32 as i32), e.to_string())
    })?;
    let gfx = Gfx::new()?;
    let thumb = opts
        .screen_image
        .as_deref()
        .and_then(|p| image::decode_file(p).ok())
        .map(|p| image::thumbnail(&p, 192, 120, true));
    let states: [(&str, f64, Prepare); 19] = [
        ("listening", 1.2, listening),
        ("choice", 1.0, choice),
        ("choice-text-only", 1.0, choice_text_only),
        ("chip", 1.0, chip),
        ("thinking", 1.0, thinking),
        ("web-search", 1.0, web_search),
        ("confirm-url", 1.0, confirm_url),
        ("streaming", 1.6, streaming),
        ("follow-up", 1.6, follow_up),
        ("metadata", 1.6, metadata),
        ("no-key", 1.0, no_key),
        ("error", 1.6, error),
        ("stt-off", 1.0, stt_off),
        ("ocr-off", 1.0, ocr_off),
        // Tooltips appear after the system's hover time (500 ms by
        // default); the input comes once the pill has its final height.
        ("tooltip-hover", 1.8, tooltip_hover),
        ("tooltip-focus", 1.8, tooltip_focus),
        ("tooltip-choice", 1.8, tooltip_choice),
        ("tooltip-header", 2.2, tooltip_header),
        ("reading", 2.2, reading),
    ];
    for mode in [Mode::Dark, Mode::Light] {
        let theme = Theme::new(mode, AccentPalette::DEFAULT);
        let desk = desktop(&gfx, mode)?;
        for (name, at, prepare) in states {
            let opts = Options::default();
            let mut config = Config::default();
            config.assistant.screen_context = ScreenContext::Text;
            let mut pill = Pill::new(Setup {
                ipc: None,
                hwnd: None,
                config,
                opts: &opts,
                wake: Wake::default(),
                backend: Backend::none(),
                history: None,
                images: None,
                voice: None,
                wavs: Default::default(),
                monitor_scale: DPI / 96.0,
                max_h: MAX_H,
                width: WIDTH,
            });
            pill.demo = true;
            pill.image_support = Some(ImageSupport {
                model: Some(true),
                ..ImageSupport::default()
            });
            prepare(&mut pill, &thumb);
            let off = render_offscreen(&gfx, &mut pill, &theme, (WIDTH, MAX_H), DPI, at, 60.0)?;
            let suffix = if mode == Mode::Dark { "dark" } else { "light" };
            let path = dir.join(format!("assist-{name}-{suffix}.png"));
            compose(
                &gfx,
                &theme,
                &desk,
                &off.bitmap,
                off.client,
                off.tooltip.as_ref(),
                &path,
                Place::AboveTaskbar,
            )?;
        }
    }
    Ok(())
}

fn listening(p: &mut Pill, _: &Option<Pixels>) {
    p.demo_listening = Some(0.55);
    p.field
        .set_text(tr!("Wie wird das Wetter", "What will the weather"));
    p.field
        .set_preview(tr!(" morgen in München", " be like in Munich tomorrow"));
}

fn choice(p: &mut Pill, _: &Option<Pixels>) {
    p.field.set_text(SUMMARIZE.get());
    p.choosing = true;
}

fn choice_text_only(p: &mut Pill, _: &Option<Pixels>) {
    p.image_support = Some(ImageSupport {
        model: Some(false),
        ..ImageSupport::default()
    });
    p.choosing = true;
}

fn chip(p: &mut Pill, thumb: &Option<Pixels>) {
    let mut a = Attachment::new(1, AttachKind::ScreenText);
    a.thumb = Some(thumb.clone().unwrap_or_else(synthetic_thumb));
    a.text = Some("x".repeat(1843));
    a.pending = false;
    p.attachment = Some(a);
    p.field.set_text(tr!(
        "Fasse mir den Text auf meinem Bildschirm in drei Sätzen zusammen",
        "Summarize the text on my screen in three sentences"
    ));
}

fn thinking(p: &mut Pill, _: &Option<Pixels>) {
    p.turns.push(Turn {
        question: QUESTION.get().into(),
        answer: String::new(),
        caption: Vec::new(),
    });
    p.demo_streaming = true;
}

fn web_search(p: &mut Pill, _: &Option<Pixels>) {
    thinking(p, &None);
    p.demo_status = Some(tr!(
        "Suche im Web: „Wetter München morgen“",
        "Searching the web: “weather Munich tomorrow”"
    ).to_string());
}

fn confirm_url(p: &mut Pill, _: &Option<Pixels>) {
    thinking(p, &None);
    p.demo_status = Some(tr!("Wartet auf deine Entscheidung …", "Waiting for your decision…").to_string());
    p.ask_confirm(1, "https://wetter.example.org/muenchen/morgen");
}

fn streaming(p: &mut Pill, _: &Option<Pixels>) {
    thinking(p, &None);
    let answer = ANSWER.get();
    let cut = answer
        .char_indices()
        .nth(150)
        .map_or(answer.len(), |(i, _)| i);
    p.scroll.content.push(&answer[..cut]);
}

/// What OpenRouter reports for a short answer of DeepSeek V4.1 Flash.
fn openrouter_answer(extended: bool, prompt: u32, cached: u32, out: u32) -> Vec<String> {
    let usage = Usage {
        prompt_tokens: Some(prompt),
        completion_tokens: Some(out),
        reasoning_tokens: Some(out / 3),
        cached_tokens: Some(cached),
        cache_write_tokens: None,
        cost: Some(
            (f64::from(prompt - cached) * 0.034
                + f64::from(cached) * 0.0085
                + f64::from(out) * 0.6)
                / 1e6,
        ),
        cost_source: Some(CostSource::Reported),
    };
    let meta = AnswerMeta {
        service: Some("OpenRouter".into()),
        provider: Some("DeepInfra".into()),
        tariff: Some(Tariff {
            input: 0.034,
            output: 0.6,
            cached_input: Some(0.0085),
            source: TariffSource::Catalog,
        }),
    };
    emberwick_store::meta::describe(
        Some("deepseek/deepseek-v4.1-flash"),
        &usage,
        &meta,
        extended,
    )
}

fn finish_with(p: &mut Pill, answer: &str, caption: Vec<String>) {
    p.scroll.content.push(answer);
    p.scroll
        .content
        .push(&format!("\n\n{}", MarkdownView::caption_markdown(&caption)));
    p.scroll.content.finish();
    if let Some(t) = p.turns.last_mut() {
        t.answer = answer.into();
        t.caption = caption;
    }
}

fn follow_up(p: &mut Pill, _: &Option<Pixels>) {
    p.turns.push(Turn {
        question: QUESTION.get().into(),
        answer: ANSWER.get().into(),
        caption: openrouter_answer(false, 1312, 0, 214),
    });
    p.turns.push(Turn {
        question: FOLLOW_UP_QUESTION.get().into(),
        answer: String::new(),
        caption: Vec::new(),
    });
    p.rebuild_answer_view();
    finish_with(p, FOLLOW_UP.get(), openrouter_answer(false, 1540, 1024, 57));
}

/// The extended metadata of an answer, the way a user sees it with the
/// setting on.
fn metadata(p: &mut Pill, _: &Option<Pixels>) {
    p.turns.push(Turn {
        question: FOLLOW_UP_QUESTION.get().into(),
        answer: String::new(),
        caption: Vec::new(),
    });
    finish_with(p, FOLLOW_UP.get(), openrouter_answer(true, 1540, 1024, 57));
}

fn no_key(p: &mut Pill, _: &Option<Pixels>) {
    p.banner = Some(Banner::new(
        BannerKind::Error,
        no_key_text(&Provider::default()),
        Some(BannerAction::OpenSettings),
    ));
    p.field.set_text(QUESTION.get());
}

/// The banner a module that is turned off in the runtime leaves.
fn module_off(p: &mut Pill, id: &str) {
    let mut config = Config::default();
    config.runtime.ocr.enabled = false;
    config.runtime.stt.enabled = false;
    if let Some(hint) = emberwick_models::modules::off_hint(&config, id) {
        p.show_banner(Banner::off(hint));
    }
}

/// The pill opened to talk while speech recognition is turned off.
fn stt_off(p: &mut Pill, _: &Option<Pixels>) {
    module_off(p, "stt");
}

/// "As text" while text recognition is turned off.
fn ocr_off(p: &mut Pill, _: &Option<Pixels>) {
    module_off(p, "ocr");
    p.field.set_text(SUMMARIZE.get());
}

fn error(p: &mut Pill, _: &Option<Pixels>) {
    p.turns.push(Turn {
        question: QUESTION.get().into(),
        answer: String::new(),
        caption: Vec::new(),
    });
    p.scroll.content.push(tr!(
        "## Wetter in München\n\nFür **morgen** sieht es",
        "## Weather in Munich\n\nHere is what **tomorrow** looks"
    ));
    p.scroll.content.finish();
    p.banner = Some(Banner::new(
        BannerKind::Error,
        tr!(
            "Die Antwort brach ab: Der Anbieter hat die Verbindung getrennt. Bitte noch einmal fragen.",
            "The answer stopped: the provider closed the connection. Please ask again."
        ),
        None,
    ));
}

/// The pointer rests on the microphone of the bare input row: the tooltip
/// sits above the window.
fn tooltip_hover(p: &mut Pill, _: &Option<Pixels>) {
    p.demo_input.push((0.5, DemoInput::Hover(Control::Mic)));
}

/// Tab from the text field to the first button: focus ring and tooltip.
fn tooltip_focus(p: &mut Pill, _: &Option<Pixels>) {
    p.field.set_text(SUMMARIZE.get());
    p.demo_input.push((0.5, DemoInput::Key(VK_TAB.0)));
}

/// The longest tooltip, which wraps.
fn tooltip_choice(p: &mut Pill, x: &Option<Pixels>) {
    choice(p, x);
    p.demo_input.push((0.5, DemoInput::Hover(Control::AsText)));
}

/// A button at the top edge of a full-height pill.
fn tooltip_header(p: &mut Pill, x: &Option<Pixels>) {
    follow_up(p, x);
    p.demo_input.push((0.9, DemoInput::Hover(Control::Close)));
}

/// The answer is being read aloud: the speaker button turned into a stop
/// button, with its tooltip.
fn reading(p: &mut Pill, x: &Option<Pixels>) {
    follow_up(p, x);
    p.demo_reading = true;
    p.demo_input.push((0.9, DemoInput::Hover(Control::Read)));
}

fn synthetic_thumb() -> Pixels {
    let (w, h) = (192u32, 120u32);
    let mut data = Vec::with_capacity((w * h * 4) as usize);
    for y in 0..h {
        for x in 0..w {
            let line = y % 12 < 3 && x > 16 && x < 16 + (y * 7 % 150);
            let v = if line { 90 } else { 235 };
            data.extend_from_slice(&[v, v, v, 255]);
        }
    }
    Pixels {
        data,
        width: w,
        height: h,
        stride: w * 4,
    }
}

/// A plain fake desktop: gradient wallpaper and two windows, so the blur
/// and tint have something to work on. Never the real screen.
pub(crate) fn desktop(gfx: &Gfx, mode: Mode) -> Result<ID2D1Bitmap1> {
    let s = DPI / 96.0;
    let (w, h) = DESK;
    let bmp = gfx.create_target_bitmap((w * s) as u32, (h * s) as u32, DPI)?;
    let dark = mode == Mode::Dark;
    let stops = if dark {
        [
            rgba(0x0A1630, 1.0),
            rgba(0x173A75, 1.0),
            rgba(0x2B1650, 1.0),
        ]
    } else {
        [
            rgba(0xC9DBF5, 1.0),
            rgba(0xE4EBF8, 1.0),
            rgba(0xF1DDEA, 1.0),
        ]
    };
    let bg = gfx.linear_gradient(
        v2(0.0, 0.0),
        v2(w, h),
        &[(0.0, stops[0]), (0.55, stops[1]), (1.0, stops[2])],
    )?;
    let (win_bg, bar, line) = if dark {
        (
            rgba(0x202020, 1.0),
            rgba(0x2B2B2B, 1.0),
            rgba(0xFFFFFF, 0.14),
        )
    } else {
        (
            rgba(0xFFFFFF, 1.0),
            rgba(0xF3F3F3, 1.0),
            rgba(0x000000, 0.12),
        )
    };
    // SAFETY: drawing into our own target between BeginDraw/EndDraw.
    unsafe {
        let dc = &gfx.dc;
        dc.SetTarget(&bmp);
        dc.SetDpi(DPI, DPI);
        dc.BeginDraw();
        dc.FillRectangle(&rect(0.0, 0.0, w, h), &bg);
        for (r, accent) in [
            (rect(70.0, 50.0, 820.0, 700.0), rgba(0x3A7BD5, 1.0)),
            (rect(870.0, 120.0, 1210.0, 520.0), rgba(0xE07A5F, 1.0)),
        ] {
            gfx.fill_rrect(r, 8.0, win_bg);
            gfx.fill_rrect(rect(r.left, r.top, r.right, r.top + 40.0), 8.0, bar);
            gfx.fill_rrect(
                xywh(r.left + 30.0, r.top + 70.0, (r.right - r.left) * 0.5, 22.0),
                4.0,
                accent,
            );
            let mut y = r.top + 120.0;
            while y < r.bottom - 30.0 {
                let len = (r.right - r.left - 60.0) * (0.55 + 0.4 * ((y * 0.37).sin().abs()));
                gfx.fill_rrect(xywh(r.left + 30.0, y, len, 9.0), 3.0, line);
                y += 22.0;
            }
        }
        // Taskbar.
        gfx.fill_rect(
            rect(0.0, h - 48.0, w, h),
            if dark {
                rgba(0x1C1C1C, 0.96)
            } else {
                rgba(0xEEEEEE, 0.96)
            },
        );
        dc.EndDraw(None, None)?;
    }
    Ok(bmp)
}

/// Places the window on the desktop and imitates DWM's acrylic (blurred
/// backdrop, tint, noise), border and shadow. A tooltip is placed the way the
/// live popup places it.
#[allow(clippy::too_many_arguments)]
pub(crate) fn compose(
    gfx: &Gfx,
    theme: &Theme,
    desk: &ID2D1Bitmap1,
    content: &ID2D1Bitmap1,
    client: (f32, f32),
    tip: Option<&Tooltip>,
    path: &Path,
    at: Place,
) -> Result<()> {
    let s = DPI / 96.0;
    let margin = 40.0;
    let top = match at {
        Place::AboveTaskbar => DESK.1 - 48.0 - 12.0 - client.1,
        Place::Top(y) => y,
    };
    let place = xywh(
        ((DESK.0 - client.0) / 2.0).round(),
        top.round(),
        client.0,
        client.1,
    );
    let tip = match tip {
        Some(t) => {
            let bubble = Bubble::new(gfx, &tooltip::text_format(gfx)?, &t.text)?;
            let work = rect(0.0, 0.0, DESK.0, DESK.1 - 48.0);
            let anchor = t.anchor.offset(place.left, place.top);
            let r = tooltip::place(anchor, bubble.size(), work, place, tooltip::GAP);
            Some((bubble, v2(snap(r.left, s), snap(r.top, s))))
        }
        None => None,
    };
    // The canvas shows the window with a margin, grown to take in the
    // tooltip; its corner stays on a 2 DIP grid (whole pixels at 150 %).
    let mut area = inflate(place, margin);
    if let Some((b, at)) = &tip {
        let r = inflate(xywh(at.x, at.y, b.width, b.height), tooltip::MARGIN);
        area = rect(
            area.left.min(r.left),
            area.top.min(r.top),
            area.right.max(r.right),
            area.bottom.max(r.bottom),
        );
    }
    let grid = |v: f32| (v / 2.0).floor() * 2.0;
    let src = rect(
        grid(area.left),
        grid(area.top),
        area.right.ceil(),
        area.bottom.ceil(),
    );
    let (cw, ch) = (src.width(), src.height());
    let canvas = gfx.create_target_bitmap((cw * s).round() as u32, (ch * s).round() as u32, DPI)?;
    let win = place.offset(-src.left, -src.top);
    let noise = gfx.noise_brush(DPI)?;
    let blur = gfx.gaussian_blur(30.0, true)?;
    // SAFETY: drawing into our own target between BeginDraw/EndDraw.
    unsafe {
        let dc = &gfx.dc;
        dc.SetTarget(&canvas);
        dc.SetDpi(DPI, DPI);
        dc.BeginDraw();
        let shadow = gfx.make_shadow(client.0, client.1, 8.0, 18.0, theme.shadow, DPI)?;
        dc.DrawBitmap(
            desk,
            Some(&rect(0.0, 0.0, cw, ch)),
            1.0,
            D2D1_INTERPOLATION_MODE_LINEAR,
            Some(&src),
            None,
        );
        shadow.draw(gfx, win, 8.0, 1.0);
        gfx.push_rounded_layer(win, 8.0, 1.0)?;
        blur.SetInput(0, desk, true);
        let img = blur.GetOutput()?;
        let from = D2D_RECT_F {
            left: place.left,
            top: place.top,
            right: place.right,
            bottom: place.bottom,
        };
        dc.DrawImage(
            &img,
            Some(&v2(win.left, win.top)),
            Some(&from),
            D2D1_INTERPOLATION_MODE_LINEAR,
            D2D1_COMPOSITE_MODE_SOURCE_OVER,
        );
        dc.FillRectangle(
            &win,
            gfx.solid(with_alpha(theme.acrylic.tint, theme.acrylic.tint_opacity)),
        );
        noise.SetOpacity(theme.acrylic.noise_opacity);
        dc.FillRectangle(&win, &noise);
        dc.DrawBitmap(
            content,
            Some(&win),
            1.0,
            D2D1_INTERPOLATION_MODE_NEAREST_NEIGHBOR,
            Some(&xywh(0.0, 0.0, client.0, client.1)),
            None,
        );
        gfx.pop_layer();
        let border = if theme.is_dark() {
            rgba(0xFFFFFF, 0.10)
        } else {
            rgba(0x000000, 0.10)
        };
        gfx.stroke_rrect(inflate(win, 1.0), 9.0, border, 1.0);
        if let Some((b, at)) = &tip {
            b.draw(gfx, theme, v2(at.x - src.left, at.y - src.top), s);
        }
        dc.EndDraw(None, None)?;
    }
    gfx.save_png(&canvas, &path.to_string_lossy(), None)
}
