# pilotlight-speech – lokale Spracherkennung für die Pille

Mikrofon (WASAPI) → Silero VAD → Spracherkennung (Parakeet, optional Whisper), zusammengehalten von
`Dictation`. Läuft im kurzlebigen Assistenz-Prozess; Modelle werden beim Start des Diktats geladen und
an seinem Ende wieder freigegeben. Hintergrund und Messungen: `spikes/stt-bench/RESULTS.md`.

## Benutzung (Pille)

```rust
use pilotlight_speech::*;

let models = ModelPaths::new(models_dir);
let mut cfg = DictationConfig::new(
    EngineChoice::recommended(EngineKind::from_id(&settings.engine)?, &models), // "parakeet" | "whisper"
    models.silero_vad(),
    OrtRuntime::Shared(env), // oder OrtRuntime::Dll(pfad_zur_onnxruntime_dll)
);
cfg.notify = Some(Arc::new(move || post_message(hwnd)));  // UI-Thread wecken
// Push-to-Talk: cfg.settings.mode = Mode::PushToTalk;
let (dictation, events) = Dictation::start(cfg)?;  // Mikrofon läuft sofort, Modell lädt parallel
// Ring: dictation.level() bei jedem Frame (lock-frei) oder DictationEvent::Level
// Taste losgelassen / zweiter Druck: dictation.stop();   Abbrechen: dictation.cancel() oder drop
for ev in events.try_iter() {
    match ev {
        DictationEvent::Partial { transcript, .. } => zeige(transcript),   // Live-Text
        DictationEvent::Final { transcript, .. } => zeige(transcript),     // Segment fertig
        DictationEvent::ReadyToSend(text) => an_llm(text),                 // Modell ist schon entladen
        DictationEvent::NoSpeech | DictationEvent::Error(_) => …,          // Error: deutsche Meldung
        DictationEvent::Ended => …,                                        // immer das letzte Event
        _ => {}
    }
}
```

Ablauf im Dauerbetrieb (`Mode::Continuous`): VAD auf 32-ms-Fenstern; ab 1 s Segmentlänge alle 500 ms ein
Partial; 600 ms Stille schließen ein Segment (Final); 1,2 s Stille nach dem letzten Final ergeben
`ReadyToSend`; ohne Sprache nach 8 s `NoSpeech`. Segmente über 25 s werden in der längsten Pause geteilt.
Alle Werte stehen in `DictationSettings`. `Mode::PushToTalk` transkribiert die ganze Aufnahme beim `stop()`.

**ONNX Runtime:** `ort` erlaubt nur eine Umgebung pro Prozess. Wenn OCR und Sprache im selben Prozess
laufen, die Umgebung einmal erzeugen und beiden geben (`OrtRuntime::Shared` bzw. `ort_env::share`;
`ort_env::current` gibt die eigene heraus). Alles dazu steht in `src/ort_env.rs`.

## Modelle und Pfade

```text
models/stt/parakeet-tdt-0.6b-v3-int8/   nemo128.onnx, encoder-model.int8.onnx, decoder_joint-model.int8.onnx, vocab.txt
models/stt/silero-vad/silero_vad.onnx
models/stt/whisper/ggml-small-q8_0.bin   (nur mit Feature „whisper“)
```

Die App übergibt ihre Pfade. Tests und Beispiele nehmen `PILOTLIGHT_MODELS_DIR` und `PILOTLIGHT_ORT_DLL`, sonst
`models/` bzw. `third_party/onnxruntime-win-arm64-1.32.0/lib/onnxruntime.dll` dieses Checkouts oder des
Haupt-Checkouts. Fehlen Modelle, überspringen sich die Tests in `tests/models.rs`.

## Bauen

Standard (ohne Clang): `cargo build --release -p pilotlight-speech`.

Mit Whisper (whisper.cpp braucht auf ARM64 clang-cl, siehe `spikes/stt-bench/RESULTS.md`):

```powershell
powershell -ExecutionPolicy Bypass -File crates\speech\cargo-whisper.ps1 build --release -p pilotlight-speech --features whisper
```

Das Skript sucht LLVM in `PILOTLIGHT_LLVM_DIR`, `third_party\clang+llvm-*` oder `spikes\stt-bench\.toolchain\`.

## Beispiele

```powershell
# Eigene Stimme, echtes Mikrofon (max. 15 s; Enter beendet bei --ptt)
cargo run --release -p pilotlight-speech --example dictate_mic
cargo run --release -p pilotlight-speech --example dictate_mic -- --ptt --save aufnahme.wav
cargo run --release -p pilotlight-speech --example dictate_mic -- --processing speech   # Voice Clarity testen

# Testaudio in Echtzeit (Hedda-Sätze aus spikes\stt-bench\testdata) oder eigene WAVs
cargo run --release -p pilotlight-speech --example dictate_file
cargo run --release -p pilotlight-speech --example dictate_file -- --ptt --fast aufnahme.wav
```

## Mikrofon-Verarbeitung (`MicProcessing`)

`IAudioClient::Initialize` baut die Effektkette in audiodg auf; erst danach wird aufgenommen.
Gemessen am eingebauten Mikrofon-Array (Qualcomm Aqstic):

| Modus | Start bis erstes Audio | Format |
|---|---|---|
| `Raw` (keine Effekte) | 100–135 ms | 48 kHz Stereo |
| `Default` (Standard) | 140–180 ms | 48 kHz Stereo |
| `Speech` (Voice Clarity) | 360–390 ms | 16 kHz Mono |

Welcher Modus die besten Ergebnisse liefert, zeigt erst der Test mit der eigenen Stimme.
