//! Every widget in one window: buttons, icon buttons with tooltips, text
//! fields and a scroll view, with a short scripted interaction (focus,
//! typing, wheel, hovering the scrollbar, resting on two icon buttons, a
//! click that closes the tooltip).
//!
//! ```text
//! cargo run -p pilotlight-ui --release --example widgets_demo                   live, closes itself after 5 s
//! cargo run -p pilotlight-ui --release --example widgets_demo -- --bench        live, rendering every vsync
//! cargo run -p pilotlight-ui --release --example widgets_demo -- --snapshot out/widgets.png --at 2.8 --theme light
//! ```

mod common;

use common::*;
use pilotlight_ui::acrylic::{Backdrop, Corners};
use pilotlight_ui::gfx::{Gfx, inflate, rect, v2, xywh};
use pilotlight_ui::host::{Host, RunOptions, Scene, WindowSpec, render_offscreen};
use pilotlight_ui::metrics::{MemInfo, mem_info};
use pilotlight_ui::text::{self, Label, icon};
use pilotlight_ui::theme::Theme;
use pilotlight_ui::widget::{Action, Cx, DrawCx, Input, Router, Widget, WidgetId};
use pilotlight_ui::widgets::{Button, ButtonStyle, MarkdownView, ScrollView, TextField};
use pilotlight_ui::window::{self, Mods};
use windows::Win32::Foundation::RECT;
use windows::Win32::Graphics::Direct2D::D2D1_DRAW_TEXT_OPTIONS_NONE;
use windows::Win32::UI::WindowsAndMessaging::{FindWindowW, GetWindowRect, IsWindowVisible};
use windows::core::Result;
use windows::core::w;

const W: f32 = 520.0;
const H: f32 = 620.0;
const PAD: f32 = 24.0;
const DPI: f32 = 168.0;

const LIST: &str = "\
1. **Longyearbyen** – Hauptort, rund 2500 Einwohner
2. **Barentsburg** – russische Bergbausiedlung
3. **Ny-Ålesund** – Forschungsstation, nördlichste Siedlung
4. **Pyramiden** – verlassene Bergbaustadt
5. **Sveagruva** – ehemaliges Kohlebergwerk
6. **Hornsund** – polnische Forschungsstation
7. **Kinnvika** – historische Station auf Nordaustlandet
8. **Isfjord Radio** – alte Funkstation am Kapp Linné
9. **Bjørnøya** – Bäreninsel mit Wetterstation
10. **Hopen** – kleine Insel mit Wetterstation
";

/// One scripted input, delivered once its time has come.
struct Step {
    at: f64,
    input: Input,
}

struct Demo {
    t0: Option<f64>,
    router: Router,
    std_btn: Button,
    accent_btn: Button,
    subtle_btn: Button,
    disabled_btn: Button,
    icons: [Button; 4],
    compact: Button,
    name: TextField,
    filled: TextField,
    disabled_field: TextField,
    list: ScrollView<MarkdownView>,
    titles: Vec<(Label, f32)>,
    status: Option<Label>,
    status_text: String,
    script: Vec<Step>,
    next_step: usize,
    w: f32,
    h: f32,
    /// Memory before the first tooltip and while the second one shows.
    mem: [Option<MemInfo>; 2],
    /// Whether the tooltip window was on screen while the second one showed.
    popup: Option<String>,
}

fn mods() -> Mods {
    Mods::default()
}

