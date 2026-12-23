# Spike overlay-ui: Ergebnisse

Overlay der Bildschirmsuche und Assistenten-Pille, komplett von Hand mit
D3D11 + DirectComposition + Direct2D + DirectWrite (windows-rs 0.101), ohne
UI-Framework. Ziel: Optik, Startzeit, Frame-Pacing und RAM auf dem
Zielgerät messen.

## Zielgerät (selbst ermittelt)

| | |
|---|---|
| GPU | Qualcomm Adreno X1-85 (UMA, Grafikspeicher = System-RAM) |
| Monitor | 2880 x 1800 px, 168 dpi, **Skalierung 175 %** |
| Refresh | 120 Hz max., **Dynamic Refresh Rate**: Während unserer Animationen lief das Panel mit 60 Hz (DWM meldet je nach Moment 60 oder 120) |
| Theme | Dark (AppsUseLightTheme = 0), Transparenz an |
| OS | Windows 11 ARM64 Build 26300 |

## Zahlen: Overlay der Bildschirmsuche

Gemessen mit `overlay --demo` (Live, simulierte Eingabe, Ende nach ca. 4,4 s).
Werte aus mehreren Läufen (`out/overlay_live_run*.txt`; Lauf 1 war vor den
Optimierungen).

**Start (ms ab Prozess-Erzeugung, `GetProcessTimes`)**

| Schritt | Lauf 2 | Lauf 3 | Lauf 4 |
|---|---|---|---|
| `main()` erreicht | 16 | 43 | 42 |
| D3D11 + D2D + DWrite + DComp | 51 | 96 | 78 |
| Screenshot fertig | 81 | 123 | 102 |
| Fenster + Swap-Chain | 88 | 134 | 115 |
| erster Frame präsentiert | 103 | 169 | 153 |
| erster Frame **auf dem Schirm** (`DwmFlush`) | **110** | **183** | **172** |

Also 110 bis 180 ms von Prozessstart bis sichtbar. Die Streuung kommt vom Loader und von der
Geräteerstellung (kalt oder warm). Fonts, Textlayouts, Rauschtextur, Schatten und das
vorgeblurrte Backdrop entstehen erst in Frame 1 (3 bis 10 ms) und bremsen den ersten Frame nicht.

**Screenshot (DXGI Desktop Duplication)**: 21 bis 30 ms gesamt.
`DuplicateOutput1` 1 bis 5 ms, `AcquireNextFrame` 18 bis 23 ms (wartet auf den
nächsten DWM-Frame), Kopie in eigene Textur 3 ms. Kein gelber Rahmen, keine
Berechtigungsabfrage.

**Frame-Pacing** (nach den Optimierungen): Lauf 3 mit 258 Frames, Intervall
p50 16,67 ms, p95 16,95, p99 19,8, max 34,5 ms bei 60 Hz, **1 verpasster
VSync** in 4,3 s. CPU pro Frame (Zeichnen + Present) Mittel **2,9 ms**, p95 6,1 ms.
Lauf 4 lieferte 251 Frames, p95 16,9, p99 17,9, 1 verpasster, CPU 3,5 ms.
Vor den Optimierungen: 12 ms CPU pro Frame und 11 verpasste Frames, siehe Fallstricke.

**RAM** (`GetProcessMemoryInfo`, privat = Private Bytes):

| Zeitpunkt | Working Set | Private |
|---|---|---|
| Prozessstart | 10,8 MB | 2,0 MB |
| nach D3D/D2D/DWrite/DComp | 24,3 MB | 13,6 MB |
| nach Screenshot (5 MP-Textur) | 45,0 MB | 34,4 MB |
| erster Frame auf dem Schirm | 54 bis 58 MB | **42,9 MB** |
| Overlay offen, vor dem Einkreisen | – | **ca. 56 MB** |
| nach dem Einkreisen (Treiber-Sprung, s. u.) | 142 MB | **122 MB** |
| Spitze mit `--verify` (2. Screenshot zum Prüfen) | 166 MB | 145 MB |

