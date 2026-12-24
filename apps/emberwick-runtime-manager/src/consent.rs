//! `--consent <id>`: the dialog that asks the user whether a program may search a folder,
//! be told about one of the user's wake words, or hear what is said after it.
//!
//! One dialog per user: the runtime starts a manager for every request, and a second one
//! hands over to the open dialog, which finds the new request in `runtime.consent.list`
//! within a second. Closing the dialog denies what is still open; requests whose time ran
//! out leave on their own (the runtime answers the program).
//!
//! The connection runs on a worker thread that owns the client and the queue
//! ([`ConsentQueue`]); the window only shows what the worker reports.

use std::hash::{Hash, Hasher};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use emberwick_core::config::Config;
use emberwick_core::{app, error, info, tr, warn};
use emberwick_fluent::{instance, win};
use emberwick_runtime_client::Client;
use emberwick_runtime_client::consent::{ConsentApi, ConsentQueue, ConsentRequest, Decision};
use slint::{CloseRequestResponse, ComponentHandle, Timer, TimerMode};

use crate::{ConsentState, ConsentWindow, Options, format};

/// "Erlauben" only works after this long, so a click or key meant for another window
/// never approves.
const ARM_AFTER: Duration = Duration::from_millis(1000);
/// How often the worker looks for new requests.
const POLL: Duration = Duration::from_secs(1);
/// How long a second instance tries to reach the first one.
const HAND_OVER: Duration = Duration::from_secs(5);

/// What the window shows.
struct View {
    request: ConsentRequest,
    /// Requests handled so far and in total, for "Anfrage 2 von 3".
    number: usize,
    total: usize,
}

enum Cmd {
    /// The answer for the request with this id: never for one the user has not seen.
    Answer(String, bool),
    /// The countdown reached zero.
    Expired,
    Close,
}

enum Update {
    // Boxed: a request is a few hundred bytes, `Done` nothing.
    Show(Box<View>),
    Done,
}

/// Dev runs on another pipe get dialogs of their own.
fn names() -> (String, String) {
    let mut h = std::collections::hash_map::DefaultHasher::new();
    emberwick_core::paths::runtime_pipe()
        .to_lowercase()
        .hash(&mut h);
    let id = format!("{}.RuntimeManager.Consent.{:016x}", app::APP_ID, h.finish());
    (format!("Local\\{id}"), id)
}

pub fn run(id: &str, options: &Options, started: Instant) -> i32 {
    let (mutex, property) = names();
    let _instance = if options.demo {
        None
    } else {
        match become_first(&mutex, &property) {
            Some(i) => Some(i),
            None => return 0,
        }
    };

    // Connect and read the request while the window is being built.
    let demo = options.demo;
    let first = id.to_string();
    let loader = std::thread::spawn(move || load(&first, demo));

    let config = Config::load().config;
    emberwick_core::i18n::init(&config);
    let ui = match ConsentWindow::new() {
        Ok(ui) => ui,
        Err(e) => {
            error!("Zustimmungsdialog konnte nicht erstellt werden: {e}");
            return 1;
        }
    };
    // Slint takes the translation only once a component exists.
    crate::apply_language();
    let theme = crate::theme_of(options, &config);
    ui.invoke_set_theme(crate::theme_index(theme));
    ui.global::<ConsentState>()
        .set_title(app::RUNTIME_DISPLAY_NAME.into());

    let (mut api, queue) = match loader.join() {
        Ok(Ok(loaded)) => loaded,
        Ok(Err(e)) => {
            warn!("Zustimmung {id}: {e}");
            return 0;
        }
        Err(_) => return 1,
    };
    let Some(view) = view_of(&queue) else {
        info!("Zustimmung {id}: keine offene Anfrage mehr");
        return 0;
    };
    let shown_at = Instant::now();
    show(&ui, &view);

    let (tx, rx) = mpsc::channel::<Cmd>();
    let (done_tx, done_rx) = mpsc::channel::<()>();
    let hwnd_cell = std::sync::Arc::new(std::sync::atomic::AtomicIsize::new(0));
    let weak = ui.as_weak();
    let hwnd_for_worker = hwnd_cell.clone();
    let prop = property.clone();
    std::thread::spawn(move || {
        work(&mut *api, queue, &rx, &hwnd_for_worker, &prop, |u| {
            let weak = weak.clone();
            let _ = slint::invoke_from_event_loop(move || {
                let Some(ui) = weak.upgrade() else { return };
                match u {
                    Update::Show(view) => show(&ui, &view),
                    Update::Done => {
                        let _ = slint::quit_event_loop();
                    }
                }
            });
        });
        let _ = done_tx.send(());
    });

    wire(&ui, tx.clone());
    let offscreen = options.offscreen;
    let dark = win::is_dark(theme);
    crate::when_native(&ui, move |_, hwnd| {
        win::style_title_bar(hwnd, dark);
        if !demo {
            instance::mark(hwnd, &property);
        }
        hwnd_cell.store(hwnd.0 as isize, std::sync::atomic::Ordering::SeqCst);
        if !offscreen {
            win::demand_attention(hwnd);
        }
    });
    let first_frame = emberwick_fluent::bench::FirstFrame::watch(&ui, started);
    let log_first = Timer::default();
    {
        let first_frame = first_frame.clone();
        log_first.start(TimerMode::SingleShot, Duration::from_secs(2), move || {
            if let Some(t) = first_frame.get() {
                info!(
                    "Zustimmungsdialog: erstes Bild nach {} ms (Anfrage geladen nach {} ms)",
                    t.as_millis(),
                    shown_at.duration_since(started).as_millis()
                );
            }
        });
    }
    let _dev = crate::finish_dev_run(&ui, options, started, "consent");
    let _quit = options.run_for.map(emberwick_fluent::bench::quit_after);
    if let Err(e) = ui.show() {
        error!("Zustimmungsdialog konnte nicht angezeigt werden: {e}");
        let _ = tx.send(Cmd::Close);
    } else if let Err(e) = slint::run_event_loop() {
        error!("Ereignisschleife beendet mit Fehler: {e}");
    }
    let _ = ui.hide();
    // Whatever is still open is denied before the process ends; a runtime that does not
    // answer in time lets the requests expire, which is a "no" as well.
    let _ = tx.send(Cmd::Close);
    let _ = done_rx.recv_timeout(Duration::from_secs(5));
    0
}