impl Demo {
    fn new() -> Self {
        let mut disabled_btn = Button::new("Deaktiviert");
        disabled_btn.set_enabled(false);
        let mut disabled_field = TextField::new("Deaktiviert");
        disabled_field.set_enabled(false);
        let mut filled = TextField::new("");
        filled.set_text("Größe der Übersicht");
        let mut list = ScrollView::new(MarkdownView::new().with_padding(12.0, 10.0, 18.0, 10.0));
        list.content.set_markdown(LIST);
        // Typing, a wheel notch over the list, then resting on its scrollbar.
        let mut script = vec![Step {
            at: 0.3,
            input: Input::KeyDown {
                key: 0x09,
                repeat: false,
                mods: mods(),
            },
        }];
        for (i, c) in "Spitzbergen".chars().enumerate() {
            script.push(Step {
                at: 0.45 + i as f64 * 0.05,
                input: Input::Char(c),
            });
        }
        let list_pos = v2(W / 2.0, 520.0);
        script.push(Step {
            at: 1.1,
            input: Input::PointerMove {
                pos: list_pos,
                down: false,
                mods: mods(),
            },
        });
        script.push(Step {
            at: 1.15,
            input: Input::Wheel {
                pos: list_pos,
                dx: 0.0,
                dy: 96.0,
                precise: false,
            },
        });
        script.push(Step {
            at: 1.5,
            input: Input::PointerMove {
                pos: v2(W - PAD - 4.0, 520.0),
                down: false,
                mods: mods(),
            },
        });
        // Resting on the first icon button, moving on to the second (the
        // tooltip follows quickly), then a click that closes it.
        let icon = |i: f32| v2(PAD + 16.0 + i * 36.0, 156.0);
        for (at, input) in [
            (
                2.0,
                Input::PointerMove {
                    pos: icon(0.0),
                    down: false,
                    mods: mods(),
                },
            ),
            (
                3.0,
                Input::PointerMove {
                    pos: icon(1.0),
                    down: false,
                    mods: mods(),
                },
            ),
            (
                3.8,
                Input::PointerDown {
                    pos: icon(1.0),
                    button: pilotlight_ui::widget::PointerButton::Primary,
                    clicks: 1,
                    mods: mods(),
                    pen: false,
                },
            ),
            (
                3.85,
                Input::PointerUp {
                    pos: icon(1.0),
                    mods: mods(),
                },
            ),
        ] {
            script.push(Step { at, input });
        }
        Self {
            t0: None,
            router: Router::default(),
            std_btn: Button::new("Abbrechen"),
            accent_btn: Button::new("Speichern").with_style(ButtonStyle::Accent),
            subtle_btn: Button::new("Mehr")
                .with_icon(icon::CHEVRON_DOWN)
                .with_style(ButtonStyle::Subtle),
            disabled_btn,
            icons: [
                Button::icon(icon::SEARCH).with_tooltip("Suchen"),
                Button::icon(icon::SETTINGS).with_tooltip("Einstellungen"),
                Button::icon(icon::HISTORY).with_tooltip("Verlauf"),
                Button::icon(icon::REFRESH).with_tooltip("Aktualisieren"),
            ],
            compact: Button::new("Kopieren")
                .with_icon(icon::COPY)
                .with_style(ButtonStyle::Subtle)
                .compact(),
            name: TextField::new("Ort eingeben"),
            filled,
            disabled_field,
            list,
            titles: Vec::new(),
            status: None,
            status_text: "Bereit".into(),
            script,
            next_step: 0,
            w: W,
            h: H,
            mem: [None, None],
            popup: None,
        }
    }

    fn layout(&mut self, cx: &mut Cx) {
        let w = self.w;
        let mut x = PAD;
        let y = 96.0;
        // The name field comes first in Tab order, so the scripted Tab lands there.
        for b in [
            &mut self.std_btn,
            &mut self.accent_btn,
            &mut self.subtle_btn,
            &mut self.disabled_btn,
        ] {
            let (bw, bh) = b.preferred_size(cx.gfx, cx.fonts).unwrap_or((96.0, 32.0));
            b.set_rect(xywh(x, y, bw.max(96.0), bh));
            x += bw.max(96.0) + 8.0;
        }
        let y = 140.0;
        let mut x = PAD;
        for b in self.icons.iter_mut() {
            b.set_rect(xywh(x, y, 32.0, 32.0));
            x += 36.0;
        }
        let (cw, ch) = self
            .compact
            .preferred_size(cx.gfx, cx.fonts)
            .unwrap_or((90.0, 24.0));
        self.compact
            .set_rect(xywh(x + 8.0, y + (32.0 - ch) / 2.0, cw, ch));
        self.name.set_rect(xywh(PAD, 224.0, w - 2.0 * PAD, 32.0));
        self.filled
            .set_rect(xywh(PAD, 264.0, (w - 2.0 * PAD - 8.0) / 2.0, 32.0));
        self.disabled_field.set_rect(xywh(
            PAD + (w - 2.0 * PAD + 8.0) / 2.0,
            264.0,
            (w - 2.0 * PAD - 8.0) / 2.0,
            32.0,
        ));
        self.list
            .set_rect(rect(PAD + 1.0, 349.0, w - PAD - 1.0, self.h - 57.0));
    }

