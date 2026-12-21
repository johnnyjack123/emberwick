## Rust auf Windows on ARM einrichten

Auf einem **Snapdragon X Elite** läuft Rust nativ als `aarch64-pc-windows-msvc` – du brauchst also *keine* Emulation.

### 1. Voraussetzungen

- **Visual Studio Build Tools 2022** mit der Workload *Desktopentwicklung mit C++*
  - Komponente *MSVC v143 – ARM64/ARM64EC*
  - Komponente *Windows 11 SDK*
- Etwa 5 GB freier Speicher
- ~~Clang~~ ist für reine Rust-Projekte nicht nötig

### 2. Installation

Installiere `rustup` und prüfe danach die Toolchain:

```powershell
winget install Rustlang.Rustup
rustup default stable
rustc --version   # z. B. rustc 1.100.0 (aarch64-pc-windows-msvc)
```

> **Tipp:** `rustup show` muss als Host `aarch64-pc-windows-msvc` anzeigen – steht dort `x86_64`, läuft die Toolchain emuliert und deutlich langsamer.

### 3. Erstes Projekt

1. Mit `cargo new hallo-welt` ein Projekt anlegen
2. In den Ordner wechseln: `cd hallo-welt`
3. Mit `cargo run --release` bauen und starten

| Befehl | Zweck |
|:--|:--|
| `cargo build` | Debug-Build |
| `cargo test` | Tests ausführen |
| `cargo clippy` | Lints prüfen |

- [x] Build Tools installiert
- [ ] Erstes Projekt gebaut

Mehr dazu steht im [offiziellen Rust-Buch](https://doc.rust-lang.org/book/). Viel Spaß beim Ausprobieren – und frag gern nach, wenn etwas hakt!