Live-Prüfung (`--verify`, nur Zahlen): Ein zweiter Screenshot bei geöffnetem
Overlay hat im abgedunkelten Bereich 0,42 x die Helligkeit des eingefrorenen
Bildes. Das entspricht exakt der erwarteten Abdunkelung (0,42), das Overlay ist
also wirklich auf dem Schirm.

GPU-Budget laut `QueryVideoMemoryInfo` nach dem ersten Frame: 48,6 MB (dieselben
Bytes wie oben, UMA).

## Zahlen: Assistenten-Pille

Gemessen mit `pill --demo` (Accent-Acrylic, Content-Animation, ohne Verify), `out/pill_live_mem_*.txt`:

| | |
|---|---|
| Start bis erster Frame auf dem Schirm | **63 bis 70 ms** (D3D/D2D/DWrite/DComp 24 ms, Fenster + DWM 3 ms, Swap-Chain + Ressourcen 6 ms) |
| Frame-Pacing | 210 Frames, p50 16,67 ms, max 17,8 ms, **0 verpasst** |
| CPU pro Frame | 0,7 bis 0,8 ms |
| RAM nach erstem Frame | WS 38,0 MB, **privat 20,4 MB** |
| RAM Spitze | WS 41,2 MB, **privat 22,7 MB** |
| GPU-Budget | 10,4 MB |

Kein Treiber-Sprung wie beim Overlay (kleines Target, wenig Geometrie). Mit
`--verify` steigen die Werte um ca. 16 MB (zusätzliche Screenshot-Textur +
Testmuster-Fenster). Das ist reine Messlast.

## Was funktioniert

- **Eingefrorener Bildschirm**: topmost, randlos, `WS_EX_TOOLWINDOW` (kein
  Taskleisten-Eintrag), `WS_EX_NOREDIRECTIONBITMAP`, Composition-Swap-Chain
  (FLIP_SEQUENTIAL, premultiplied) an einem DComp-Visual. Der Screenshot wird 1:1
  (Nearest Neighbor) gezeichnet. Mit `DWMWA_TRANSITIONS_FORCEDISABLED` gibt es keine
  DWM-Einblendanimation, der Übergang ist nicht zu sehen.
- **Öffnungsanimation**: leichtes Abdunkeln, ein farbiger Lichtschleier
  ("aurora") läuft von unten nach oben, dazu ein Glow, der von der unteren Mitte
  um den Rand läuft (Kometenköpfe). Danach ein ruhiges Atmen
  (`out/overlay_dark_0.3.png`, `_1.0.png`). Farben per `--glow-colors` konfigurierbar,
  Standard sind die Google-Farben.
- **Lasso**: Maus, Stift und Touch über `WM_POINTER` (inkl. `GetPointerInfoHistory`
  für alle Zwischenpunkte), Catmull-Rom-geglättet, weißer Kern und farbiger Glow
  (`out/overlay_dark_1.8.png`). Nach dem Loslassen zieht sich der Strich
  zusammen, statt auszublenden (`out/overlay_dark_2.2.png`).
- **Auswahl**: Außen wird stärker abgedunkelt, abgerundetes Loch, Eckklammern mit
  Farbglühen und ein einmaliger Lichtschweif durch die Auswahl.
  Aktionsleiste mit "Mit Google suchen", "Text kopieren", "Bild kopieren",
  "KI fragen": Segoe UI Variable + Segoe Fluent Icons, eigenes "Acrylic"
  (vorgeblurrter Screenshot + Tönung + Rauschen + Haarlinie), weicher Schatten,
  Hover-States, Hauptaktion als Akzent-Button, Elemente gestaffelt eingeblendet
  (`out/overlay_dark_3.2.png`, `out/overlay_light_3.2.png`).
