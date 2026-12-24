//! A small wizard on top of `TaskDialogIndirect`: one window whose pages are
//! swapped with `TDM_NAVIGATE_PAGE`, driven by a [`Flow`].
//!
//! Task dialogs are the system's own installer-style dialogs: native look,
//! keyboard and screen reader support, high contrast, scaling, and no UI code or
//! framework in the setup (Slint would add megabytes to a tool that runs once).

use std::time::Instant;

use windows::Win32::Foundation::{HWND, LPARAM, S_FALSE, S_OK, WPARAM};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Controls::{
    TASKDIALOG_BUTTON, TASKDIALOG_COMMON_BUTTON_FLAGS, TASKDIALOGCONFIG, TASKDIALOGCONFIG_0,
    TASKDIALOGCONFIG_1, TD_ERROR_ICON, TD_INFORMATION_ICON, TD_WARNING_ICON, TDE_CONTENT,
    TDE_MAIN_INSTRUCTION, TDF_ALLOW_DIALOG_CANCELLATION, TDF_CALLBACK_TIMER, TDF_ENABLE_HYPERLINKS,
    TDF_SHOW_MARQUEE_PROGRESS_BAR, TDF_USE_COMMAND_LINKS, TDF_USE_HICON_MAIN,
    TDF_VERIFICATION_FLAG_CHECKED, TDM_CLICK_BUTTON, TDM_ENABLE_BUTTON, TDM_NAVIGATE_PAGE,
    TDM_SET_BUTTON_ELEVATION_REQUIRED_STATE, TDM_SET_ELEMENT_TEXT, TDM_SET_MARQUEE_PROGRESS_BAR,
    TDM_SET_PROGRESS_BAR_MARQUEE, TDM_SET_PROGRESS_BAR_POS, TDM_SET_PROGRESS_BAR_RANGE,
    TDN_BUTTON_CLICKED, TDN_CREATED, TDN_HYPERLINK_CLICKED, TDN_NAVIGATED, TDN_RADIO_BUTTON_CLICKED, TDN_TIMER,
    TDN_VERIFICATION_CLICKED, TaskDialogIndirect,
};
use windows::Win32::UI::WindowsAndMessaging::{HICON, IDCANCEL, LoadIconW, SendMessageW};
use windows::core::{HRESULT, PCWSTR};

