//! Windows' own voices through WinRT `Windows.Media.SpeechSynthesis`
//! (OneCore voices: Hedda, Katja, Stefan, David, Zira, ...). No download,
//! no model in our process; the engine runs in-process from System32.
//! The Narrator "natural" voices are not offered here (see RESULTS.md).

use anyhow::{Context, Result, anyhow};
use windows::Media::SpeechSynthesis::{SpeechAppendedSilence, SpeechSynthesizer, VoiceInformation};
use windows::Storage::Streams::DataReader;
use windows::core::HSTRING;

pub struct WinVoice {
    synth: SpeechSynthesizer,
    pub name: String,
    pub language: String,
}

pub fn voices() -> Result<Vec<(String, String, String)>> {
    let all = SpeechSynthesizer::AllVoices()?;
    let mut v = Vec::new();
    for i in 0..all.Size()? {
        let x: VoiceInformation = all.GetAt(i)?;
        v.push((x.DisplayName()?.to_string_lossy(), x.Language()?.to_string_lossy(), x.Id()?.to_string_lossy()));
    }
    Ok(v)
}

impl WinVoice {
    /// `name`: part of the display name ("Katja").
    pub fn new(name: &str) -> Result<Self> {
        let synth = SpeechSynthesizer::new()?;
        let all = SpeechSynthesizer::AllVoices()?;
        let mut found = None;
        for i in 0..all.Size()? {
            let v = all.GetAt(i)?;
            if v.DisplayName()?.to_string_lossy().contains(name) {
                found = Some(v);
                break;
            }
        }
        let v = found.ok_or_else(|| anyhow!("voice {name} not installed"))?;
        synth.SetVoice(&v)?;
        // Sentence-by-sentence playback adds its own pauses.
        synth.Options()?.SetAppendedSilence(SpeechAppendedSilence::Min)?;
        Ok(Self { name: v.DisplayName()?.to_string_lossy(), language: v.Language()?.to_string_lossy(), synth })
    }

    /// Text -> WAV bytes (RIFF, the voice's native format).
    fn wav_bytes(&self, text: &str) -> Result<Vec<u8>> {
        let stream = self.synth.SynthesizeTextToStreamAsync(&HSTRING::from(text))?.join()?;
        let size = stream.Size()? as u32;
        let reader = DataReader::CreateDataReader(&stream.GetInputStreamAt(0)?)?;
        reader.LoadAsync(size)?.join()?;
        let mut buf = vec![0u8; size as usize];
        reader.ReadBytes(&mut buf)?;
        Ok(buf)
    }

    /// Text -> (samples, sample rate).
    pub fn synth(&self, text: &str) -> Result<(Vec<f32>, u32)> {
        let bytes = self.wav_bytes(text)?;
        crate::audio::read_wav(std::io::Cursor::new(bytes)).context("parsing WinRT WAV")
    }
}
