//! Windows' own voices through WinRT `Windows.Media.SpeechSynthesis` (the
//! OneCore voices: Katja, Hedda, Stefan, Zira, David, ...). Nothing to
//! download; the engine runs in our process from System32, ~20 MB while
//! loaded, 10-20 ms per sentence (`spikes/tts-bench/RESULTS.md`).

use std::io::Cursor;

use windows::Media::SpeechSynthesis::{
    SpeechAppendedSilence, SpeechSynthesizer, VoiceGender, VoiceInformation,
};
use windows::Storage::Streams::DataReader;
use windows::core::HSTRING;

use crate::com::keep_mta;
use crate::engine::{Audio, Engine, Gender, Prosody, TtsError, Voice};
use crate::normalize::Lang;

pub const ENGINE: &str = "onecore";

/// Preferred voices when Windows' default voice speaks another language.
const PREFERRED_DE: &[&str] = &["Katja", "Hedda", "Stefan"];
const PREFERRED_EN: &[&str] = &["Zira", "Aria", "Jenny", "David", "Mark"];

struct Installed {
    voice: Voice,
    info: VoiceInformation,
}

pub struct OneCore {
    synth: SpeechSynthesizer,
    installed: Vec<Installed>,
    /// Id of Windows' default voice, if installed.
    system_default: Option<String>,
    current: Option<String>,
    prosody: Option<Prosody>,
}

fn voice_of(info: &VoiceInformation) -> windows::core::Result<Voice> {
    let display = info.DisplayName()?.to_string_lossy();
    let name = display
        .strip_prefix("Microsoft ")
        .unwrap_or(&display)
        .trim()
        .to_string();
    let language = info.Language()?.to_string_lossy();
    let gender = match info.Gender()? {
        VoiceGender::Female => Gender::Female,
        VoiceGender::Male => Gender::Male,
        _ => Gender::Unknown,
    };
    Ok(Voice {
        id: format!("{ENGINE}:{language}:{name}"),
        engine: ENGINE,
        language,
        name,
        gender,
    })
}

fn installed() -> Result<Vec<Installed>, TtsError> {
    let all = SpeechSynthesizer::AllVoices()?;
    let mut out = Vec::new();
    for i in 0..all.Size()? {
        let info = all.GetAt(i)?;
        out.push(Installed {
            voice: voice_of(&info)?,
            info,
        });
    }
    Ok(out)
}

/// The installed voices without loading a synthesizer (the settings page).
pub fn voices() -> Result<Vec<Voice>, TtsError> {
    keep_mta();
    Ok(installed()?.into_iter().map(|i| i.voice).collect())
}

/// Windows' default voice for `lang`, else a preferred one, else any.
fn choose<'a>(voices: &'a [Voice], system_default: Option<&str>, lang: Lang) -> Option<&'a Voice> {
    let speaks = |v: &&Voice| v.lang() == Some(lang);
    if let Some(d) = system_default
        && let Some(v) = voices.iter().filter(speaks).find(|v| v.id == d)
    {
        return Some(v);
    }
    let preferred = match lang {
        Lang::De => PREFERRED_DE,
        Lang::En => PREFERRED_EN,
    };
    preferred
        .iter()
        .find_map(|name| voices.iter().filter(speaks).find(|v| v.name == *name))
        .or_else(|| {
            voices
                .iter()
                .filter(speaks)
                .find(|v| v.language.eq_ignore_ascii_case(lang.locale()))
        })
        .or_else(|| voices.iter().find(speaks))
}

/// The voice used for `lang` when the settings name none.
pub fn default_voice(lang: Lang) -> Result<Option<Voice>, TtsError> {
    let all = voices()?;
    let system = SpeechSynthesizer::DefaultVoice()
        .and_then(|d| voice_of(&d))
        .ok()
        .map(|v| v.id);
    Ok(choose(&all, system.as_deref(), lang).cloned())
}

impl OneCore {
    pub fn new() -> Result<Self, TtsError> {
        keep_mta();
        let synth = SpeechSynthesizer::new()?;
        // Sentence-by-sentence playback adds its own pauses.
        synth
            .Options()?
            .SetAppendedSilence(SpeechAppendedSilence::Min)?;
        let system_default = SpeechSynthesizer::DefaultVoice()
            .and_then(|d| voice_of(&d))
            .ok()
            .map(|v| v.id);
        Ok(Self {
            synth,
            installed: installed()?,
            system_default,
            current: None,
            prosody: None,
        })
    }

    pub fn boxed() -> Result<Box<dyn Engine>, TtsError> {
        Ok(Box::new(Self::new()?))
    }

    /// Text -> WAV bytes (RIFF, the voice's own format).
    fn wav_bytes(&self, text: &str) -> Result<Vec<u8>, TtsError> {
        let stream = self
            .synth
            .SynthesizeTextToStreamAsync(&HSTRING::from(text))?
            .join()?;
        let size =
            u32::try_from(stream.Size()?).map_err(|_| TtsError::Engine("WAV > 4 GB".into()))?;
        let reader = DataReader::CreateDataReader(&stream.GetInputStreamAt(0)?)?;
        reader.LoadAsync(size)?.join()?;
        let mut buf = vec![0u8; size as usize];
        reader.ReadBytes(&mut buf)?;
        Ok(buf)
    }
}

impl Engine for OneCore {
    fn voices(&self) -> Vec<Voice> {
        self.installed.iter().map(|i| i.voice.clone()).collect()
    }