- **Esc**: 180 ms Ausblenden über die DComp-Visual-Opacity (kein Re-Render).
- **Hell/Dunkel**: folgt `AppsUseLightTheme`. Im Dunkeln wird der Glow additiv
  gemischt, im Hellen normal (additiv würde auf hellem Inhalt nach Weiß ausbrennen).
  Beide Varianten per Snapshot geprüft.
- **Deterministische Animationen**: alles ist eine Funktion der Zeit. Snapshot und
  Live zeigen exakt dasselbe Bild, das macht die Offscreen-Prüfung zuverlässig.

## Fallstricke (wichtig für Phase 1)

1. **Adreno-Treiber: einmalig +64 MB Private Bytes.** Nach ein paar Frames mit
   etwas Vektorinhalt (z. B. ~200 Liniensegmente auf einem bildschirmgroßen Target)
   reserviert der D3D11-Treiber einmalig ca. 64 MB (MEM_PRIVATE, 8-MB-Blöcke).
   Danach wächst nichts mehr. Mit **WARP tritt das nicht auf**, es ist also
   Treiber- und nicht D2D-Speicher. Nicht vermeidbar durch: runde oder flache
   Linienenden, Join-Typ, `Flush`, Geometry Realizations,
   `D3D11_CREATE_DEVICE_SINGLETHREADED` / `PREVENT_INTERNAL_THREADING_OPTIMIZATIONS`,
   `SetMaximumTextureMemory`, `SetRenderingControls`, `IDXGIDevice3::Trim`.
   Reproduktion: `overlay-ui probe` gegen `overlay-ui probe --warp`. Für die App
   heißt das: Das Overlay kostet während der Benutzung ca. 120 MB privat, vorher
   ca. 56 MB. Da der UI-Prozess nach Gebrauch beendet wird, ist das tragbar, sollte
   aber bekannt sein.
2. **GPU-Texturen zählen auf UMA als Private Bytes**: Der 2880x1800-Screenshot
   (19,8 MB) ist direkt in Private Bytes sichtbar. Jede bildschirmgroße Zwischentextur
   kostet ca. 20 MB, deshalb gibt es so wenige wie möglich (Glow-Layer auf 1/4
   Auflösung, Backdrop auf 1/8).
3. **D2D-Effekte auf dem vollen Screenshot pro Frame sind teuer.** Ein
   GaussianBlur auf dem 5-MP-Bild (Alpha IGNORE) für die Acrylic-Leiste kostete
   12 ms CPU pro Frame und ca. 80 MB Zwischenspeicher. Lösung: einmal auf 1/8
   herunterskalieren, blurren und als Bitmap behalten (0,3 MB).
4. **Gradient-Brushes nicht pro Frame erzeugen**: Die Stop-Collection ist eine kleine
   GPU-Textur. Besser einmal erzeugen (WRAP-Zyklus der vier Farben) und pro Frame nur
   Start- und Endpunkt verschieben.
5. **Desktop Duplication**: Der erste `AcquireNextFrame` kann einen Frame mit
   `LastPresentTime == 0` liefern (schwarz). Dann freigeben und erneut holen. Auf dem
   sicheren Desktop (Sperrbildschirm, UAC) kommt `E_ACCESSDENIED`. Die App muss das
   abfangen und darf dann einfach nichts zeigen.
6. **Dynamic Refresh Rate**: Das Panel läuft für unser Fenster mit 60 Hz, obwohl
   120 Hz möglich sind. Windows hebt nur bei bestimmten Inhalten (Ink, Scrollen) an.
   Für normale Apps gibt es dafür keine Opt-in-API. 60 Hz sauber gepaced sieht gut aus.
7. **Transparente Striche auf sich selbst überlappenden Pfaden** vermeiden. Der
   Lasso-Strich wird deshalb nicht ausgeblendet, sondern zieht sich deckend
   zusammen. Das ist zudem schöner.