/// Standard button ids, as `TaskDialogIndirect` reports them.
pub const ID_CANCEL: i32 = IDCANCEL.0;
pub const ID_CLOSE: i32 = 8;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Icon {
    /// The app icon.
    #[default]
    App,
    Warning,
    Error,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Bar {
    #[default]
    None,
    /// Starts as marquee; [`Dialog::set_marquee`] switches it to a 0â€“1000 bar.
    Marquee,
}

#[derive(Clone, Debug, Default)]
pub struct Page {
    pub main: String,
    pub content: String,
    pub expanded: Option<String>,
    pub footer: Option<String>,
    /// Custom buttons: id and text. With `command_links`, a second line after
    /// `\n` becomes the note under the link.
    pub buttons: Vec<(i32, String)>,
    pub command_links: bool,
    pub default_button: i32,
    pub radios: Vec<(i32, String)>,
    pub default_radio: i32,
    pub verification: Option<(String, bool)>,
    pub cancel: bool,
    pub close: bool,
    pub bar: Bar,
    pub icon: Icon,
    /// Custom buttons that get the UAC shield.
    pub shield: Vec<i32>,
    /// `<a href="…">` in content, expanded text and footer becomes a link. Off by
    /// default: other text (paths, error messages) must not turn into markup.
    pub links: bool,
}

#[derive(Debug)]
pub enum Event {
    /// The page is on screen (first page or after navigating).
    Shown,
    Button(i32),
    Radio(i32),
    Verification(bool),
    /// A link of a page with `links` was clicked; its href.
    Link(String),
    /// Every ~200 ms.
    Timer,
}

pub enum Reply {
    /// Buttons close the dialog, everything else carries on.
    Default,
    /// A button that must not close the dialog.
    Stay,
    Navigate(Box<Page>),
}

pub trait Flow {
    fn first(&mut self) -> Page;
    fn on(&mut self, dialog: &Dialog, event: Event) -> Reply;
}

/// The window behind the current page, for the flow's calls back into it.
pub struct Dialog {
    hwnd: HWND,
}

impl Dialog {
    pub fn hwnd(&self) -> HWND {
        self.hwnd
    }

    fn send(&self, msg: u32, wparam: usize, lparam: isize) -> isize {
        // SAFETY: messages to the task dialog on its own thread.
        unsafe { SendMessageW(self.hwnd, msg, Some(WPARAM(wparam)), Some(LPARAM(lparam))) }.0
    }

    pub fn set_content(&self, text: &str) {
        self.set_element(TDE_CONTENT.0, text);
    }

    pub fn set_main(&self, text: &str) {
        self.set_element(TDE_MAIN_INSTRUCTION.0, text);
    }

    fn set_element(&self, element: i32, text: &str) {
        // The dialog copies the text during the call.
        let wide = emberwick_core::wide(text);
        self.send(
            TDM_SET_ELEMENT_TEXT.0 as u32,
            element as usize,
            wide.as_ptr() as isize,
        );
    }

    /// `permille` of 1000.
    pub fn set_progress(&self, permille: u32) {
        self.send(
            TDM_SET_PROGRESS_BAR_POS.0 as u32,
            permille.min(1000) as usize,
            0,
        );
    }

    /// Switches the bar between marquee and position.
    pub fn set_marquee(&self, on: bool) {
        self.send(TDM_SET_MARQUEE_PROGRESS_BAR.0 as u32, on as usize, 0);
        if on {
            self.send(TDM_SET_PROGRESS_BAR_MARQUEE.0 as u32, 1, 30);
        } else {
            self.send(
                TDM_SET_PROGRESS_BAR_RANGE.0 as u32,
                0,
                (1000 << 16) as isize,
            );
        }
    }

    pub fn enable_button(&self, id: i32, on: bool) {
        self.send(TDM_ENABLE_BUTTON.0 as u32, id as usize, on as isize);
    }

    /// Presses a button as if the user had.
    pub fn click(&self, id: i32) {
        self.send(TDM_CLICK_BUTTON.0 as u32, id as usize, 0);
    }
}

/// A page in the form the dialog reads. Owns every string and array the
/// config points into; boxed, so those pointers stay valid while it lives.
struct Built {
    _strings: Vec<Vec<u16>>,
    _buttons: Vec<TASKDIALOG_BUTTON>,
    _radios: Vec<TASKDIALOG_BUTTON>,
    config: TASKDIALOGCONFIG,
    shield: Vec<i32>,
    bar: Bar,
}

struct Host<'a> {
    flow: &'a mut dyn Flow,
    title: Vec<u16>,
    icon: HICON,
    /// Every page shown so far; the dialog may read a page until it is replaced.
    // Boxed: the dialog holds pointers into a page, which must not move when
    // the vector grows.
    #[allow(clippy::vec_box)]
    pages: Vec<Box<Built>>,
    started: Instant,
    close_after: Option<u32>,
    closing: bool,
    /// This host as the callback gets it.
    this: isize,
}