    fn default_voice(&self, lang: Lang) -> Option<Voice> {
        choose(&self.voices(), self.system_default.as_deref(), lang).cloned()
    }

    fn synthesize(
        &mut self,
        text: &str,
        voice_id: &str,
        prosody: Prosody,
    ) -> Result<Audio, TtsError> {
        if self.current.as_deref() != Some(voice_id) {
            let i = self
                .installed
                .iter()
                .find(|i| i.voice.id == voice_id)
                .ok_or_else(|| TtsError::NoVoice(voice_id.to_string()))?;
            self.synth.SetVoice(&i.info)?;
            self.current = Some(voice_id.to_string());
        }
        let prosody = prosody.clamped();
        if self.prosody != Some(prosody) {
            let options = self.synth.Options()?;
            options.SetSpeakingRate(prosody.rate as f64)?;
            options.SetAudioVolume(prosody.volume as f64)?;
            self.prosody = Some(prosody);
        }
        decode_wav(&self.wav_bytes(text)?)
    }
}

/// Any PCM WAV as mono 16-bit.
pub fn decode_wav(bytes: &[u8]) -> Result<Audio, TtsError> {
    let bad = |e: hound::Error| TtsError::Engine(format!("WAV: {e}"));
    let mut r = hound::WavReader::new(Cursor::new(bytes)).map_err(bad)?;
    let spec = r.spec();
    let ch = spec.channels.max(1) as usize;
    let raw: Vec<i16> = match (spec.sample_format, spec.bits_per_sample) {
        (hound::SampleFormat::Int, 16) => {
            r.samples::<i16>().collect::<Result<_, _>>().map_err(bad)?
        }
        (hound::SampleFormat::Int, b @ 17..=32) => r
            .samples::<i32>()
            .map(|s| s.map(|v| (v >> (b - 16)) as i16))
            .collect::<Result<_, _>>()
            .map_err(bad)?,
        (hound::SampleFormat::Float, 32) => r
            .samples::<f32>()
            .map(|s| s.map(|v| (v.clamp(-1.0, 1.0) * 32767.0) as i16))
            .collect::<Result<_, _>>()
            .map_err(bad)?,
        (f, b) => return Err(TtsError::Engine(format!("WAV {f:?}/{b} bit"))),
    };
    let samples = if ch == 1 {
        raw
    } else {
        raw.chunks(ch)
            .map(|c| (c.iter().map(|&s| s as i32).sum::<i32>() / ch as i32) as i16)
            .collect()
    };
    Ok(Audio {
        samples,
        rate: spec.sample_rate,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::fake::voice;

    #[test]
    fn choice_follows_windows_then_the_preferred_voices() {
        let all = vec![
            voice("de-DE", "Hedda"),
            voice("de-DE", "Katja"),
            voice("de-AT", "Michael"),
            voice("en-GB", "Hazel"),
            voice("en-US", "David"),
        ];
        let pick = |d: Option<&str>, l| choose(&all, d, l).map(|v| v.name.as_str());
        assert_eq!(pick(None, Lang::De), Some("Katja"));
        assert_eq!(pick(Some("fake:de-DE:Hedda"), Lang::De), Some("Hedda"));
        assert_eq!(pick(Some("fake:de-DE:Hedda"), Lang::En), Some("David"));
        let only_other = vec![voice("de-AT", "Michael"), voice("en-GB", "Hazel")];
        assert_eq!(
            choose(&only_other, None, Lang::De).map(|v| v.name.as_str()),
            Some("Michael")
        );
        assert_eq!(
            choose(&only_other, None, Lang::En).map(|v| v.name.as_str()),
            Some("Hazel")
        );
        assert_eq!(choose(&[], None, Lang::En), None);
    }

    /// Needs a German OneCore voice; CI runners have none, so the test skips there.
    fn german_voice() -> Option<OneCore> {
        use emberwick_core::test_assets;
        let engine = OneCore::new().ok();
        let has = engine
            .as_ref()
            .is_some_and(|e| e.default_voice(Lang::De).is_some());
        test_assets::present(test_assets::ONECORE_DE, "deutsche Windows-Stimme", has)
            .then_some(engine)
            .flatten()
    }

    #[test]
    fn synthesizes_to_memory() {
        let Some(mut engine) = german_voice() else {
            return;
        };
        let voice = engine.default_voice(Lang::De).unwrap();
        assert!(voice.id.starts_with("onecore:de-"), "{}", voice.id);
        let slow = engine
            .synthesize("Das ist ein Test.", &voice.id, Prosody::default())
            .unwrap();
        assert!(slow.rate >= 8000, "{}", slow.rate);
        assert!(slow.duration_ms() > 300, "{} ms", slow.duration_ms());
        assert!(slow.samples.iter().any(|&s| s.abs() > 1000), "audible");
        let fast = engine
            .synthesize(
                "Das ist ein Test.",
                &voice.id,
                Prosody {
                    rate: 2.0,
                    volume: 1.0,
                },
            )
            .unwrap();
        assert!(
            fast.duration_ms() < slow.duration_ms() * 3 / 4,
            "rate applies: {} vs {} ms",
            fast.duration_ms(),
            slow.duration_ms()
        );
        assert!(matches!(
            engine.synthesize("x", "onecore:xx-XX:Niemand", Prosody::default()),
            Err(TtsError::NoVoice(_))
        ));
    }
}