8. **Runde Linienenden an Stoßstellen** zweier halbtransparenter Glow-Segmente
   erzeugen Hotspots (doppeltes Alpha). Darum sind die Enden dort flach.
9. **`WS_EX_NOREDIRECTIONBITMAP`** spart die GDI-Redirection-Surface (bei
   2880x1800 ca. 20 MB).
10. **DPI 175 %**: Per-Monitor-v2 ganz am Anfang setzen. Alles ist in DIPs, alle
    D2D-Bitmaps tragen die Monitor-DPI. Die Glow-Layer setzen ihre DPI auf
    `dpi * Faktor`, damit der Zeichencode in Bildschirm-DIPs bleibt.

## Acrylic + DirectComposition: was funktioniert

Prüfmethode (`pill --demo --verify`): Hinter die Pille wird ein eigenes
Testfenster mit 6-DIP-Streifen und vier Farbblöcken gelegt. Danach werden
Desktop-Duplication-Aufnahmen vorher und nachher in einem inhaltsfreien Bereich
der Pille verglichen. Echtes Acrylic verwischt die Streifen (Hochfrequenz-Energie
sinkt), behält aber den Farbdurchschnitt des Musters. Ein Fallback ist eine feste
Farbe, egal was dahinter liegt. Die Aufnahme enthält dadurch nur eigene Pixel,
nichts vom Bildschirm des Nutzers. Die Crops liegen als `out/pill_live_*.png` vor.

Muster vorher: Mittelwert RGB (144, 155, 81), HF-Energie 8,4.

| Fenster | Backdrop | Ergebnis (RGB, HF) | Urteil |
|---|---|---|---|
| NRB / redir / frame | `DWMSBT_TRANSIENTWINDOW` | (84, 84, 84), 0,13 | **flacher Fallback**: Fenster ist inaktiv (NOACTIVATE) |
| NRB | `DWMSBT_TRANSIENTWINDOW` + `WM_NCACTIVATE(TRUE)` | (84, 84, 84), 0,13 | weiterhin Fallback |
| NRB | `DWMSBT_MAINWINDOW` (Mica) | (33, 32, 32) | Mica-Inaktiv-Fallback #202020 |
| NRB | `DWMSBT_NONE` | Muster unverändert | Kontrolle: unser DComp-Inhalt ist dort transparent |
| **NRB** | **Accent `ACCENT_ENABLE_ACRYLICBLURBEHIND`** | **(74, 80, 59), 2,4** | **echtes Acrylic** (Farbblöcke verwischt sichtbar) |
| **redir** | **Accent** | **(74, 80, 59), 2,4** | **echtes Acrylic** |
| frame (WS_THICKFRAME + eigenes NCCALCSIZE) | Accent | (43, 43, 43), 0,12 | flach, kein Blur |
| NRB, hell | Accent | (207, 212, 187), 2,4 | echtes Acrylic, helle Tönung |

**Funktionierende Kombination:** `WS_POPUP` + `WS_EX_TOPMOST | WS_EX_TOOLWINDOW |
WS_EX_NOREDIRECTIONBITMAP` (+ `WS_EX_NOACTIVATE`), DComp-Composition-Swap-Chain
mit transparentem Clear, `DWMWA_WINDOW_CORNER_PREFERENCE = DWMWCP_ROUND`,
`DWMWA_USE_IMMERSIVE_DARK_MODE` passend zum Theme, `DwmExtendFrameIntoClientArea(-1)`,
`DWMWA_SYSTEMBACKDROP_TYPE = DWMSBT_NONE` und **`SetWindowCompositionAttribute(
WCA_ACCENT_POLICY, ACCENT_ENABLE_ACRYLICBLURBEHIND, Tönung #2C2C2C bzw. #F3F3F3,
Alpha 0x99)`**. DWM zeichnet das Acrylic unter den DComp-Inhalt und schneidet
beides auf die runden Ecken zu.

