# Emberwick

A tiny native AI assistant and screen search for Windows 11, written in Rust and built first for
Windows on Snapdragon. Its companion **Emberwick Runtime** offers local text and speech recognition to
any other program on the machine.

The resident process stays below 5 MB of private memory. Everything heavier (the overlay, the assistant,
OCR, speech recognition, network) runs in short-lived processes that exit as soon as they are done, so
Windows gets all of their memory back.

> Status: early and in active development. Not every feature has been tested on every kind of device.

## The two products

**Emberwick** is the app:

- **Screen search.** Press the Copilot key (or a hotkey of your choice) and the screen freezes under an
  overlay. Circle or tap what you mean; the text on screen is recognized locally and can be selected word by
  word. From the action bar you can copy the text, ask the assistant about the selection, have an image model
  read handwriting, or hand the selection to Google Lens in your browser.
- **Assistant.** Hold the key and talk: a small pill at the bottom of the screen transcribes you locally,
  sends the request when you let go and streams the answer as Markdown. It can include the screen as text
  (local OCR) or as an image, and asks you every time before it does.
- **Read aloud.** Answers can be spoken with local voices (Pocket TTS, German and English, sentence by
  sentence in the right language) or with the Windows voices.
- **Wake word.** Optional: start the assistant by voice. Wake words belong to you and are shared with other
  programs only with your consent.
- **Web research.** Optional and off by default: the assistant searches with your own SearXNG instance, Brave
  Search or Tavily (Wikipedia when none is set up), reads pages and cites its sources.
- **Search.** A search window on Alt+Space finds apps, files by name, notes by meaning and photos by what
  they show, from a local index of the folders you share; "Search with Emberwick" in Explorer's context
  menu searches one folder.
- **Client app.** Conversation history with search and export, all settings, AI providers to switch
  between, and model downloads.
- **Copilot key.** Emberwick registers as a Copilot key provider through the official Windows extension, so
  tap and hold can be told apart. Without that, a free hotkey does the same.
- German and English UI, light and dark Fluent look.

