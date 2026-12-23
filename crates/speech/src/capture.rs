//! Microphone capture with WASAPI (shared mode, event-driven) on its own
//! thread, delivering 16 kHz mono f32.
//!
//! The capture thread never waits for anything but the device: recognition
//! runs elsewhere, so a slow decode can never make us drop audio. The real
//! audio engine runs in `audiodg.exe`; this side costs a few MB.

use std::ptr;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::JoinHandle;
use std::time::Duration;

use windows::Win32::Devices::FunctionDiscovery::PKEY_Device_FriendlyName;
use windows::Win32::Foundation::{CloseHandle, E_ACCESSDENIED, HANDLE};
use windows::Win32::Media::Audio::{
    AUDCLNT_BUFFERFLAGS_SILENT, AUDCLNT_E_DEVICE_IN_USE, AUDCLNT_E_DEVICE_INVALIDATED,
    AUDCLNT_E_SERVICE_NOT_RUNNING, AUDCLNT_E_UNSUPPORTED_FORMAT, AUDCLNT_SHAREMODE_SHARED,
    AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM, AUDCLNT_STREAMFLAGS_EVENTCALLBACK,
    AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY, AUDCLNT_STREAMOPTIONS_NONE, AUDCLNT_STREAMOPTIONS_RAW,
    AudioCategory_Other, AudioCategory_Speech, AudioClientProperties, ERole, IAudioCaptureClient,
    IAudioClient, IAudioClient2, IMMDevice, IMMDeviceEnumerator, MMDeviceEnumerator,
    WAVE_FORMAT_PCM, WAVEFORMATEX, WAVEFORMATEXTENSIBLE, eCapture, eCommunications, eConsole,
};
use windows::Win32::Media::KernelStreaming::{KSDATAFORMAT_SUBTYPE_PCM, WAVE_FORMAT_EXTENSIBLE};
use windows::Win32::Media::Multimedia::{KSDATAFORMAT_SUBTYPE_IEEE_FLOAT, WAVE_FORMAT_IEEE_FLOAT};
use windows::Win32::System::Com::{
    CLSCTX_ALL, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx, CoTaskMemFree,
    CoUninitialize, STGM_READ,
};
use windows::Win32::System::Threading::{
    AvRevertMmThreadCharacteristics, AvSetMmThreadCharacteristicsW, CreateEventW,
    WaitForSingleObject,
};
use windows::core::{HRESULT, Interface, w};

use crate::engine::SAMPLE_RATE;
use crate::error::{SpeechError, SpeechWarning};
use crate::resample::{Resampler, SampleFormat, downmix_to_mono};

/// Which default device to record from (Windows keeps one per role).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum DeviceRole {
    /// "Standardgerät" in the sound settings.
    #[default]
    Default,
    /// "Standardkommunikationsgerät", usually the headset.
    Communications,
}

/// How much of Windows' signal processing the stream gets. Opening the
/// stream (`IAudioClient::Initialize`) builds the effect chain in audiodg,
/// and nothing is recorded until it is done, so this trades start-up delay
/// against clean-up. Measured on the Snapdragon X Elite laptop's built-in
/// microphone array:
///
/// | | open → first audio | delivered format |
/// |---|---|---|
/// | `Raw` | 100–135 ms | 48 kHz stereo |
/// | `Default` | 140–150 ms | 48 kHz stereo |
/// | `Speech` | 360–390 ms | 16 kHz mono |
/// | (communications) | 430–580 ms | |
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum MicProcessing {
    /// No effects at all (`AUDCLNT_STREAMOPTIONS_RAW`); falls back to
    /// `Default` on devices without raw support.
    Raw,
    /// What every app gets: the device's default effects, e.g. beamforming
    /// of a microphone array.
    #[default]
    Default,
    /// `AudioCategory_Speech`: on Copilot+ PCs this adds Voice Clarity
    /// (noise suppression, levelling), tuned for speech recognition.
    Speech,
}

