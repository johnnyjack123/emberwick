//! espeak-ng phonemisation (IPA), loaded at run time from the
//! `espeakng-loader` wheel's DLL. Only for measuring: espeak-ng is
//! GPL-3.0-or-later, linking it would make the app GPL (see RESULTS.md).
//!
//! The DLL is espeak-ng 1.52.0 without `espeak_TextToPhonemesWithTerminator`,
//! so clause punctuation is restored the way `phonemizer` does it: split at
//! punctuation, phonemise each chunk, put the mark back. That is what Piper's
//! phoneme maps expect ("." "," "?" "!" ":" ";" as their own symbols).

use std::ffi::{CStr, CString, c_char, c_int, c_void};
use std::path::{Path, PathBuf};
use std::time::Instant;

use anyhow::{Context, Result, bail};
use libloading::{Library, Symbol};

const AUDIO_OUTPUT_SYNCHRONOUS: c_int = 2;
const ESPEAK_CHARS_UTF8: c_int = 1;
const ESPEAK_PHONEMES_IPA: c_int = 0x02;
const INITIALIZE_DONT_EXIT: c_int = 0x8000;

type InitFn = unsafe extern "C" fn(c_int, c_int, *const c_char, c_int) -> c_int;
type SetVoiceFn = unsafe extern "C" fn(*const c_char) -> c_int;
type ToPhonemesFn = unsafe extern "C" fn(*mut *const c_void, c_int, c_int) -> *const c_char;

pub struct Espeak {
    lib: Library,
    voice: String,
    pub init_ms: f64,
}

pub fn default_dir() -> PathBuf {
    crate::models_dir().join("espeak").join("espeakng_loader")
}

impl Espeak {
    pub fn load(dir: &Path) -> Result<Self> {
        let t = Instant::now();
        // SAFETY: plain C library; only called from this thread.
        let lib = unsafe { Library::new(dir.join("espeak-ng.dll")) }.with_context(|| format!("loading espeak-ng.dll from {}", dir.display()))?;
        let data = CString::new(dir.to_string_lossy().as_bytes())?;
        let rate = unsafe {
            let init: Symbol<InitFn> = lib.get(b"espeak_Initialize\0")?;
            init(AUDIO_OUTPUT_SYNCHRONOUS, 0, data.as_ptr(), INITIALIZE_DONT_EXIT)
        };
        if rate <= 0 {
            bail!("espeak_Initialize failed ({rate})");
        }
        Ok(Self { lib, voice: String::new(), init_ms: t.elapsed().as_secs_f64() * 1e3 })
    }

    fn set_voice(&mut self, voice: &str) -> Result<()> {
        if self.voice == voice {
            return Ok(());
        }
        let v = CString::new(voice)?;
        let rc = unsafe {
            let f: Symbol<SetVoiceFn> = self.lib.get(b"espeak_SetVoiceByName\0")?;
            f(v.as_ptr())
        };
        if rc != 0 {
            bail!("espeak_SetVoiceByName({voice}) = {rc}");
        }
        self.voice = voice.to_string();
        Ok(())
    }

    /// One chunk without clause punctuation -> IPA.
    fn chunk(&mut self, text: &str) -> Result<String> {
        let c = CString::new(text)?;
        let mut ptr = c.as_ptr() as *const c_void;
        let mut out = String::new();
        unsafe {
            let f: Symbol<ToPhonemesFn> = self.lib.get(b"espeak_TextToPhonemes\0")?;
            while !ptr.is_null() {
                let p = f(&mut ptr, ESPEAK_CHARS_UTF8, ESPEAK_PHONEMES_IPA);
                if p.is_null() {
                    break;
                }
                let s = CStr::from_ptr(p).to_string_lossy();
                if !out.is_empty() && !s.trim().is_empty() {
                    out.push(' ');
                }
                out.push_str(s.trim());
            }
        }
        Ok(out)
    }

    /// Text -> IPA with clause punctuation kept, as Piper's training data had
    /// it. This espeak build phonemises the whole text in one call and drops
    /// the marks, so the text is split at clause punctuation first (like
    /// `phonemizer` does), but not inside "z. B.", "3. Oktober" or "21,5".
    pub fn phonemize(&mut self, text: &str, voice: &str) -> Result<String> {
        self.set_voice(voice)?;
        let chars: Vec<char> = text.chars().collect();
        let mut out = String::new();
        let mut chunk = String::new();
        let flush = |chunk: &mut String, out: &mut String, this: &mut Self| -> Result<()> {
            if !chunk.trim().is_empty() {
                let ph = this.chunk(chunk.trim())?;
                if !out.is_empty() && !out.ends_with(' ') {
                    out.push(' ');
                }
                out.push_str(&ph);
            }
            chunk.clear();
            Ok(())
        };
        for i in 0..chars.len() {
            let ch = chars[i];
            let at_break = chars.get(i + 1).is_none_or(|n| n.is_whitespace());
            let clause = match ch {
                '.' => at_break && (i + 1 == chars.len() || crate::segment::period_ends_sentence(&chars, i)),
                ',' | ';' | ':' | '!' | '?' => at_break,
                _ => false,
            };
            chunk.push(ch);
            if clause {
                chunk.pop();
                flush(&mut chunk, &mut out, self)?;
                out.push(ch);
            }
        }
        flush(&mut chunk, &mut out, self)?;
        Ok(out.trim().to_string())
    }
}