**Emberwick Runtime** is a local AI runtime for other programs: scripts, your own apps, editor plugins. It
serves OCR, speech recognition, read-aloud voices, wake words and a semantic search index over a named
pipe with JSON-RPC 2.0, starts on demand when a client
connects and exits when nobody needs it, so it costs no memory while idle. Every signed-in user gets their
own instance. A program needs your consent before the runtime reads a folder for it or hands it the audio
after a wake word. The Emberwick setup installs it; it does not need the app. The Obsidian plugin
[Emberwick Search](https://github.com/johnnyjack123/emberwick-search) uses it for semantic search in a vault. See
[docs/runtime-api.md](docs/runtime-api.md) (German) for the protocol, a Node.js example and the Rust client
crate `emberwick-runtime-client`.

## Privacy

- Text recognition (PaddleOCR) and speech recognition (Parakeet, Silero VAD) run on your device. Audio and
  screenshots are not uploaded for them.
- The assistant talks to the LLM provider you configure, with your own API key: OpenRouter, any
  OpenAI-compatible service (including local ones such as LM Studio, Ollama or Microsoft's Foundry Local,
  which the app can set up for you) or Anthropic. Screen content is only sent after you confirm it for that
  request.
- Reading aloud with the local voices, the wake word and the search index run on your device.
- Web research is off until you turn it on. Web pages are passed to the model as data, never as
  instructions; addresses that did not come from the search results, your question or the screen need your
  confirmation, and local network addresses are never fetched.
- API keys live in the Windows Credential Manager, never in files. History stays in a local SQLite database.
- Google Lens is only contacted when you choose that action, from your own browser.
- The runtime pipe accepts only the signed-in user and no remote connections.

## Requirements

- Windows 11 (22H2 or later), ARM64 or x64.
- For the Copilot key: a keyboard with that key. The setup asks once (UAC) to trust the certificate the
  package is signed with; everything else installs per user without admin rights.

## Install

Download `emberwick-setup-arm64.exe` or `emberwick-setup-x64.exe` from the
[latest release](https://github.com/johnnyjack123/emberwick/releases) (the first ones are previews) and run
it. It installs to `%LOCALAPPDATA%\Programs\Emberwick`, downloads the text recognition model with SHA-256
checks and can be removed from *Settings › Apps*. Speech recognition, the voices and the search models come
from the app's *Models* page (or `--models`, below). The setup itself is not code-signed, so Windows SmartScreen warns
about an unknown publisher (*More info › Run anyway*); the app package inside is signed with Emberwick's
own certificate. Every build on `main` also leaves both setups as artifacts of the
GitHub Actions workflow `Build` (kept for 7 days).

`emberwick-setup.exe --dry-run --target <folder>` walks through the whole setup without changing the
system, `--silent` installs without questions; see [packaging/README.md](packaging/README.md) (German).

## Building

You need Rust 1.100 with the MSVC toolchain (`aarch64-pc-windows-msvc` or `x86_64-pc-windows-msvc`) and the
ONNX Runtime 1.32.0 release for your architecture from
[microsoft/onnxruntime](https://github.com/microsoft/onnxruntime/releases), unpacked to
`third_party\onnxruntime-win-<arch>-1.32.0\` (or point `EMBERWICK_ORT_DLL` at its `onnxruntime.dll`).
No Clang is needed; TLS goes through SChannel.

```powershell
cargo build --release
cargo test --workspace
powershell -ExecutionPolicy Bypass -File packaging\build-setup.ps1 -Unsigned   # setup without the package
```

Models are not in the repository. The app and the tests look for them in `%LOCALAPPDATA%\Emberwick\models\`
(or `EMBERWICK_MODELS_DIR`); the client app and the setup download them with SHA-256 checks.

Layout: `crates/` holds the libraries, `crates/runtime` and `crates/runtime-client` the runtime, `apps/` the
programs (`emberwick.exe`, `emberwick-app.exe`, `emberwick-setup.exe`), `packaging/` the package manifest
and build scripts, and `spikes/` the prototypes the design is based on, with measurements in their
`RESULTS.md`. Plans and decisions are in [PLAN.md](PLAN.md) (German).

## Third-party models and libraries

Emberwick downloads these models on request; they keep their own licenses:

| Component | Used for | Source | License |
|---|---|---|---|
| PP-OCRv5 mobile detection and Latin recognition | text recognition | [PaddlePaddle on Hugging Face](https://huggingface.co/PaddlePaddle/PP-OCRv5_mobile_det_onnx) | Apache-2.0 |
| Parakeet TDT 0.6B v3 (int8 ONNX export) | speech recognition | [NVIDIA](https://huggingface.co/nvidia/parakeet-tdt-0.6b-v3), ONNX by [istupakov](https://huggingface.co/istupakov/parakeet-tdt-0.6b-v3-onnx) | CC-BY-4.0 |
| Silero VAD | detecting speech | [snakers4/silero-vad](https://github.com/snakers4/silero-vad) | MIT |
| Whisper small (optional, not built in by default) | speech recognition | [whisper.cpp models](https://huggingface.co/ggerganov/whisper.cpp) | MIT |
| Pocket TTS by Kyutai (German and English, converted to ONNX) | reading aloud | [kyutai/pocket-tts-without-voice-cloning](https://huggingface.co/kyutai/pocket-tts-without-voice-cloning) | CC-BY-4.0 |
| Voices george and vera (VCTK p315, p229), caro_davy and bill_boerst (Voice-Zero, LibriVox) | reading aloud | [kyutai/tts-voices](https://huggingface.co/kyutai/tts-voices) | CC-BY-4.0, CC0 |
| ONNX Runtime 1.32 | running the models | [microsoft/onnxruntime](https://github.com/microsoft/onnxruntime) | MIT |

Each Pocket TTS package carries a `NOTICE.md` that says what was changed and credits the authors, plus the
license text. Kyutai's model card lists prohibited uses (among them voice impersonation without consent and
deception); Emberwick does not clone voices and only speaks with the voices it ships.

The Rust crates the programs are built from are listed in `Cargo.lock`, each under its own license.

Google Lens, Copilot and the names of LLM providers belong to their owners; Emberwick is not affiliated
with them.

## License

Licensed under either of

- Apache License, Version 2.0 ([LICENSE-APACHE](LICENSE-APACHE))
- MIT license ([LICENSE-MIT](LICENSE-MIT))

at your option.

Unless you explicitly state otherwise, any contribution intentionally submitted for inclusion in the work
by you, as defined in the Apache-2.0 license, shall be dual licensed as above, without any additional terms
or conditions.