    fn widgets(&mut self) -> (&mut Router, Vec<&mut dyn Widget>) {
        let Demo {
            router,
            std_btn,
            accent_btn,
            subtle_btn,
            disabled_btn,
            icons,
            compact,
            name,
            filled,
            disabled_field,
            list,
            ..
        } = self;
        let mut v: Vec<&mut dyn Widget> = vec![
            name,
            filled,
            disabled_field,
            std_btn,
            accent_btn,
            subtle_btn,
            disabled_btn,
        ];
        for b in icons.iter_mut() {
            v.push(b);
        }
        v.push(compact);
        v.push(list);
        (router, v)
    }

    fn handle_actions(&mut self, cx: &mut Cx) {
        let actions = std::mem::take(&mut cx.out.actions);
        for a in actions {
            let s = match a {
                Action::Clicked(id) => format!("Geklickt: {}", self.name_of(id)),
                Action::Submitted(_, text) => format!("Abgeschickt: {text}"),
                Action::LinkOpened(url) => format!("Link geöffnet: {url}"),
                Action::Copied(_) => "In die Zwischenablage kopiert".into(),
                Action::TextChanged(_) => continue,
            };
            self.status_text = s;
            self.status = None;
        }
    }

    fn name_of(&self, id: WidgetId) -> String {
        let all = [
            &self.std_btn,
            &self.accent_btn,
            &self.subtle_btn,
            &self.disabled_btn,
            &self.compact,
        ];
        all.iter()
            .find(|b| b.id() == id)
            .map_or_else(|| "Symbolschaltfläche".into(), |b| b.text().to_string())
    }
}

impl Scene for Demo {
    fn input(&mut self, e: &Input, cx: &mut Cx) {
        let (router, mut ws) = self.widgets();
        router.dispatch(e, &mut ws, cx);
        self.handle_actions(cx);
    }

    fn update(&mut self, cx: &mut Cx) {
        let t0 = *self.t0.get_or_insert(cx.now);
        let t = cx.now - t0;
        while let Some(step) = self.script.get(self.next_step)
            && t >= step.at
        {
            let e = step.input.clone();
            self.next_step += 1;
            self.input(&e, cx);
        }
        if self.next_step < self.script.len() {
            cx.wake_at(t0 + self.script[self.next_step].at);
        }
        self.layout(cx);
        let (router, mut ws) = self.widgets();
        for w in ws.iter_mut() {
            w.update(cx);
        }
        router.update_tooltip(&mut ws, cx);
        if t >= 1.9 && self.mem[0].is_none() {
            self.mem[0] = Some(mem_info());
        }
        if t >= 3.5 && self.mem[1].is_none() {
            self.mem[1] = Some(mem_info());
            self.popup = Some(popup_state());
        }
        for at in [1.9, 3.5] {
            if t < at {
                cx.wake_at(t0 + at);
                break;
            }
        }
    }

    fn draw(&mut self, dc: &mut DrawCx) -> Result<()> {
        let (gfx, th) = (dc.gfx, dc.theme);
        gfx.fill_rect(rect(0.0, 0.0, self.w, self.h), th.c.solid_base);
        if self.titles.is_empty() {
            let title = text::format_style(gfx, &text::ramp::SUBTITLE, false)?;
            self.titles
                .push((text::label(gfx, &title, "Steuerelemente")?, 20.0));
            for (s, y) in [
                ("Schaltflächen", 66.0),
                ("Textfelder", 196.0),
                ("Bildlauf", 320.0),
            ] {
                self.titles
                    .push((text::label(gfx, &dc.fonts.body_strong, s)?, y));
            }
        }
        for (l, y) in &self.titles {
            unsafe {
                gfx.dc.DrawTextLayout(
                    v2(PAD, *y),
                    &l.layout,
                    gfx.solid(th.c.text_primary),
                    D2D1_DRAW_TEXT_OPTIONS_NONE,
                )
            };
        }
        // Card behind the scroll view.
        let card = inflate(self.list.bounds(), 1.0);
        gfx.fill_rrect(card, 8.0, th.c.card_fill);
        gfx.stroke_rrect(card, 8.0, th.c.card_stroke, 1.0);
        let (_, mut ws) = self.widgets();
        for w in ws.iter_mut() {
            w.draw(dc)?;
        }
        if self.status.is_none() {
            self.status = Some(text::label(gfx, &dc.fonts.caption, &self.status_text)?);
        }
        if let Some(l) = &self.status {
            unsafe {
                gfx.dc.DrawTextLayout(
                    v2(PAD, self.h - 38.0),
                    &l.layout,
                    gfx.solid(th.c.text_secondary),
                    D2D1_DRAW_TEXT_OPTIONS_NONE,
                )
            };
        }
        Ok(())
    }

