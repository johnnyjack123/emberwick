# App-Symbol „Pilotlight“

## Idee

Eine **Strich-Flamme mit Zündflamme**: außen eine blaue Flamme aus einer runden Linie, innen eine
kleine warme Flamme. Die Zündflamme eines Gasbrenners brennt klein und immer bereit und entzündet den
großen Brenner erst bei Bedarf, so wie die Laufzeit erst bei Bedarf startet und die Apps antreibt.
Dasselbe Symbol gilt für die Apps und für die Laufzeit (die keine Oberfläche hat; ihr Symbol erscheint
nur im Setup und in der Liste der installierten Apps).

- **Zwei runde Striche** (runde Enden und Ecken), dieselbe Bildsprache wie die Fluent-Glyphen in der
  App: leicht, offen, freundlich. Anregung war Lucides „flame“; dessen Linienführung (eine einzige
  Linie, die links nach innen einrollt und zur Spitze aufsteigt) ist bewusst nicht übernommen, ein
  bekanntes Icon-Set-Symbol taugt nicht als eigenes Zeichen.
- Die **Spitze neigt sich nach rechts** wie eine Flamme im Luftzug, die Zündflamme neigt sich mit. Das
  trennt die Kontur vom symmetrischen Tropfen.
- Die **warme Zündflamme** macht aus der blauen Kontur eine Flamme; ohne sie läse sich die Form als
  Wassertropfen.
- Abgrenzung: kein Funkeln, kein Stern, kein Blau-Violett-Rosa-Verlauf (Gemini), kein Band (Copilot),
  keine Linse (Google Lens), keine gefüllte Rosa-Orange-Flamme (Tinder).

## Varianten

`variants/gallery.png` zeigt alle Zeichnungen nebeneinander (96 px auf den vier Hintergründen unten),
`variants/preview.png` jede in allen Größen auf heller und dunkler Taskleiste. Reihenfolge in beiden:
zuerst das gewählte Symbol, dann die Dateien aus `variants/` nach Namen.

| Datei | Bewertung |
|---|---|
| `pilotlight.svg` (**gewählt**) | Freistehende Strich-Flamme. Dasselbe Bild als App-Symbol, im Setup und als Glyphe in der App; frei stehende Symbole sind unter Windows 11 die Regel. Bei 16 px die schwächste Fernwirkung der neuen Entwürfe, liest sich dort aber noch als blauer Ring mit orangem Kern. |
| `variants/d-kachel.svg` (Zweitplatzierte) | Dieselbe Flamme weiß mit bernsteinfarbener Zündflamme auf blauer Kachel. Bei 16 px und auf jedem Hintergrund am kräftigsten, aber ein anderes Bild als die Glyphe in der App, und Kacheln sind unter Windows 11 die Ausnahme. Die Wahl, wenn Sichtbarkeit im Infobereich und in Listen vor allem anderen geht. |
| `variants/e-offen.svg` | Der Strich bleibt links unten offen, wie in einem Zug gezeichnet. Lebendiger, aber bei 16–32 px wirkt die Lücke wie ein Fehler; dort gilt deshalb die geschlossene Form, und der Unterschied bleibt auf große Größen beschränkt. |
| `variants/f-nacht.svg` | Die farbige Flamme auf nachtblauer Kachel. Edel und auf hellen Taskleisten kräftig, auf dunklen verschwindet die Kachel fast. |
| `variants/c-gefuellt.svg` | Das erste gewählte Symbol: gefüllte blaue Zündflamme mit warmem Kern. Wirkt schwer und eher wie ein Tropfen. |
| `variants/a-tropfen.svg` | Tropfen mit kühlem Kern: liest sich als Wassertropfen bzw. generische Tropfen-Flamme |
| `variants/b-duese.svg` | Flamme über der Brennerdüse: erzählt „Zündflamme“ am deutlichsten, kostet bei 16 px aber ein Viertel der Höhe; die graue Düse wirkt dort wie ein Störstrich |