impl Host<'_> {
    fn build(&self, page: Page) -> Box<Built> {
        let mut strings: Vec<Vec<u16>> = Vec::new();
        let mut keep = |s: &str| -> PCWSTR {
            let w = emberwick_core::wide(s);
            let p = PCWSTR(w.as_ptr());
            strings.push(w);
            p
        };
        let opt = |s: &Option<String>, keep: &mut dyn FnMut(&str) -> PCWSTR| {
            s.as_deref().map_or(PCWSTR::null(), keep)
        };
        let main = keep(&page.main);
        let content = keep(&page.content);
        let expanded = opt(&page.expanded, &mut keep);
        let footer = opt(&page.footer, &mut keep);
        let verification = page
            .verification
            .as_ref()
            .map_or(PCWSTR::null(), |(t, _)| keep(t));
        let buttons: Vec<TASKDIALOG_BUTTON> = page
            .buttons
            .iter()
            .map(|(id, text)| TASKDIALOG_BUTTON {
                nButtonID: *id,
                pszButtonText: keep(text),
            })
            .collect();
        let radios: Vec<TASKDIALOG_BUTTON> = page
            .radios
            .iter()
            .map(|(id, text)| TASKDIALOG_BUTTON {
                nButtonID: *id,
                pszButtonText: keep(text),
            })
            .collect();

        let mut flags = TDF_CALLBACK_TIMER;
        if page.command_links {
            flags |= TDF_USE_COMMAND_LINKS;
        }
        if page.verification.as_ref().is_some_and(|(_, on)| *on) {
            flags |= TDF_VERIFICATION_FLAG_CHECKED;
        }
        if page.bar == Bar::Marquee {
            flags |= TDF_SHOW_MARQUEE_PROGRESS_BAR;
        }
        if page.links {
            flags |= TDF_ENABLE_HYPERLINKS;
        }
        let mut common = TASKDIALOG_COMMON_BUTTON_FLAGS(0);
        if page.cancel {
            common.0 |= 8;
        }
        if page.close {
            common.0 |= 32;
            // Without it a page with only a Close button loses the title bar's
            // close box and icon, and Esc does nothing.
            flags |= TDF_ALLOW_DIALOG_CANCELLATION;
        }
        let main_icon = match page.icon {
            Icon::App if !self.icon.is_invalid() => {
                flags |= TDF_USE_HICON_MAIN;
                TASKDIALOGCONFIG_0 {
                    hMainIcon: self.icon,
                }
            }
            Icon::App => TASKDIALOGCONFIG_0 {
                pszMainIcon: TD_INFORMATION_ICON,
            },
            Icon::Warning => TASKDIALOGCONFIG_0 {
                pszMainIcon: TD_WARNING_ICON,
            },
            Icon::Error => TASKDIALOGCONFIG_0 {
                pszMainIcon: TD_ERROR_ICON,
            },
        };
        let config = TASKDIALOGCONFIG {
            cbSize: size_of::<TASKDIALOGCONFIG>() as u32,
            // SAFETY: own module.
            hInstance: unsafe { GetModuleHandleW(None) }.unwrap_or_default().into(),
            dwFlags: flags,
            dwCommonButtons: common,
            pszWindowTitle: PCWSTR(self.title.as_ptr()),
            Anonymous1: main_icon,
            pszMainInstruction: main,
            pszContent: content,
            cButtons: buttons.len() as u32,
            pButtons: if buttons.is_empty() {
                std::ptr::null()
            } else {
                buttons.as_ptr()
            },
            nDefaultButton: page.default_button,
            cRadioButtons: radios.len() as u32,
            pRadioButtons: if radios.is_empty() {
                std::ptr::null()
            } else {
                radios.as_ptr()
            },
            nDefaultRadioButton: page.default_radio,
            pszVerificationText: verification,
            pszExpandedInformation: expanded,
            Anonymous2: TASKDIALOGCONFIG_1::default(),
            pszFooter: footer,
            pfCallback: Some(callback),
            lpCallbackData: self.this,
            ..Default::default()
        };
        Box::new(Built {
            _strings: strings,
            _buttons: buttons,
            _radios: radios,
            config,
            shield: page.shield,
            bar: page.bar,
        })
    }

    fn navigate(&mut self, dialog: &Dialog, page: Page) {
        let built = self.build(page);
        let config = &built.config as *const TASKDIALOGCONFIG;
        self.pages.push(built);
        dialog.send(TDM_NAVIGATE_PAGE.0 as u32, 0, config as isize);
    }

    fn shown(&mut self, dialog: &Dialog) {
        if let Some(page) = self.pages.last() {
            if page.bar == Bar::Marquee {
                dialog.set_marquee(true);
            }
            for id in &page.shield {
                dialog.send(
                    TDM_SET_BUTTON_ELEVATION_REQUIRED_STATE.0 as u32,
                    *id as usize,
                    1,
                );
            }
        }
    }
}