/// The mutex of the open dialog; `None` after handing over to it.
fn become_first(mutex: &str, property: &str) -> Option<instance::Instance> {
    let until = Instant::now() + HAND_OVER;
    loop {
        if let Some(i) = instance::acquire(mutex) {
            return Some(i);
        }
        // The runtime allowed this process the foreground; pass it on to the dialog.
        if instance::activate_existing(property, true) {
            info!("Zustimmung: an den offenen Dialog übergeben");
            return None;
        }
        // The open dialog is closing (no longer marked): take over once it has gone.
        if Instant::now() >= until {
            warn!("Zustimmung: offener Dialog antwortet nicht");
            return None;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

type Loaded = (Box<dyn ConsentApi + Send>, ConsentQueue);

fn load(first: &str, demo: bool) -> Result<Loaded, String> {
    let mut api: Box<dyn ConsentApi + Send> = if demo {
        Box::new(crate::demo::Consent::default())
    } else {
        // Never start a runtime here: a request lives in the runtime that made it.
        let pipe = emberwick_core::paths::runtime_pipe();
        let mut client =
            Client::connect_to(&pipe, Duration::from_secs(3)).map_err(|e| e.to_string())?;
        client
            .hello(crate::CLIENT_NAME)
            .map_err(|e| e.to_string())?;
        Box::new(client)
    };
    let queue =
        ConsentQueue::load(&mut *api, Some(first), Instant::now()).map_err(|e| e.to_string())?;
    Ok((api, queue))
}

fn view_of(q: &ConsentQueue) -> Option<View> {
    let request = q.current()?.clone();
    let handled = q.decisions().len();
    Some(View {
        request,
        number: handled + 1,
        total: handled + 1 + q.waiting(),
    })
}

fn work(
    api: &mut dyn ConsentApi,
    mut q: ConsentQueue,
    rx: &mpsc::Receiver<Cmd>,
    hwnd: &std::sync::atomic::AtomicIsize,
    property: &str,
    send: impl Fn(Update),
) {
    let window = || {
        let h = hwnd.load(std::sync::atomic::Ordering::SeqCst);
        (h != 0).then_some(windows::Win32::Foundation::HWND(h as *mut _))
    };
    loop {
        let cmd = rx.recv_timeout(POLL);
        let now = Instant::now();
        match cmd {
            Ok(Cmd::Answer(id, _)) if q.current().is_none_or(|r| r.id != id) => {
                info!("Zustimmung {id}: Antwort kam nach dem Wechsel, verworfen");
            }
            Ok(Cmd::Answer(id, allow)) => match q.answer(api, allow) {
                Ok(Decision::Allowed) => info!("Zustimmung {id}: erlaubt"),
                Ok(Decision::Denied) => info!("Zustimmung {id}: abgelehnt"),
                Ok(d) => info!("Zustimmung {id}: schon beendet ({d:?})"),
                Err(e) => warn!("Zustimmung {id}: Antwort nicht angekommen: {e}"),
            },
            Ok(Cmd::Close) | Err(mpsc::RecvTimeoutError::Disconnected) => {
                let open = q.waiting() + usize::from(!q.is_empty());
                for e in q.close(api) {
                    warn!("Zustimmung: Ablehnung nicht angekommen: {e}");
                }
                if open > 0 {
                    info!("Zustimmungsdialog geschlossen: {open} Anfrage(n) abgelehnt");
                }
                send(Update::Done);
                return;
            }
            Ok(Cmd::Expired) | Err(mpsc::RecvTimeoutError::Timeout) => {}
        }
        if q.expire(now) {
            info!("Zustimmung: Anfrage abgelaufen");
        }
        if let Err(e) = q.refresh(api, now) {
            // The requests ended with the runtime.
            warn!("Zustimmung: Laufzeit nicht mehr erreichbar: {e}");
            q.close(api);
            send(Update::Done);
            return;
        }
        if q.is_empty() {
            // Stop taking over new requests, then look once more: one that came in
            // between was handed to this dialog and is listed by now.
            if let Some(h) = window() {
                instance::unmark(h, property);
            }
            if q.refresh(api, Instant::now()).is_err() || q.is_empty() {
                send(Update::Done);
                return;
            }
            if let Some(h) = window() {
                instance::mark(h, property);
            }
        }
        // Also unchanged: the count of waiting requests may have changed, and an
        // answer that found its request gone must release the buttons.
        if let Some(view) = view_of(&q) {
            send(Update::Show(Box::new(view)));
        }
    }
}

thread_local! {
    static ARM: Timer = Timer::default();
    static TICK: Timer = Timer::default();
    static SHOWN: std::cell::RefCell<String> = const { std::cell::RefCell::new(String::new()) };
}

fn show(ui: &ConsentWindow, view: &View) {
    let state = ui.global::<ConsentState>();
    let r = &view.request;
    let fresh = SHOWN.with(|s| {
        let mut s = s.borrow_mut();
        let fresh = *s != r.id;
        s.clone_from(&r.id);
        fresh
    });
    state.set_app_name(format::app_name(&r.app_name).into());
    state.set_app_exe(r.app_exe.clone().into());
    state.set_kind(kind_index(&r.kind));
    state.set_folder(r.folder.clone().into());
    state.set_photos(r.content == emberwick_runtime_client::consent::CONTENT_PHOTOS);
    state.set_phrase(r.phrase.clone().into());
    state.set_position(if view.total > 1 {
        tr!(
            "Anfrage {n} von {total}",
            "Request {n} of {total}",
            n = view.number,
            total = view.total
        )
        .into()
    } else {
        Default::default()
    });
    state.set_busy(false);
    if fresh {
        state.set_armed(false);
        ui.invoke_focus_deny();
        let weak = ui.as_weak();
        ARM.with(|t| {
            t.start(TimerMode::SingleShot, ARM_AFTER, move || {
                if let Some(ui) = weak.upgrade() {
                    ui.global::<ConsentState>().set_armed(true);
                }
            })
        });
        DEADLINE.with(|d| d.set(Some(r.deadline)));
        update_countdown(ui);
    }
}

/// `ConsentState.kind` of a request kind.
fn kind_index(kind: &str) -> i32 {
    use emberwick_runtime_client::consent::{KIND_WAKEWORD_AUDIO, KIND_WAKEWORD_NOTIFY};
    match kind {
        KIND_WAKEWORD_NOTIFY => 1,
        KIND_WAKEWORD_AUDIO => 2,
        _ => 0,
    }
}

fn shown_id() -> String {
    SHOWN.with(|s| s.borrow().clone())
}

thread_local! {
    static DEADLINE: std::cell::Cell<Option<Instant>> = const { std::cell::Cell::new(None) };
}

fn update_countdown(ui: &ConsentWindow) -> bool {
    let Some(deadline) = DEADLINE.with(std::cell::Cell::get) else {
        return false;
    };
    let left = deadline.saturating_duration_since(Instant::now());
    ui.global::<ConsentState>().set_remaining(
        tr!(
            "Läuft ab in {t}",
            "Expires in {t}",
            t = format::countdown(left)
        )
        .into(),
    );
    left.is_zero()
}

fn wire(ui: &ConsentWindow, tx: mpsc::Sender<Cmd>) {
    let state = ui.global::<ConsentState>();
    let (t, w) = (tx.clone(), ui.as_weak());
    state.on_allow(move || {
        let Some(ui) = w.upgrade() else { return };
        let s = ui.global::<ConsentState>();
        if !s.get_armed() || s.get_busy() {
            return;
        }
        s.set_busy(true);
        let _ = t.send(Cmd::Answer(shown_id(), true));
    });
    let (t, w) = (tx.clone(), ui.as_weak());
    state.on_deny(move || {
        let Some(ui) = w.upgrade() else { return };
        let s = ui.global::<ConsentState>();
        if s.get_busy() {
            return;
        }
        s.set_busy(true);
        let _ = t.send(Cmd::Answer(shown_id(), false));
    });
    let t = tx.clone();
    ui.window().on_close_requested(move || {
        let _ = t.send(Cmd::Close);
        CloseRequestResponse::HideWindow
    });
    let weak = ui.as_weak();
    TICK.with(|timer| {
        timer.start(TimerMode::Repeated, Duration::from_millis(250), move || {
            if let Some(ui) = weak.upgrade()
                && update_countdown(&ui)
            {
                DEADLINE.with(|d| d.set(None));
                let _ = tx.send(Cmd::Expired);
            }
        })
    });
}