Nicht aufgehobene Skizzen: eine einzige Linie, die unten in die Zündflamme einrollt, und eine Zündflamme
als einzelner Strich lesen sich beide als Blatt mit Blattader; eine Kerbe in der linken Flanke liegt zu
nah an Lucide.

## Farben

| Teil | Farbe |
|---|---|
| Flamme (Strich), senkrechter Verlauf vom Fuß zur Spitze | `#1F5FE6` → `#33A6FF` |
| Zündflamme, vom Fuß zur Spitze | `#FF8A1F` → `#FFB938` |
| Glut der Animation (nur in der App) | `#FFB938` |

Das tiefe Blau am Fuß trägt die Kontur auf hellen Flächen (4,9 : 1 auf `#F3F3F3`), das helle Blau an
der Spitze auf dunklen (6,2 : 1 auf `#202020`). Das Symbol braucht deshalb keine eigene Hell/Dunkel-
Fassung (geprüft auf `#F3F3F3`/`#202020` und Acryl `#F9F9F9`/`#2C2C2C`).

## Große und kleine Zeichnung

Ein dünner Strich, der bei 64 px stimmt, wird bei 16 px zum Haar. Deshalb gibt es zwei Zeichnungen auf
demselben Raster (32 × 32) mit denselben Pfaden:

| Datei | Wofür | Unterschied |
|---|---|---|
| `pilotlight.svg` | 40 px und größer, `Square150x150Logo.png` | Strich 2,6; Zündflamme als Strich |
| `pilotlight.small.svg` | 16–32 px, `Square44x44Logo.png`, `StoreLogo.png`, Glyphe in der App | 6 % größer und mittig, Strich 3,2; Zündflamme gefüllt, ihr Innenraum liefe sonst zu |

`Square44x44Logo.png` und `StoreLogo.png` bekommen die kleine Zeichnung, weil die Shell ohne
`resources.pri` keine `targetsize-*`-Varianten hat und das 44-px-Logo selbst verkleinert, auf der
Taskleiste bis auf 24 px.

## In der App: `pilotlight_ui::brand::Flame`

`crates/ui/src/brand.rs` zeichnet die kleine Zeichnung mit Direct2D (gleiche Pfade und Farben;
Änderungen immer in beiden Dateien). `Flame::new(gfx)` baut Geometrie, Strichstil und Pinsel einmal,
`draw(gfx, mitte, r, deckkraft, busy, t)` zeichnet die Flamme in ein Quadrat mit Halbseite `r` (wie
der Radius des bisherigen Funkelns: Pille `r = 9`, Overlay `r = 8`). Die Schnittstelle ist dieselbe wie
bei der gefüllten Flamme; der fünfte Wert heißt jetzt `busy` statt `flicker` und bedeutet dasselbe:
0–1, vom Aufrufer weich ein- und ausgeblendet, etwa solange eine Antwort läuft.

### Animation

Solange `busy` über 0 liegt:

- **Glut**: Ein warmer Schein steigt unter der Linie vom Fuß zur Spitze, in 1,2 s mit sanftem Anfahren
  und Abbremsen, dann 0,6 s Ruhe. Er liegt *unter* der Linie: darüber gezeichnet mischte er sich mit
  dem Blau zu Grau, und ein weißer Schein verschwände auf hellen Flächen. Zwei breite, durchscheinende
  Striche ersetzen eine Unschärfe.
- **Zündflamme**: brennt im Mittel 12 % höher, flackert (zwei Frequenzen, leichtes Neigen) und bleibt
  dabei auf ihrem Fuß.
- **Flamme**: wiegt sich kaum merklich (Neigung bis 3,5 %, Höhe bis 3,5 %), der Fuß steht fest.

