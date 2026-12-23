# App-Symbol „Pilotlight“

## Idee

Eine **Zündflamme**: die kleine, immer bereite blaue Flamme eines Gasbrenners, die den großen Brenner
erst bei Bedarf entzündet, so wie die Laufzeit erst bei Bedarf startet. Ein blauer Kegel, breit und
flach am Fuß (er sitzt auf dem Brenner), mit spitzer Spitze und einem warmen Kern.

- Der **warme Kern** sorgt dafür, dass man eine Flamme sieht. Ein blauer Tropfen mit hellem Kern liest
  sich als Wassertropfen (Variante `variants/a-tropfen.svg`).
- Der **flache, breite Fuß** unterscheidet die Flamme von der üblichen Tropfen-Flamme (Tinder & Co.).
- Kein Funkeln, kein Stern, kein Blau-Violett-Rosa-Verlauf: nichts erinnert an Gemini.

Verworfen (Vergleich in `variants/preview.png`, oberste zwei Zeilen = gewähltes Symbol):

| Datei | Warum nicht |
|---|---|
| `variants/a-tropfen.svg` | Tropfen mit kühlem Kern: liest sich als Wassertropfen bzw. generische Tropfen-Flamme |
| `variants/b-duese.svg` | Flamme über der Brennerdüse: erzählt „Zündflamme“ am deutlichsten, kostet bei 16 px aber ein Viertel der Höhe; die graue Düse wirkt dort wie ein Störstrich |

## Farben

| Teil | Farbe |
|---|---|
| Flamme, radialer Verlauf um den Kern (Mitte → Rand) | `#46BEFF` → `#2F8CF5` (45 %) → `#1D4FD6` |
| Kern, von der Spitze zum Fuß | `#FFC24D` → `#FFF3D1` |

Der dunkle Rand trägt die Kontur auf hellen Flächen, das helle Innere auf dunklen. Das Symbol braucht
deshalb keine eigene Hell/Dunkel-Fassung (geprüft auf `#F3F3F3`/`#202020` und Acryl `#F9F9F9`/`#2C2C2C`).

## Dateien

| Datei | Inhalt |
|---|---|
| `pilotlight.svg` | Quelle, Raster 32 × 32; der flache Fuß liegt bei 16 und 32 px auf einer Pixelkante |
| `variants/` | verworfene Entwürfe und `preview.png` (Vergleich) |
| `render/` | Werkzeug, das alles unter `out/` erzeugt (eigener Cargo-Workspace, `resvg`, kein Clang nötig) |
| `out/pilotlight.ico` | 16, 20, 24, 28, 32, 40, 48, 64 px (32 Bit) und 256 px (PNG). 28 px ist das kleine Symbol (Infobereich) bei 175 % |
| `out/Square44x44Logo.png`, `out/Square150x150Logo.png`, `out/StoreLogo.png` | Paket-Logos, gleiche Größen und Ränder wie bisher |
| `out/preview.png` | alle Größen auf hellem und dunklem Hintergrund, 16/24/32 px zusätzlich pixelgenau vergrößert |

Neu erzeugen (nach jeder Änderung an einer SVG-Datei):

```powershell
cmd /c "cargo run --release --manifest-path packaging/icon/render/Cargo.toml 2>&1"
Remove-Item -Recurse packaging\icon\render\target   # Platz
```

## In der App: `pilotlight_ui::brand::Flame`

`crates/ui/src/brand.rs` zeichnet dieselbe Flamme mit Direct2D (gleiche Pfade und Farben; Änderungen
immer in beiden Dateien). `Flame::new(gfx)` baut Geometrie und Pinsel einmal, `draw(gfx, mitte, r,
deckkraft, flackern, t)` zeichnet sie in ein Quadrat mit Halbseite `r` (wie der Radius des bisherigen
Funkelns). `flackern` (0–1) lässt Flamme und Kern sanft flackern, etwa solange eine Antwort läuft; bei 0
steht sie still und braucht keine Animationsbilder.

Vorschau (Overlay- und Pillengröße bei 100–200 %, hell und dunkel, Flackern):

```powershell
cmd /c "cargo run -p pilotlight-ui --release --example brand_glyph 2>&1"   # → out\brand_glyph.png
```

## Noch zu tun (nach der Umbenennung)

1. `out/pilotlight.ico` als App-Symbol übernehmen (heute `apps/pilotlight/res/pilotlight.ico`, das auch `pilotlight-app`
   und `pilotlight-setup` einbinden; der Infobereich lädt dasselbe Symbol).
2. Die drei Logos aus `out/` nach `packaging/Assets/` kopieren.
3. `packaging/tools/make-icons.ps1` löschen (es erzeugt das alte Symbol und würde die Dateien
   überschreiben) und die Zeile zu `Assets/` in `packaging/README.md` auf dieses Verzeichnis verweisen.
4. Die drei `draw_sparkle`-Stellen durch `brand::Flame` ersetzen (Pille, Overlay, `pill_demo`).

`Square44x44Logo.targetsize-*`-Varianten bringen nur etwas mit einer `resources.pri` (makepri). Das Paket
wird ohne gepackt, Windows nimmt also nur die im Manifest genannte Datei; deshalb gibt es sie hier nicht.
