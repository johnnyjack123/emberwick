//! Spike: Circle-to-Search overlay and assistant pill, drawn by hand with
//! Direct2D / DirectWrite / DirectComposition. See RESULTS.md.

#![windows_subsystem = "console"]

mod capture;
mod live;
mod overlay;
mod pill;
mod ui;

use ui::theme::{self, GOOGLE_COLORS, Mode, Theme};

#[derive(Clone, Debug)]
pub struct Args {
    pub mode: String,
    pub demo: bool,
    pub theme: Option<Mode>,
    pub glow: [theme::Color; 4],
    pub snapshot: Option<String>,
    pub at: f64,
    pub crop: Option<(i32, i32, i32, i32)>,
    pub real_screen: bool,
    pub verify: bool,
    pub verify_crop: Option<String>,
    pub verify_at: f64,
    pub style: String,
    pub anim: String,
    pub exclude: bool,
    pub force_active: bool,
    pub hold: Option<f32>,
    pub mem_trace: bool,
    pub plain_bg: bool,
    pub warp: bool,
    pub backdrop: String,
}

impl Args {
    pub fn theme(&self) -> Theme {
        Theme::new(self.theme.unwrap_or_else(theme::system_mode), self.glow)
    }
}

fn usage() -> ! {
    eprintln!(
        "usage:\n  overlay-ui overlay [--demo] [--theme dark|light|system] [--glow-colors #a,#b,#c,#d]\n\
         \x20                    [--snapshot FILE --at SECONDS [--crop x,y,w,h] [--real-screen]] [--verify [--verify-crop FILE]]\n\
         \x20 overlay-ui pill    [--demo] [--theme ...] [--style nrb|redir|frame] [--anim content|layered]\n\
         \x20                    [--no-exclude] [--force-active] [--hold P] [--verify-crop FILE] [--verify-at S]\n\
         \x20                    [--backdrop accent|acrylic|mica|none]\n\
         \x20                    [--snapshot FILE --at SECONDS]\n\
         \x20 overlay-ui overlay --snapshot FILE --at 0 --mem-trace [--plain-bg]   (offscreen private-bytes trace)\n\
         \x20 overlay-ui probe [--warp]   (reproducer for the one-time Adreno driver allocation)"
    );
    std::process::exit(2);
}

fn parse() -> Args {
    let mut it = std::env::args().skip(1);
    let mode = it.next().unwrap_or_else(|| usage());
    let mut a = Args {
        mode,
        demo: false,
        theme: None,
        glow: GOOGLE_COLORS,
        snapshot: None,
        at: 1.0,
        crop: None,
        real_screen: false,
        verify: false,
        verify_crop: None,
        verify_at: 1.5,
        style: "nrb".into(),
        anim: "content".into(),
        exclude: true,
        force_active: false,
        hold: None,
        mem_trace: false,
        plain_bg: false,
        warp: false,
        backdrop: "accent".into(),
    };
    while let Some(k) = it.next() {
        let mut val = || it.next().unwrap_or_else(|| usage());
        match k.as_str() {
            "--demo" => a.demo = true,
            "--theme" => {
                a.theme = match val().as_str() {
                    "dark" => Some(Mode::Dark),
                    "light" => Some(Mode::Light),
                    _ => None,
                }
            }
            "--glow-colors" => {
                let v = val();
                let cols: Vec<_> = v.split(',').filter_map(theme::parse_hex).collect();
                if cols.len() == 4 {
                    a.glow = [cols[0], cols[1], cols[2], cols[3]];
                } else {
                    usage();
                }
            }
            "--snapshot" => a.snapshot = Some(val()),
            "--at" => a.at = val().parse().unwrap_or_else(|_| usage()),
            "--crop" => {
                let v: Vec<i32> = val().split(',').filter_map(|s| s.parse().ok()).collect();
                if v.len() != 4 {
                    usage();
                }
                a.crop = Some((v[0], v[1], v[2], v[3]));
            }
            "--real-screen" => a.real_screen = true,
            "--verify" => a.verify = true,
            "--verify-crop" => a.verify_crop = Some(val()),
            "--verify-at" => a.verify_at = val().parse().unwrap_or_else(|_| usage()),
            "--style" => a.style = val(),
            "--anim" => a.anim = val(),
            "--no-exclude" => a.exclude = false,
            "--force-active" => a.force_active = true,
            "--mem-trace" => a.mem_trace = true,
            "--plain-bg" => a.plain_bg = true,
            "--warp" => a.warp = true,
            "--backdrop" => a.backdrop = val(),
            "--hold" => a.hold = Some(val().parse().unwrap_or_else(|_| usage())),
            _ => usage(),
        }
    }
    a
}

fn main() {
    let mut marks = ui::metrics::Marks::default();
    marks.mark("main() entered");
    let args = parse();
    ui::window::enable_per_monitor_dpi();
    let r = match (args.mode.as_str(), args.snapshot.is_some()) {
        ("overlay", true) => live::overlay_snapshot(&args),
        ("overlay", false) => live::run_overlay(&args, marks),
        ("pill", true) => live::pill_snapshot(&args),
        ("pill", false) => live::run_pill(&args, marks),
        ("probe", _) => live::mem_probe(&args),
        _ => usage(),
    };
    if let Err(e) = r {
        eprintln!("error: {e:?}");
        std::process::exit(1);
    }
}