    fn resized(&mut self, w: f32, h: f32, _cx: &mut Cx) {
        self.w = w;
        self.h = h;
    }

    fn focus_state(&self) -> (Option<WidgetId>, bool) {
        (self.router.focus, self.router.focus_visible)
    }
}

/// The tooltip window as the system sees it: visible, and where.
fn popup_state() -> String {
    unsafe {
        match FindWindowW(w!("CtsTooltip"), None) {
            Ok(h) => {
                let mut r = RECT::default();
                let _ = GetWindowRect(h, &mut r);
                format!(
                    "visible {}, {}x{} px at ({}, {})",
                    IsWindowVisible(h).as_bool(),
                    r.right - r.left,
                    r.bottom - r.top,
                    r.left,
                    r.top
                )
            }
            Err(_) => "not created".into(),
        }
    }
}

fn snapshot(theme: &Theme, path: &str, at: f64) -> Result<()> {
    let gfx = Gfx::new()?;
    let mut demo = Demo::new();
    let off = render_offscreen(&gfx, &mut demo, theme, (W, H), DPI, at, 120.0)?;
    let tip = off.tooltip.as_ref().map(|t| (t, theme));
    save_on_background(
        &gfx,
        &off.bitmap,
        off.client,
        theme.c.solid_base,
        tip,
        DPI,
        path,
    )?;
    println!(
        "snapshot {path}: t = {at:.2} s, {} of {} scripted inputs",
        demo.next_step,
        demo.script.len()
    );
    Ok(())
}

fn live(theme: &Theme, max_s: f64, continuous: bool) -> Result<()> {
    arm_watchdog(max_s + 2.0);
    let gfx = Gfx::new()?;
    let mon = window::primary_monitor();
    let s = mon.scale();
    let (pw, ph) = ((W * s).round() as i32, (H * s).round() as i32);
    let work = mon.work;
    let left = work.left + (work.right - work.left - pw) / 2;
    let top = work.top + (work.bottom - work.top - ph) / 2;
    let mut spec = WindowSpec::popup(
        "CtsWidgetsDemo",
        "Steuerelemente",
        RECT {
            left,
            top,
            right: left + pw,
            bottom: top + ph,
        },
    );
    spec.no_activate = true;
    spec.backdrop = Backdrop::None;
    spec.corners = Corners::Round;
    let mut host = Host::new(&gfx, &spec, theme.clone())?;
    let mut demo = Demo::new();
    let report = host.run(
        &mut demo,
        RunOptions {
            max_seconds: Some(max_s),
            no_activate: true,
            continuous,
        },
    )?;
    println!(
        "widgets_demo live: {} frames, first frame {:.0} ms after start, DWM {:.0} Hz",
        report.frame_count, report.first_frame_ms, report.refresh_hz
    );
    print_frames(&report.frames, report.refresh_hz);
    print_mem("first frame", report.mem_first_frame);
    if let [Some(before), Some(after)] = demo.mem {
        print_mem("before tooltips", before);
        print_mem("with a tooltip shown", after);
    }
    if let Some(p) = &demo.popup {
        println!("  tooltip window: {p}");
    }
    print_mem("peak", report.mem_peak);
    print_mem("end", mem_info());
    Ok(())
}

fn main() -> Result<()> {
    let args = Args::parse();
    window::init_process();
    let theme = args.theme();
    if let Some(path) = &args.snapshot {
        return snapshot(&theme, path, args.at);
    }
    live(&theme, args.max_seconds, args.bench)
}