Einordnung:
- `DWMSBT_TRANSIENTWINDOW` ist der dokumentierte Weg, zeigt aber **nur bei aktivem
  Fenster** echtes Acrylic. Die Pille wird hier nie aktiviert, weil der Spike dem
  Nutzer keinen Fokus stehlen darf. In der App kommt die Pille per Hotkey;
  `WM_HOTKEY` erlaubt `SetForegroundWindow`, dann sollte der dokumentierte Weg
  funktionieren. **Hier nicht getestet.** Nachteil dabei: Die Pille nimmt dann
  den Fokus.
- Der Accent-Weg ist undokumentiert (seit Windows 10 1803 von vielen Shell-Tools
  genutzt) und funktioniert **ohne Aktivierung**. Er wird zur Laufzeit per
  `GetProcAddress` aufgelöst. Fehlt er, gibt es einen Fehler statt eines Absturzes.
  Im Spike ist er der Standard (`--backdrop accent`).
- **`WDA_EXCLUDEFROMCAPTURE` funktioniert** auch mit Acrylic: Die Aufnahme zeigt
  exakt den Hintergrund (mittlere Differenz 0,00/255).
- **Show/Hide**: Die DComp-Visual-Opacity und -Skalierung wirken nur auf unseren
  Inhalt, **nicht auf das Acrylic**. Mit `--hold 0.3` (Inhalt bei ca. 50 %) bleibt
  der Hintergrund voll da. Mit `WS_EX_LAYERED` + `SetLayeredWindowAttributes`
  verblasst das Acrylic mit: gemessen exakt 50/50 zwischen Muster und Acrylic.
  Kosten: Beim Start der Einblendung hängt der erste Frame ca. 160 bis 180 ms.
  Ohne Layered-Fenster: keine Hänger (max 17,8 ms). Auf Skalierung reagiert das
  Acrylic nie. Für Skalierung müsste man das Fenster selbst animieren (teuer)
  oder das Acrylic selbst zeichnen (vorgeblurrter Screenshot in DComp, wie in der
  Overlay-Leiste). Das erlaubt dann auch eine echte Kapsel-Form.
- **Eckenradius**: DWM rundet fest mit 8 DIP (`DWMWCP_ROUND`) bzw. 4 DIP
  (`ROUNDSMALL`). Eine echte Pille (Radius = halbe Höhe) geht mit System-Acrylic
  nicht. Der Spike folgt deshalb dem 8-DIP-Radius.
- **Layered-Fenster + `ValidateRect`**: `WM_PAINT` wiederholte sich endlos und
  blockierte die Schleife. Mit `BeginPaint`/`EndPaint` ist das behoben.

## Screenshots

Overlay und Pillen-Snapshots sind offscreen gerendert. Aus Datenschutzgründen ist
der Hintergrund ein gezeichneter Fake-Desktop (`capture::synthetic_desktop`), nicht
der echte Bildschirm. Die Live-Crops der Pille enthalten nur das eigene Testmuster.
Vom echten Bildschirm wird nichts gespeichert; `--verify-crop` beim Overlay ist dafür
bewusst opt-in.

- `out/overlay_dark_0.3.png`: Öffnen, Glow läuft von unten um den Rand, Aurora
- `out/overlay_dark_1.0.png`: Ruhezustand mit Hinweis-Kapsel
- `out/overlay_dark_1.8.png`: Lasso wird gezeichnet
- `out/overlay_dark_2.2.png`: Lasso zieht sich zusammen, Auswahl erscheint
- `out/overlay_dark_3.2.png`: Auswahl + Aktionsleiste (Hover auf "Text kopieren")
- `out/overlay_light_0.3.png`, `_1.0.png`, `_3.2.png`: helles Theme
- `out/pill_dark.png`, `out/pill_light.png`: Pille über der Taskleiste (DWM-Acrylic nachgestellt)
- `out/pill_dark_show_0.12.png`: Pille mitten in der Einblendanimation
- `out/pill_live_*.png`: **Live**-Aufnahmen der echten Pille über dem eigenen
  Testmuster: `accent` (dunkel, echtes Acrylic), `light`, `acrylic` (DWMSBT-Fallback),
  `accent_frame` (flach), `hold_layered` (50 % eingeblendet), `exclude` (nicht in der Aufnahme)