Bei `busy = 0` steht alles still und `t` wird ignoriert, es braucht also keine Animationsbilder. Pro
Bild wird nichts angelegt: Geometrie, Strichstil und Pinsel liegen bereit, der Glutpinsel verschiebt
nur Start- und Endpunkt seines Verlaufs. Mehrkosten während der Animation: zwei `DrawGeometry`.

Vorschau (Overlay- und Pillengröße bei 100–200 %, hell und dunkel, Animationsstreifen):

```powershell
cmd /c "cargo run -p pilotlight-ui --release --example brand_glyph 2>&1"   # → out\brand_glyph.png
```

Zeilen je Thema: still in allen Größen samt 4-fach-Vergrößerung; Pille bei 175 % mit `busy = 1`,
t = 0 … 1,5 s; dasselbe in Overlay-Größe bei 100 %; groß, während `busy` von 0 auf 1 steigt.

## Dateien

| Datei | Inhalt |
|---|---|
| `pilotlight.svg`, `pilotlight.small.svg` | Quellen, siehe oben |
| `variants/` | andere und verworfene Entwürfe (`<name>.small.svg` = deren kleine Zeichnung), `gallery.png`, `preview.png` |
| `render/` | Werkzeug, das alles unter `out/` und die Vergleiche in `variants/` erzeugt (eigener Cargo-Workspace, `resvg`, kein Clang nötig) |
| `out/pilotlight.ico` | 16, 20, 24, 28, 32, 40, 48, 64 px (32 Bit) und 256 px (PNG). 28 px ist das kleine Symbol (Infobereich) bei 175 % |
| `out/Square44x44Logo.png`, `out/Square150x150Logo.png`, `out/StoreLogo.png` | Paket-Logos, gleiche Größen und Ränder wie bisher |
| `out/preview.png` | alle Größen bis 256 px auf heller und dunkler Taskleiste und Acryl, 16/24/32 px zusätzlich pixelgenau vergrößert |

Neu erzeugen (nach jeder Änderung an einer SVG-Datei):

```powershell
cmd /c "cargo run --release --manifest-path packaging/icon/render/Cargo.toml 2>&1"
Remove-Item -Recurse packaging\icon\render\target   # Platz
```

Entwürfe ausprobieren, ohne `out/` anzufassen (eine `<name>.small.svg` daneben gilt für 16–32 px):

```powershell
cmd /c "cargo run --release --manifest-path packaging/icon/render/Cargo.toml -- --sheet <ordner> <datei.png> 2>&1"
cmd /c "cargo run --release --manifest-path packaging/icon/render/Cargo.toml -- --gallery <ordner> <datei.png> 96 2>&1"
```

## Noch zu tun (nach der Umbenennung)

1. `out/pilotlight.ico` als App-Symbol übernehmen (heute `apps/pilotlight/res/pilotlight.ico`, das auch `pilotlight-app`
   und `pilotlight-setup` einbinden; der Infobereich lädt dasselbe Symbol).
2. Die drei Logos aus `out/` nach `packaging/Assets/` kopieren.
3. `packaging/tools/make-icons.ps1` löschen (es erzeugt das alte Symbol und würde die Dateien
   überschreiben) und die Zeile zu `Assets/` in `packaging/README.md` auf dieses Verzeichnis verweisen.
4. Die drei `draw_sparkle`-Stellen durch `brand::Flame` ersetzen (Pille, Overlay, `pill_demo`). Die
   Pille reicht `self.busy.value` und `self.t` durch; die Drehung des Funkelns (`sparkle_angle`) und
   das Warten auf die Ruhelage entfallen. Bei ausgeschalteten Animationseffekten
   (`anim::animations_enabled()`) `busy = 0` übergeben.

`Square44x44Logo.targetsize-*`-Varianten bringen nur etwas mit einer `resources.pri` (makepri). Das Paket
wird ohne gepackt, Windows nimmt also nur die im Manifest genannte Datei; deshalb gibt es sie hier nicht.