unsafe extern "system" fn callback(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
    data: isize,
) -> HRESULT {
    // SAFETY: `data` is the Host that `run` keeps alive for the whole dialog; the
    // callback runs on that thread only.
    let host = unsafe { &mut *(data as *mut Host) };
    let dialog = Dialog { hwnd };
    let event = match msg as i32 {
        m if m == TDN_CREATED.0 || m == TDN_NAVIGATED.0 => {
            host.shown(&dialog);
            Event::Shown
        }
        m if m == TDN_BUTTON_CLICKED.0 => {
            if host.closing {
                return S_OK;
            }
            Event::Button(wparam.0 as i32)
        }
        m if m == TDN_RADIO_BUTTON_CLICKED.0 => Event::Radio(wparam.0 as i32),
        m if m == TDN_VERIFICATION_CLICKED.0 => Event::Verification(wparam.0 != 0),
        m if m == TDN_HYPERLINK_CLICKED.0 => {
            // SAFETY: for this notification lparam is the href, a NUL-terminated string
            // valid during the callback.
            match unsafe { PCWSTR(lparam.0 as *const u16).to_string() } {
                Ok(href) => Event::Link(href),
                Err(_) => return S_OK,
            }
        }
        m if m == TDN_TIMER.0 => {
            if let Some(secs) = host.close_after
                && host.started.elapsed().as_secs() >= secs as u64
                && !host.closing
            {
                host.closing = true;
                // Whichever of the two the page has.
                dialog.click(ID_CANCEL);
                dialog.click(ID_CLOSE);
                return S_OK;
            }
            Event::Timer
        }
        _ => return S_OK,
    };
    let is_button = matches!(event, Event::Button(_));
    match host.flow.on(&dialog, event) {
        Reply::Default => S_OK,
        Reply::Stay => S_FALSE,
        Reply::Navigate(page) => {
            host.navigate(&dialog, *page);
            if is_button { S_FALSE } else { S_OK }
        }
    }
}

/// Shows the dialog until a button closes it; returns that button's id.
/// `close_after` presses Cancel after that many seconds (for checking pages).
pub fn run(flow: &mut dyn Flow, title: &str, close_after: Option<u32>) -> i32 {
    // SAFETY: the icon is resource 1 of this exe (res/emberwick-setup.rc).
    let icon = unsafe {
        LoadIconW(
            Some(GetModuleHandleW(None).unwrap_or_default().into()),
            PCWSTR(1 as _),
        )
    }
    .unwrap_or_default();
    let first = flow.first();
    // The callback reaches the host through a raw pointer, so this function uses
    // only that pointer as well: a direct access to a local would let the
    // compiler assume nothing else touches it during the dialog.
    let host = Box::into_raw(Box::new(Host {
        flow,
        title: emberwick_core::wide(title),
        icon,
        pages: Vec::new(),
        started: Instant::now(),
        close_after,
        closing: false,
        this: 0,
    }));
    let mut button = 0i32;
    // SAFETY: `host` is valid until the Box is rebuilt below; the config and
    // everything it points to live in it, and the callback only runs inside
    // TaskDialogIndirect.
    let shown = unsafe {
        (*host).this = host as isize;
        let built = (*host).build(first);
        let config = &built.config as *const TASKDIALOGCONFIG;
        (*host).pages.push(built);
        let shown = TaskDialogIndirect(config, Some(&mut button), None, None);
        drop(Box::from_raw(host));
        shown
    };
    if let Err(e) = shown {
        emberwick_core::error!("Dialog fehlgeschlagen: {e}");
        return ID_CANCEL;
    }
    button
}