#[derive(Debug, Clone, Copy)]
pub struct CaptureConfig {
    pub role: DeviceRole,
    pub processing: MicProcessing,
    /// Registers the capture thread with MMCSS ("Audio"), so it keeps its
    /// 10 ms rhythm while the decoder saturates the cores.
    pub mmcss: bool,
}

impl Default for CaptureConfig {
    fn default() -> Self {
        Self {
            role: DeviceRole::Default,
            processing: MicProcessing::Default,
            mmcss: true,
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum CaptureMsg {
    /// The device is open and recording; sent again after a device switch.
    Opened {
        device: String,
    },
    /// 16 kHz mono f32, typically 10 ms per message.
    Audio(Vec<f32>),
    Warning(SpeechWarning),
    /// Fatal; nothing follows.
    Error(SpeechError),
    /// After [`MicCapture::stop`]: everything recorded until then was sent.
    Ended,
}

/// A running capture thread. Dropping it stops the thread and waits for it.
pub struct MicCapture {
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl MicCapture {
    /// Starts recording right away. Results, including open errors, arrive
    /// through `sink` on the capture thread.
    pub fn start(
        cfg: CaptureConfig,
        sink: impl FnMut(CaptureMsg) + Send + 'static,
    ) -> Result<Self, SpeechError> {
        Self::start_with_flag(cfg, Arc::new(AtomicBool::new(false)), sink)
    }

    /// Like [`MicCapture::start`], stopped by setting `stop`, so the owner of
    /// the flag can end recording without going through this handle.
    pub(crate) fn start_with_flag(
        cfg: CaptureConfig,
        stop: Arc<AtomicBool>,
        mut sink: impl FnMut(CaptureMsg) + Send + 'static,
    ) -> Result<Self, SpeechError> {
        let flag = stop.clone();
        let thread = std::thread::Builder::new()
            .name("pilotlight-capture".into())
            .spawn(move || run(cfg, &flag, &mut sink))
            .map_err(|e| SpeechError::Audio(e.to_string()))?;
        Ok(Self {
            stop,
            thread: Some(thread),
        })
    }

    /// Ends recording; the thread drains the device buffer, sends the rest
    /// and then [`CaptureMsg::Ended`].
    pub fn stop(&self) {
        self.stop.store(true, Ordering::Release);
    }
}

impl Drop for MicCapture {
    fn drop(&mut self) {
        self.stop();
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

/// Retries after the device vanished, e.g. a USB headset was unplugged and
/// Windows falls back to the built-in microphone.
const REOPEN_ATTEMPTS: u32 = 3;
const REOPEN_DELAY: Duration = Duration::from_millis(300);
/// Only exact zeros for this long means a muted or blocked microphone.
const SILENCE_WARNING_SAMPLES: usize = 2 * SAMPLE_RATE;

fn run(cfg: CaptureConfig, stop: &AtomicBool, sink: &mut dyn FnMut(CaptureMsg)) {
    let _com = match ComGuard::init() {
        Ok(g) => g,
        Err(e) => return sink(CaptureMsg::Error(map_err(&e))),
    };
    let _mmcss = cfg.mmcss.then(MmcssGuard::register).flatten();
    let mut silence = SilenceCheck::default();
    // Counts device losses, not open attempts: a device that keeps vanishing
    // right after opening must not loop forever.
    let mut lost = 0;
    let mut first = true;
    loop {
        let mut stream = match Stream::open(&cfg) {
            Ok(s) => s,
            Err(_) if !first && lost <= REOPEN_ATTEMPTS => {
                lost += 1;
                std::thread::sleep(REOPEN_DELAY);
                continue;
            }
            Err(e) => {
                let e = if first {
                    e
                } else {
                    SpeechError::MicrophoneDisconnected
                };
                return sink(CaptureMsg::Error(e));
            }
        };
        if first {
            sink(CaptureMsg::Opened {
                device: stream.device.clone(),
            });
            first = false;
        } else {
            sink(CaptureMsg::Warning(SpeechWarning::DeviceSwitched(
                stream.device.clone(),
            )));
        }
        match stream.pump(stop, &mut silence, sink) {
            Ok(()) => return sink(CaptureMsg::Ended),
            Err(e) if e.code() == AUDCLNT_E_DEVICE_INVALIDATED && lost < REOPEN_ATTEMPTS => {
                lost += 1;
                drop(stream);
                std::thread::sleep(REOPEN_DELAY);
            }
            Err(e) => return sink(CaptureMsg::Error(map_err(&e))),
        }
    }
}

/// HRESULT_FROM_WIN32(ERROR_NOT_FOUND): no endpoint for the role.
const E_NOT_FOUND: HRESULT = HRESULT(0x8007_0490_u32 as i32);

fn map_err(e: &windows::core::Error) -> SpeechError {
    let code = e.code();
    if code == E_NOT_FOUND {
        SpeechError::NoMicrophone
    } else if code == E_ACCESSDENIED {
        SpeechError::MicrophoneAccessDenied
    } else if code == AUDCLNT_E_DEVICE_IN_USE {
        SpeechError::MicrophoneInUse
    } else if code == AUDCLNT_E_DEVICE_INVALIDATED {
        SpeechError::MicrophoneDisconnected
    } else if code == AUDCLNT_E_UNSUPPORTED_FORMAT {
        SpeechError::UnsupportedFormat(format!("{code}"))
    } else if code == AUDCLNT_E_SERVICE_NOT_RUNNING {
        SpeechError::Audio(
            pilotlight_core::tr!(
                "der Windows-Audiodienst läuft nicht",
                "the Windows audio service isn't running"
            )
            .into(),
        )
    } else {
        SpeechError::Audio(format!("{:#010x}: {}", code.0, e.message().trim()))
    }
}

struct ComGuard;

impl ComGuard {
    fn init() -> windows::core::Result<Self> {
        // SAFETY: called once at the start of our own thread.
        unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) }.ok()?;
        Ok(Self)
    }
}

impl Drop for ComGuard {
    fn drop(&mut self) {
        // SAFETY: balances the successful CoInitializeEx; all COM objects of
        // this thread are dropped before (declared after the guard).
        unsafe { CoUninitialize() };
    }
}

struct MmcssGuard(HANDLE);

impl MmcssGuard {
    fn register() -> Option<Self> {
        let mut index = 0u32;
        // SAFETY: plain Win32 call; failure only means normal priority.
        unsafe { AvSetMmThreadCharacteristicsW(w!("Audio"), &mut index) }
            .ok()
            .map(Self)
    }
}

impl Drop for MmcssGuard {
    fn drop(&mut self) {
        // SAFETY: handle from AvSetMmThreadCharacteristicsW on this thread.
        let _ = unsafe { AvRevertMmThreadCharacteristics(self.0) };
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct DeviceFormat {
    sample: SampleFormat,
    channels: usize,
    block_align: usize,
    rate: u32,
}

/// Reads a (possibly extensible) WAVEFORMATEX. `None` for anything we
/// cannot convert ourselves.
///
/// # Safety
/// `fmt` must point to a valid WAVEFORMATEX whose `cbSize` extra bytes are
/// readable.
unsafe fn parse_format(fmt: *const WAVEFORMATEX) -> Option<DeviceFormat> {
    // SAFETY: caller guarantees validity; the struct is packed, so read it
    // unaligned and only copy fields out.
    let base = unsafe { ptr::read_unaligned(fmt) };
    let tag = base.wFormatTag as u32;
    let bits = base.wBitsPerSample;
    let float = if tag == WAVE_FORMAT_EXTENSIBLE && base.cbSize >= 22 {
        // SAFETY: cbSize says the extensible tail is present.
        let ext = unsafe { ptr::read_unaligned(fmt as *const WAVEFORMATEXTENSIBLE) };
        let sub = ext.SubFormat;
        if sub == KSDATAFORMAT_SUBTYPE_IEEE_FLOAT {
            true
        } else if sub == KSDATAFORMAT_SUBTYPE_PCM {
            false
        } else {
            return None;
        }
    } else if tag == WAVE_FORMAT_IEEE_FLOAT {
        true
    } else if tag == WAVE_FORMAT_PCM {
        false
    } else {
        return None;
    };
    let sample = match (float, bits) {
        (true, 32) => SampleFormat::F32,
        (true, 64) => SampleFormat::F64,
        (false, 8) => SampleFormat::U8,
        (false, 16) => SampleFormat::I16,
        (false, 24) => SampleFormat::I24,
        (false, 32) => SampleFormat::I32,
        _ => return None,
    };
    let channels = base.nChannels as usize;
    let block_align = base.nBlockAlign as usize;
    if channels == 0 || block_align < channels * sample.bytes() || base.nSamplesPerSec == 0 {
        return None;
    }
    Some(DeviceFormat {
        sample,
        channels,
        block_align,
        rate: base.nSamplesPerSec,
    })
}

/// Plain float format at the device's rate and channel count, for devices
/// whose mix format we cannot read; Windows converts for us then.
fn float_format(channels: u16, rate: u32) -> WAVEFORMATEX {
    let block = channels * 4;
    WAVEFORMATEX {
        wFormatTag: WAVE_FORMAT_IEEE_FLOAT as u16,
        nChannels: channels,
        nSamplesPerSec: rate,
        nAvgBytesPerSec: rate * block as u32,
        nBlockAlign: block,
        wBitsPerSample: 32,
        cbSize: 0,
    }
}

fn friendly_name(device: &IMMDevice) -> Option<String> {
    // SAFETY: COM calls on a live device; the PROPVARIANT frees itself.
    unsafe {
        let store = device.OpenPropertyStore(STGM_READ).ok()?;
        let value = store.GetValue(&PKEY_Device_FriendlyName).ok()?;
        let name = value.to_string();
        (!name.is_empty()).then_some(name)
    }
}

struct Stream {
    client: IAudioClient,
    capture: IAudioCaptureClient,
    event: HANDLE,
    format: DeviceFormat,
    resampler: Resampler,
    device: String,
    mono: Vec<f32>,
}

impl Stream {
    fn open(cfg: &CaptureConfig) -> Result<Self, SpeechError> {
        // SAFETY: COM is initialised on this thread; every pointer passed
        // below outlives the call that uses it.
        unsafe {
            let enumerator: IMMDeviceEnumerator =
                CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL).map_err(|e| map_err(&e))?;
            let role: ERole = match cfg.role {
                DeviceRole::Default => eConsole,
                DeviceRole::Communications => eCommunications,
            };
            let device = enumerator
                .GetDefaultAudioEndpoint(eCapture, role)
                .map_err(|e| map_err(&e))?;
            let name = friendly_name(&device).unwrap_or_else(|| "Mikrofon".into());
            let client: IAudioClient =
                device.Activate(CLSCTX_ALL, None).map_err(|e| map_err(&e))?;

            let (category, options) = match cfg.processing {
                MicProcessing::Raw => (AudioCategory_Other, AUDCLNT_STREAMOPTIONS_RAW),
                MicProcessing::Default => (AudioCategory_Other, AUDCLNT_STREAMOPTIONS_NONE),
                MicProcessing::Speech => (AudioCategory_Speech, AUDCLNT_STREAMOPTIONS_NONE),
            };
            if cfg.processing != MicProcessing::Default
                && let Ok(client2) = client.cast::<IAudioClient2>()
            {
                let props = AudioClientProperties {
                    cbSize: size_of::<AudioClientProperties>() as u32,
                    bIsOffload: false.into(),
                    eCategory: category,
                    Options: options,
                };
                // Best effort: devices without raw support reject it and
                // record with their default processing.
                let _ = client2.SetClientProperties(&props);
            }

            let mix = client.GetMixFormat().map_err(|e| map_err(&e))?;
            let parsed = parse_format(mix);
            let base = ptr::read_unaligned(mix);
            let fallback = float_format(
                base.nChannels.max(1),
                base.nSamplesPerSec.max(SAMPLE_RATE as u32),
            );
            let (format, init_fmt, extra_flags) = match parsed {
                Some(f) => (f, mix as *const WAVEFORMATEX, 0),
                None => {
                    let f = parse_format(&fallback)
                        .ok_or_else(|| SpeechError::UnsupportedFormat("Mischformat".into()))?;
                    (
                        f,
                        &fallback as *const WAVEFORMATEX,
                        AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM
                            | AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY,
                    )
                }
            };
            // 200 ms of device buffer: generous slack in case this thread is
            // starved for a moment; latency is set by the event, not by this.
            let init = client.Initialize(
                AUDCLNT_SHAREMODE_SHARED,
                AUDCLNT_STREAMFLAGS_EVENTCALLBACK | extra_flags,
                2_000_000,
                0,
                init_fmt,
                None,
            );
            CoTaskMemFree(Some(mix as *const _));
            init.map_err(|e| map_err(&e))?;

            let resampler = Resampler::new(format.rate, SAMPLE_RATE as u32)
                .map_err(|r| SpeechError::UnsupportedFormat(format!("Abtastrate {r}")))?;
            let event = CreateEventW(None, false, false, None).map_err(|e| map_err(&e))?;
            let stream = (|| {
                client.SetEventHandle(event)?;
                let capture: IAudioCaptureClient = client.GetService()?;
                client.Start()?;
                Ok::<_, windows::core::Error>(capture)
            })();
            match stream {
                Ok(capture) => Ok(Self {
                    client,
                    capture,
                    event,
                    format,
                    resampler,
                    device: name,
                    mono: Vec::with_capacity(4096),
                }),
                Err(e) => {
                    let _ = CloseHandle(event);
                    Err(map_err(&e))
                }
            }
        }
    }

    /// Records until `stop` is set, then drains what is left.
    fn pump(
        &mut self,
        stop: &AtomicBool,
        silence: &mut SilenceCheck,
        sink: &mut dyn FnMut(CaptureMsg),
    ) -> windows::core::Result<()> {
        let mut out = Vec::with_capacity(1024);
        loop {
            let stopping = stop.load(Ordering::Acquire);
            if stopping {
                // SAFETY: started stream; data captured so far stays readable.
                unsafe { self.client.Stop()? };
            }
            self.drain(&mut out)?;
            if stopping {
                self.resampler.flush(&mut out);
            }
            if !out.is_empty() {
                if silence.feed(&out) {
                    sink(CaptureMsg::Warning(SpeechWarning::MicrophoneSilent));
                }
                sink(CaptureMsg::Audio(std::mem::replace(
                    &mut out,
                    Vec::with_capacity(1024),
                )));
            }
            if stopping {
                return Ok(());
            }
            // The timeout only bounds how late we notice `stop`; the event
            // fires every device period (~10 ms) while recording.
            // SAFETY: valid event handle owned by this stream.
            let _ = unsafe { WaitForSingleObject(self.event, 50) };
        }
    }

    fn drain(&mut self, out: &mut Vec<f32>) -> windows::core::Result<()> {
        loop {
            // SAFETY: the buffer returned by GetBuffer is only read before
            // the matching ReleaseBuffer.
            unsafe {
                if self.capture.GetNextPacketSize()? == 0 {
                    return Ok(());
                }
                let mut data: *mut u8 = ptr::null_mut();
                let mut frames = 0u32;
                let mut flags = 0u32;
                self.capture
                    .GetBuffer(&mut data, &mut frames, &mut flags, None, None)?;
                self.mono.clear();
                if flags & AUDCLNT_BUFFERFLAGS_SILENT.0 as u32 != 0 || data.is_null() {
                    self.mono.resize(frames as usize, 0.0);
                } else {
                    let bytes =
                        std::slice::from_raw_parts(data, frames as usize * self.format.block_align);
                    downmix_to_mono(
                        self.format.sample,
                        self.format.channels,
                        self.format.block_align,
                        bytes,
                        &mut self.mono,
                    );
                }
                self.capture.ReleaseBuffer(frames)?;
            }
            self.resampler.process(&self.mono, out);
        }
    }
}

impl Drop for Stream {
    fn drop(&mut self) {
        // SAFETY: handles owned by this stream.
        unsafe {
            let _ = self.client.Stop();
            let _ = CloseHandle(self.event);
        }
    }
}

/// Detects a microphone that delivers nothing but digital zeros.
#[derive(Debug, Default)]
struct SilenceCheck {
    zeros: usize,
    done: bool,
}

impl SilenceCheck {
    /// True exactly once, when the warning should be shown.
    fn feed(&mut self, chunk: &[f32]) -> bool {
        if self.done {
            return false;
        }
        if chunk.iter().any(|&x| x != 0.0) {
            self.done = true;
            return false;
        }
        self.zeros += chunk.len();
        if self.zeros >= SILENCE_WARNING_SAMPLES {
            self.done = true;
            return true;
        }
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::Media::Audio::WAVEFORMATEXTENSIBLE_0;

    #[test]
    fn parses_float_and_extensible_formats() {
        let f = float_format(2, 48_000);
        // SAFETY: a valid plain WAVEFORMATEX.
        let parsed = unsafe { parse_format(&f) }.unwrap();
        assert_eq!(
            parsed,
            DeviceFormat {
                sample: SampleFormat::F32,
                channels: 2,
                block_align: 8,
                rate: 48_000
            }
        );

        let ext = WAVEFORMATEXTENSIBLE {
            Format: WAVEFORMATEX {
                wFormatTag: WAVE_FORMAT_EXTENSIBLE as u16,
                nChannels: 1,
                nSamplesPerSec: 44_100,
                nAvgBytesPerSec: 44_100 * 4,
                nBlockAlign: 4,
                wBitsPerSample: 32,
                cbSize: 22,
            },
            Samples: WAVEFORMATEXTENSIBLE_0 {
                wValidBitsPerSample: 24,
            },
            dwChannelMask: 0,
            SubFormat: KSDATAFORMAT_SUBTYPE_PCM,
        };
        // SAFETY: the extensible struct starts with WAVEFORMATEX.
        let parsed = unsafe { parse_format(&ext as *const _ as *const WAVEFORMATEX) }.unwrap();
        assert_eq!(parsed.sample, SampleFormat::I32);
        assert_eq!(parsed.rate, 44_100);

        let mut bad = f;
        bad.wFormatTag = 0x55; // MP3
        // SAFETY: valid struct.
        assert!(unsafe { parse_format(&bad) }.is_none());
    }

    #[test]
    fn silence_warning_fires_once_after_two_seconds_of_zeros() {
        let mut s = SilenceCheck::default();
        let zeros = vec![0.0; 160];
        let fired: usize = (0..300).map(|_| s.feed(&zeros) as usize).sum();
        assert_eq!(fired, 1);
        let mut s = SilenceCheck::default();
        assert!(!s.feed(&[0.0, 0.01]));
        assert!((0..300).all(|_| !s.feed(&zeros)));
    }

    #[test]
    fn error_codes_map_to_german_messages() {
        assert_eq!(map_err(&E_NOT_FOUND.into()), SpeechError::NoMicrophone);
        assert_eq!(
            map_err(&E_ACCESSDENIED.into()),
            SpeechError::MicrophoneAccessDenied
        );
        assert_eq!(
            map_err(&AUDCLNT_E_DEVICE_IN_USE.into()),
            SpeechError::MicrophoneInUse
        );
        assert!(
            SpeechError::MicrophoneInUse
                .to_string()
                .contains("anderen App")
        );
    }
}