- `out/*_live_*.txt`: vollständige Messprotokolle
- `out/crop_*.png`: Detailausschnitte (Ecke, Leiste, Lasso, oberer Rand)

## Ausführen

```
cd spikes/overlay-ui
cargo build --release

# Offscreen-Snapshots (kein Fenster):
target/release/overlay-ui overlay --theme dark  --snapshot out/o.png --at 3.2 [--crop x,y,w,h]
target/release/overlay-ui pill    --theme light --snapshot out/p.png --at 1.2

# Live-Demo (beendet sich selbst nach ca. 4,5 s, nimmt keinen Fokus, Watchdog 6 bis 6,5 s):
target/release/overlay-ui overlay --demo [--verify] [--mem-trace]
target/release/overlay-ui pill --demo [--backdrop accent|acrylic|mica|none] [--style nrb|redir|frame]
                                     [--anim content|layered] [--hold 0.3] [--force-active]
                                     [--no-exclude] [--verify [--verify-crop out/p.png]]

# Interaktiv (Esc schließt):
target/release/overlay-ui overlay
target/release/overlay-ui pill

# Speicher-Analyse:
target/release/overlay-ui overlay --snapshot out/x.png --at 0 --mem-trace --plain-bg
target/release/overlay-ui probe [--warp]
```

## Offene Punkte

- `DWMSBT_TRANSIENTWINDOW` bei **aktivierter** Pille (Hotkey-Pfad) testen. Wenn das
  echtes Acrylic liefert, kann der undokumentierte Accent-Weg entfallen. Dann nimmt
  die Pille aber den Fokus.
- Treiber-Sprung (+64 MB) genauer eingrenzen. Wahrscheinlich ein Pool des
  Adreno-UMD, den D2D-Geometrie auf großen Targets auslöst. Ideen: neuere
  Treiberversion, D3D11on12 testen, oder den Overlay-Prozess bewusst kurzlebig
  halten (ist ohnehin geplant).
- Show-Animation der Pille: Mit Layered-Fenster verblasst das Acrylic mit, kostet
  aber den 160-ms-Hänger beim Start. Alternative ist ein selbst gezeichnetes Acrylic
  (vorgeblurrter Screenshot-Ausschnitt). Das erlaubt Skalierung und eine echte Kapsel,
  aktualisiert sich aber nicht, wenn sich der Inhalt dahinter ändert.
- 120 Hz: Bei Dynamic Refresh Rate bleibt es bei 60 Hz. Ob ein Vollbild-Overlay
  über `IDXGIOutput::FindClosestMatchingMode`/Fullscreen-Optimierungen 120 Hz
  bekommt, wurde nicht geprüft (lohnt sich vermutlich nicht).
- Echte Stift- und Touch-Eingabe wurde nur über den simulierten Demo-Pfad
  getestet. Der `WM_POINTER`-Code ist drin, aber nicht live mit Stift ausprobiert.

## Code-Struktur

`src/ui/` ist szenenfrei und kann als gemeinsames `ui`-Crate übernommen werden:
`gfx` (Gerät, Brushes, Pfade, Schatten, PNG), `surface` (Swap-Chain + DComp-Visual),
`glow` (Glow-Layer mit reduzierter Auflösung + Blur), `anim` (Easing, Spring,
Cubic-Bezier, Follower), `text`, `theme`, `window` (Fenster, Pointer-Events, DPI),
`metrics`. Die Szenen liegen in `overlay.rs` / `pill.rs`, `capture.rs` holt den
Screenshot, `live.rs` enthält die Live-Loops und die Messungen.
