# Prototyp 4: `openrouter-lens` – Ergebnisse

Stand: 21.12.2026, Snapdragon X Elite, Windows 11 ARM64, Rust 1.100.

## Kurzfassung

- **OpenRouter-Client** (blockierend, `ureq` 3.6 + SChannel, kein Async-Runtime) läuft. Die Modellliste wurde live abgerufen. Streaming, Abbruch, Timeouts und Fehlerfälle sind gegen einen lokalen Mock-Server getestet. Ein echter Chat braucht einen API-Key; die Befehle stehen unten.
- **DeepSeek V4.1 Flash nimmt Bilder** (`text+image`), **V4 Pro ist reiner Text**. Beides ist live bestätigt.
- **Release-Binary 805 KB** (mit WIC-, GDI- und CLI-Code). Prozess nach dem Abruf der Modellliste (~1 MB JSON): **4,2 MB private Bytes** (Spitze) bzw. 17 MB Working Set.
- **Google Lens:** `POST lens.google.com/v3/upload` funktioniert ohne Cookies und ohne Zusatzfelder. Die Antwort ist `303` auf `www.google.com/search?…&udm=26`. **Wichtig:** Ein fremder `Origin` (auch `http://127.0.0.1`) bekommt `403`. `Origin: null` (so senden `file://`-Seiten) wird angenommen.
- Die **Übergabeseite** ist fertig und das Skript per Node-Attrappe geprüft. Den Test im echten Browser macht der Nutzer (Befehle unten).

## 1. OpenRouter

### DeepSeek-Modelle (live aus `/api/v1/models`, 21.12.2026)

Preise in USD pro 1 Mio. Tokens auf Modellebene. Der tatsächlich berechnete Preis hängt vom Anbieter ab, den OpenRouter wählt; `usage.cost` im Stream nennt ihn exakt. Die Endpunktliste für V4.1 Flash zeigt 30 Anbieter mit $0,03–0,58 (Eingabe).

| Modell-ID | Eingabe | $/M ein | $/M aus | Reasoning (Standard) |
|---|---|---:|---:|---|
| `deepseek/deepseek-v4.1-flash` | **Text + Bild** | 0,130 | 0,590 | max/high/low/none (high) |
| `deepseek/deepseek-v4.1-flash-1214` | Text + Bild | 0,034 | 0,600 | max/high/low/none (high) |
| `deepseek/deepseek-v4.1-flash-1017` | Text + Bild | 0,098 | 0,294 | max/high/low/none (high) |
| `…-1214:tee` / `…-1017:tee` | Text + Bild | 0,55 / 0,30 | 1,40 / 1,20 | wie oben |
| `…:batch`-Varianten | Text + Bild | 0,035–0,05 | 0,15–0,20 | nur Batch-API |
| `~deepseek/deepseek-flash-latest` | Text + Bild | 0,034 | 0,600 | Alias → `v4.1-flash-1214` |
| `deepseek/deepseek-v4-flash-vision-exp` | Text + Bild | 0,216 | 0,647 | max/high/low/none (high) |
| `deepseek/deepseek-v4-pro` (0423) | **nur Text** | 0,786 | 1,565 | xhigh/high/none (high) |
| `deepseek/deepseek-v4-pro-0813` | nur Text | 0,660 | 1,980 | max/high/low/none (high) |
| `~deepseek/deepseek-pro-latest` | nur Text | 0,660 | 1,980 | Alias → `v4-pro-0813` |
| `deepseek/deepseek-v4-flash` (0423), `-0731` | nur Text | 0,06–0,09 | 0,18 | ja |
| `deepseek/deepseek-v3.2`, `v3.1`, `r1-0528`, `chat` | nur Text | 0,25–0,50 | 0,38–2,15 | teils |

Alle V4.x-Modelle haben 1 Mio. Tokens Kontext und **Reasoning standardmäßig an (effort high)**. Für die Pille empfiehlt sich `reasoning.effort = "low"` oder `"none"`: Das spart Wartezeit, und Reasoning-Tokens werden als Ausgabe bezahlt. `:tee`-Varianten laufen in einer Trusted Execution Environment, eine Datenschutz-Option gegen Aufpreis. `~…-latest` sind Aliase (`alias_target` im JSON).

**Für die App:** Ob ein Modell Bilder nimmt, steht in `architecture.input_modalities`. Bei reinen Textmodellen bietet die Pille „Bildschirm als Bild“ gar nicht erst an und schickt den OCR-Text.

### Designentscheidungen

**HTTP:** `ureq` 3.6, blockierend auf einem Arbeitsthread. Kein tokio: Das kostet mehr RAM und Binärgröße als alles andere hier zusammen. Im Standard-Build sind 42 Crates, die meisten davon `windows-*` und serde.

**TLS-Vergleich** (Release-Build mit `opt-level="s"`, LTO, strip, panic=abort; Befehl `models --mem`, je 3 Läufe, alle Werte identisch ±0,1 MB):

| Variante | Baut hier? | Binary | Private Bytes nach `/models` | Working Set nach `/models` |
|---|---|---:|---:|---:|
| **native-tls (SChannel)**, Windows-Zertifikatsspeicher | ja | **805 KB** | 4,2 MB (+2,4 ggü. Start) | 17,0 MB (+6,5) |
| rustls + ring | **nein**: `ring` braucht clang für `aarch64-pc-windows-msvc` | – | – | – |
| rustls + RustCrypto (Ersatzmessung, „not for production“) | ja | 1 512 KB | 3,7 MB (+2,0) | 14,7 MB (+4,7) |

→ **Entscheidung: SChannel.** Es baut ohne clang, das Binary ist ~0,7 MB kleiner (die rustls-Ersatzmessung ist fast doppelt so groß), es nutzt die Zertifikate und Proxy-Wurzeln von Windows wie der Browser, und TLS-Updates kommen mit Windows Update. Der Mehrverbrauch von ~0,5 MB privat fällt nur im kurzlebigen `--assist`-Prozess an. Der Großteil des Working-Set-Zuwachses sind geteilte DLL-Seiten (schannel, ncrypt, crypt32). Achtung: Das ureq-Feature `rustls` nutzt seit 3.x **aws-lc-rs**, das ebenfalls clang/cmake braucht; `native-tls` (ohne `-no-default`) bettet zusätzlich die Mozilla-Wurzeln ein. Deshalb `native-tls-no-default` + `RootCerts::PlatformVerifier`.

**gzip (optional, Feature `gzip`):** +49 KB Binary (flate2/miniz_oxide, 6 Crates), RAM unverändert. Die Modellliste schrumpft auf der Leitung von 976 KB auf 87 KB. Empfehlung: in der Client-App einschalten; die Pille braucht es nicht, denn SSE-Streams werden nicht komprimiert.

**Modellliste:** Sie wird direkt vom Socket in typisierte Structs geparst (`serde_json::from_reader` + `BufReader`). Beschreibungen und Benchmarks werden übersprungen, ohne dass sie gespeichert werden. 487 Modelle in ~200 ms.

**Timeouts:** Verbindung 15 s, Antwort-Header 90 s, Leerlauf pro Lesevorgang 90 s (`timeout_per_read`). Keep-Alive-Kommentare setzen ihn zurück, er greift also nur bei toten Verbindungen.

**Datenschutz/Routing** (laut aktueller Doku):
- Standard in jeder Anfrage ist `"provider": {"data_collection": "deny"}`. Dann kommen nur Anbieter in Frage, die Prompts weder speichern noch zum Training nutzen.
- Optional `"zdr": true` (CLI `--zdr`): nur Zero-Data-Retention-Endpunkte. Das kann für manche Modelle zu `404 no endpoints` führen. Wirkt als ODER mit den Kontoeinstellungen unter openrouter.ai/settings/privacy und kann eine kontoweite ZDR-Pflicht nicht abschalten.
- Weitere Felder sind im Struct vorhanden: `allow_fallbacks`, `require_parameters`, `order`, `only`, `ignore`, `sort`.

**Attributions-Header** (generisch, keine Nutzerdaten): `HTTP-Referer: http://localhost/lens-assistant`, `X-OpenRouter-Title` und das ältere `X-Title`: `Lens Assistant (Windows)`, dazu `X-OpenRouter-App-Visibility: hidden` (App erscheint nicht in öffentlichen Rankings). Der Name ist ein Platzhalter bis zum echten App-Namen. `HTTP-Referer` ist laut Doku Pflicht, damit überhaupt eine App-Seite entsteht.

**Usage/Kosten:** Werden laut Doku inzwischen immer automatisch im letzten Chunk vor `[DONE]` gesendet; `usage: {include: true}` ist veraltet. Geparst werden `prompt_tokens`, `completion_tokens`, `cost` (USD), `cached_tokens`, `reasoning_tokens` und `cost_details`.

**Reasoning:** DeepSeek liefert über OpenRouter `delta.reasoning` (String) **und** `delta.reasoning_details[]` mit demselben Text. Der Decoder nimmt den String und fällt nur ohne ihn auf `reasoning.text`/`reasoning.summary` zurück, damit nichts doppelt erscheint. `reasoning.encrypted` wird nur gezählt. `delta.reasoning_content` (DeepSeek-nativ) wird auch verstanden. `reasoning.exclude: true` (CLI `--hide-reasoning`) blendet es aus, bezahlt wird trotzdem.

**Abbruch** (`CancelToken`): `cancel()` setzt ein Flag und ruft `Agent::shutdown()` auf. Das schließt den Socket in beide Richtungen, und das FIN geht sofort an OpenRouter. Laut Doku stoppt ein Verbindungsabbruch das Modell und die Abrechnung bei Anbietern, die das unterstützen. **Gemessener Windows-Haken:** Anders als unter Linux weckt `shutdown()` ein bereits blockierendes `recv()` in einem anderen Thread **nicht** auf (in Python und Rust nachgestellt; `CancelIoEx` hilft auch nicht). Der Arbeitsthread kehrt erst mit dem nächsten Byte vom Server zurück, also beim nächsten Token oder Keep-Alive. Im Mock-Test mit 250 ms Keep-Alive war das nach 157 ms der Fall, und der Server bemerkte den Abbruch im selben Moment. Folge für die App: Die UI wartet nach „Stopp“ nie auf den Thread. Beim Schließen der Pille endet der Prozess ohnehin, und dann ist der Socket sicher zu. Die CLI beendet sich deshalb 2 s nach Strg+C hart.

### SSE-Randfälle (Unit-Tests, alle grün)

`cargo test`: 36 Tests, dazu 1 Netzwerktest mit `--ignored`.
- Chunk-Grenzen **an jeder einzelnen Byte-Position** eines realistischen DeepSeek-Streams, auch mitten in `data:`, im JSON, in Umlauten (ä ö ü ß), im 3-Byte-Gedankenstrich und im 4-Byte-Emoji. Weitere Tests mit 1-, 2-, 3-, 5-, 7-, 13- und 64-Byte-Stücken sowie mit CRLF.
- Ein `\r` am Chunk-Ende, gefolgt von `\n` im nächsten Chunk (auch mit leerem Chunk dazwischen), löst kein vorzeitiges Event aus. Reine `\r`-Zeilenenden, BOM am Anfang.
- Kommentarzeilen (`: OPENROUTER PROCESSING`) kommen als `KeepAlive`, nie als leeres Event.
- `data: [DONE]`. Fehlt die Leerzeile am Stream-Ende, wird das letzte Event trotzdem ausgeliefert.
- Fehler mitten im Stream mit numerischem Code (`{"code":502,…}`, `finish_reason:"error"`) und mit altem String-Code (`"server_error"`). Ein 200-Stream, der nur einen Fehler enthält, gilt **nicht** als Erfolg.
- Der Usage-Chunk wiederholt `finish_reason`; das wird nur einmal gemeldet.
- Ungültiges JSON wird gemeldet (`Malformed`), ist aber nicht fatal. Ungültiges UTF-8 wird zu U+FFFD. Zeilen über 4 MiB werden abgewiesen.
- Mehrzeilige `data:`-Felder, `event:`-Feld.
- Transport gegen Mock-Server mit chunked HTTP in 5-Byte-Stücken: Inhalt, Usage und die gesendeten Header (Bearer, Attribution, `data_collection: deny`).
- Abbruch: vor dem Start und während Keep-Alives.
- Leerlauf-Timeout: Die bis dahin empfangene Teilantwort bleibt erhalten.
- HTTP 401 mit JSON-Fehler. Echter Gegencheck mit einem ungültigen Dummy-Key ergibt `HTTP 401: [401] User not found.`
- Verbindung bricht ohne `[DONE]` ab, das ergibt `Eof`. Fehlender Key schlägt sofort fehl.
- Netzwerktest (`--ignored`): `shutdown()` bricht auch einen TLS-Download (SChannel) ab, nachdem die Puffer geleert sind (131 KB von ~1 MB).

### Bild an das LLM

Für Bilder sorgt WIC (Windows Imaging Component): Es ist in Windows enthalten, braucht keine zusätzliche Crate und nutzt dieselbe Technik wie später Direct2D.
- **Grenzen `ImageLimits::LLM`:** lange Kante ≤ 1920 px, ≤ 2,3 MP, JPEG-Qualität 0,85, Chroma 4:4:4. Begründung: Die Zielbildschirme haben 2880×1800 bei 150–200 % Skalierung. 1920 px entspricht etwa der logischen Auflösung, UI-Text bleibt also auf seiner gedachten 1×-Größe lesbar. 4:4:4 hält dünnen farbigen Text (Links, Syntax-Highlighting) scharf. Kosten sind bei V4.1 Flash kein Thema.
- **Grenzen `ImageLimits::LENS`:** 1600 px, q 0,90, 4:2:0.
- Text steht vor dem Bild in derselben Nachricht, wie OpenRouter es empfiehlt. Bei PNG mit Alpha wird auf Weiß gerechnet, damit transparenter Hintergrund nicht schwarz wird.
- **Messung** (`bench-encode`, synthetisches 2880×1800-BGRA-Bild wie aus der Bildschirmaufnahme): → 1920×1200, **118 KB JPEG (157 KB base64), 40–70 ms**. Mit 4:2:0 wären es 89 KB; q 0,75 → 106 KB, q 0,92 → 135 KB. Echte Screenshots mit viel Text werden größer; nachmessen mit `encode-image`.
- **RAM:** `CreateBitmapFromMemory` hätte den ganzen Frame kopiert (+21 MB Spitze). Stattdessen liest eine eigene `IWICBitmapSource` direkt aus dem Aufnahmepuffer. Damit kostet das Kodieren nur noch **+1,2 MB** über dem Frame.
- Wie viele Tokens ein Bild bei DeepSeek kostet, ist ohne Key unbekannt. Es steht nach dem ersten Lauf in `prompt_tokens`.

## 2. Google Lens

### Verhalten des Endpunkts (direkte Rust-Anfragen, nur synthetisches Testbild, 21.12.2026)

`lens-probe testdata\synthetic_apple.png`; Rohausgabe in `out\lens_probe.txt`.

| Variante | Ergebnis |
|---|---|
| `POST /v3/upload`, nur Feld `encoded_image`, Browser-UA | **303** → `https://www.google.com/search?vsrid=…&vsint=…&udm=26&lns_mode=un&source=lns.web.ukn&vsdim=1600,900&gsessionid=…&lsessionid=…&lns_surface=26&lns_vfs=e` |
| `?hl=de&re=df&st=<ms>&ep=gsbubb` | 303, Ziel zusätzlich mit `hl=de`, `qsubts=<st>`, `source=lns.web.gsbubb` |
| dazu `Origin: null` (so sendet eine `file://`-Seite) | **303** ✔ |
| dazu `Origin: http://127.0.0.1:50000` | **403 Forbidden** ✘ |
| dazu `Origin: https://example.com` | **403 Forbidden** ✘ |
| dazu `vpw/vph` + Feld `processed_image_dimensions` | 303, `vpw/vph` → `biw/bih`. Das Feld ist unnötig, `vsdim` kommt aus dem Bild. |
| Nicht-Browser-User-Agent | 303 (funktioniert auch) |
| GET auf das Ziel ohne Cookies | 200 „Google Search“, braucht JavaScript (nur im Browser sinnvoll) |

Erkenntnisse:
- **Keine Zusatzfelder nötig.** Die Sitzung steckt in der URL (`vsrid`, `gsessionid`, `lsessionid`), Cookies braucht der Upload nicht. Die Ergebnisse liegen inzwischen auf **google.com/search mit `udm=26`** (Lens-Tab der Google-Suche), nicht mehr auf `lens.google.com/search`.
- `hl=de` setzt die Sprache. `st`, `ep` und `vpw`/`vph` sind kosmetisch. Die App sendet `?hl=de&re=df&st=…&ep=gsbubb`.
- **Origin-Prüfung:** Kein Origin oder `null` wird akzeptiert, jeder echte fremde Origin bekommt 403. Davon hängt die Wahl des Übergabewegs ab (siehe unten).

### Übergabe an den Standardbrowser

**Seite** (`lens::handoff_html`): Das JPEG steckt als base64 in der Seite. Das Skript macht daraus ein `File`, legt es per `DataTransfer` in ein `<input type=file name=encoded_image>` und schickt das Formular ab (`POST`, `multipart/form-data`). Weitere Eigenschaften:
- CSP `default-src 'none'`: Die Seite lädt nichts nach. Dazu `no-referrer`.
- Ein `sessionStorage`-Wächter sorgt dafür, dass „Zurück“ von den Ergebnissen nicht erneut hochlädt. Ein `pageshow`-Handler fängt den bfcache ab.
- Hell/Dunkel über `color-scheme` und einen Spinner.
- Geprüft mit Node 24 und DOM-Attrappen: Das erzeugte File ist **byte-identisch** mit dem JPEG, es wird genau einmal abgeschickt, und das Neuladen sendet nicht erneut.

**Standardbrowser finden:** `AssocQueryStringW(ASSOCF_IS_PROTOCOL, ASSOCSTR_COMMAND, "https", "open")` lässt die Shell selbst auflösen. Auf diesem Rechner ergibt das Vivaldi mit `"…\vivaldi.exe" --single-argument %1`. Gestartet wird die exe mit der Vorlage, `%1` wird durch die URL ersetzt (`raw_arg`, keine Neu-Quotierung). Fallback für http(s)-URLs: `ShellExecuteW(url)`.
- **Stolperstein:** Aktuelle Windows-11-Builds speichern die Wahl unter `…\UserChoiceLatest\ProgId`. Der alte Schlüssel `UserChoice` war hier **veraltet**: `.html` zeigte dort `MSEdgeHTM`, die Shell nutzt aber Vivaldi. Wer die Registry selbst liest, öffnet womöglich den falschen Browser. Deshalb `AssocQueryString`, und `.html`-Dateien **nie** per `ShellExecute` öffnen (der `.html`-Handler kann ein anderes Programm sein).

**Weg A – `file://`** (`lens-open … --via file`, Standard):
- Die Datei liegt unter `%TEMP%\lens-assistant\lens-<zufällig>.html` (nur für den Nutzer lesbar). Der https-Handler bekommt die `file:///`-URL, die UTF-8-prozentkodiert ist, damit Umlaute im Nutzernamen funktionieren.
- Chromium (Chrome, Edge, Vivaldi, Brave) und Firefox geben `file://`-Seiten einen opaken Origin, also wird **`Origin: null`** gesendet, und genau das akzeptiert Lens. JavaScript, `DataTransfer` (Chrome ≥ 60, Firefox ≥ 62) und `form.submit()` funktionieren auf `file://`. Firefox' Vorlage lautet `-osint -url "%1"`; das ist nicht getestet, weil hier kein Firefox installiert ist.
- **Risiko:** Verwaltete Browser können `file://` per Richtlinie sperren (`URLBlocklist`).
- **Aufräumen:** Die CLI löscht die Datei nach `--keep-secs` (Standard 20 s). In der App räumt der Dauerprozess mit `lens::cleanup_stale(2 min)` auf, damit sich der `--circle`-Prozess sofort beenden kann.

**Weg B – einmaliger localhost-Server** (`--via server`):
- `127.0.0.1:<zufälliger Port>/<128-Bit-Zufallspfad>`, liefert die Seite genau einmal aus. Danach antwortet er mit 410 bzw. ist geschlossen. Nichts landet auf der Platte, es gibt keine Firewall-Abfrage, weil nur Loopback benutzt wird, und die URL funktioniert in jedem Browser.
- **Problem aus der Messung:** Eine normale localhost-Seite sendet `Origin: http://127.0.0.1:…` und bekäme **403**. Gegenmaßnahme: Der Server liefert `Content-Security-Policy: sandbox allow-scripts allow-forms`. Dadurch bekommt die Seite einen opaken Origin, und der Browser sendet `Origin: null`. Zweite Absicherung: `Referrer-Policy: no-referrer` und `rel=noreferrer`, denn laut Fetch-Spec führt `no-referrer` bei POST ebenfalls zu `Origin: null`.
- **Muss im Browser bestätigt werden.**
- Die Header und die einmalige Auslieferung sind mit curl geprüft (`--no-launch`).

**Cookies/Anmeldung (Theorie, im Browsertest prüfen):** Der POST ist seitenübergreifend, deshalb gehen nur `SameSite=None`-Cookies mit. Das ist egal, weil der Upload keine Cookies braucht. Die 303-Weiterleitung ist eine Top-Level-**GET**-Navigation auf google.com, und dabei werden `Lax`-Cookies (Anmeldung) mitgeschickt. Die Ergebnisse sollten also mit dem eigenen Google-Konto erscheinen.

**Empfehlung:** `file://` als Standard (Origin `null` ist nachgewiesen, und kein Prozess muss warten). Der Server-Modus ist die Alternative ohne Spur auf der Platte. Klappt er im Browsertest, kann er Standard werden. Unverzichtbar ist er, wenn `file://` per Richtlinie gesperrt ist oder der https-Handler keine normale exe ist (Store-Browser).

## So probierst du es aus

Alles in PowerShell, im Ordner `spikes\openrouter-lens`:

```powershell
cargo build --release
$exe = ".\target\release\openrouter-lens.exe"

# Testbilder erzeugen (testdata/ und out/ sind gitignored)
& $exe make-test-image testdata\synthetic_apple.png
& $exe make-test-image testdata\synthetic_screen.png --width 2880 --height 1800

# Modellliste (ohne Key)
& $exe models                 # DeepSeek
& $exe models --filter qwen   # oder --all
& $exe models --mem           # mit RAM-Messung

# Chat (Key nur für diese Sitzung setzen)
$env:OPENROUTER_API_KEY = "sk-or-v1-…"
& $exe chat "Erkläre in zwei Sätzen, was Server-Sent Events sind." --reasoning low
& $exe chat "Was steht auf dem Bild? Antworte kurz." --image testdata\synthetic_screen.png --reasoning low
& $exe chat "Zähle langsam bis 200." --cancel-after 2          # Abbruch testen (oder Strg+C)
& $exe chat "Hallo" --model deepseek/deepseek-v4-pro --zdr      # Pro + nur ZDR-Anbieter
& $exe chat "Hallo" --record out\real_stream.sse                # echten Stream mitschneiden …
& $exe replay out\real_stream.sse                               # … und offline dekodieren
& $exe chat "Test" --image testdata\synthetic_screen.png --dry-run  # Anfrage-JSON ansehen, ohne zu senden

# Google Lens im eigenen Browser
& $exe browser-info                                           # erkannter Standardbrowser + Startbefehl
& $exe open-html out\lens_handoff_test.html                   # fertige Testseite öffnen (vorher: lens-html, s. u.)
& $exe lens-open testdata\synthetic_apple.png --via file      # kompletter Ablauf, Weg A
& $exe lens-open testdata\synthetic_apple.png --via server    # kompletter Ablauf, Weg B
& $exe lens-html testdata\synthetic_apple.png --out out\lens_handoff_test.html  # Seite neu erzeugen
& $exe lens-probe testdata\synthetic_apple.png                # Endpunkt direkt prüfen (wenn Lens sich ändert)

# Bilder / Tests
& $exe bench-encode                       # Kodier-Tempo und RAM wie bei einer Bildschirmaufnahme
cargo test                                # 36 Offline-Tests
cargo test -- --ignored                   # + Netzwerktest TLS-Abbruch
```

**Darauf beim Browsertest achten:**
1. Ein neuer Tab zeigt kurz den Spinner, danach die Google-Ergebnisse (Lens-Tab) zum Apfel bzw. zum Text „Testbild: Apfel“.
2. Bist du angemeldet (Profilbild oben rechts)?
3. „Zurück“ zeigt „Bild wurde bereits gesendet“ und lädt nicht erneut hoch.
4. Bei `--via server` meldet die Konsole „page delivered“. Kommt im Browser **403**, wirkt der Sandbox-Trick in diesem Browser nicht; dann bleibt es bei `file://`.

**Darauf beim ersten echten Chat achten:** Die Zeit bis zum ersten Token, die Zahl der Keep-Alives (steht in der Zusammenfassung), `prompt_tokens` mit und ohne Bild sowie den Anbieter (`[started] … via …`). Am besten einen Mitschnitt mit `--record` als Test-Fixture aufbewahren.

## Stolpersteine

- `ring` (und damit rustls-Standard) braucht auf ARM64-Windows clang. ureq 3.6 nimmt bei `rustls` inzwischen aws-lc-rs (clang + cmake).
- Windows-`shutdown()` weckt kein blockiertes `recv()`. Abbruch deshalb nie synchron abwarten.
- Mitten im Stream kann der Fehlercode eine Zahl oder ein String sein. HTTP 200 heißt nicht Erfolg.
- Lens lehnt jeden echten Origin ab (403). Nur `null`/kein Origin funktioniert.
- `UserChoice` in der Registry kann veraltet sein (`UserChoiceLatest`).
- `CreateBitmapFromMemory` kopiert den ganzen Frame. Deshalb eine eigene `IWICBitmapSource`.
- Die Modellliste ist ~1 MB; nicht als `serde_json::Value` laden. Preise sind Strings, `-1` heißt variabel. Alias-IDs beginnen mit `~`.
- Der Zeitstempel `st` steckt beim Erzeugen fest in der Seite. Bei alten Testseiten ist er veraltet, das ist harmlos.

## Offene Punkte

- **Kein API-Key:** Diese Punkte sind erst mit Key prüfbar:
  - echte DeepSeek-Streams (Feldformen je Anbieter, Keep-Alive-Abstand)
  - Bild-Tokens und tatsächliche Kosten
  - ob `data_collection: deny` bzw. `zdr` für V4.1 Flash genug Anbieter übrig lässt
  - ob OpenRouter das FIN beim Abbruch sofort als Abbruch wertet

  Die Befehle dafür stehen oben.
- **Browsertest** durch den Nutzer (Weg A und B, Anmeldung, Zurück-Taste). Firefox ist ungetestet.
- Der Lens-Endpunkt ist inoffiziell und kann sich ändern. `lens-probe` prüft das in Sekunden nach.
- Feinschliff für die echte App:
  - Bildgrenzen nach den ersten echten Screenshots nachjustieren (Text-Lesbarkeit gegen Größe).
  - Optional ein eigener ureq-`Connector`, der beim Abbruch `closesocket` statt `shutdown` nutzt, falls der Thread sofort frei sein muss.

## Dateien

| Datei | Inhalt | wandert in Phase 1 nach |
|---|---|---|
| `src/sse.rs` | inkrementeller SSE-Decoder (bytebasiert, UTF-8-sicher) | `llm`-Crate |
| `src/chat.rs` | Request-Typen (`provider`, `reasoning`, Bild-Parts), Chunk-Decoder, `StreamEvent`/`StreamSummary` | `llm`-Crate (`LlmProvider`) |
| `src/client.rs` | `OpenRouter` (Modelle, Streaming), `CancelToken`, TLS-Konfiguration, Mock-Server-Tests | `llm`-Crate |
| `src/models.rs` | Modellkatalog, Bildfähigkeit, Preise | `llm`-Crate / Client-App |
| `src/image.rs` | WIC: Skalieren, JPEG/PNG, eigene `IWICBitmapSource` | gemeinsame `capture`/`imaging`-Crate |
| `src/lens.rs` | Upload-URL, Übergabeseite, file://- und localhost-Weg, Standardbrowser, Probe | `circle`-Crate |
| `src/win.rs`, `src/b64.rs` | COM-Guard, RAM-Messung, Zufall; base64 | gemeinsame Hilfs-Crate |
| `src/testimage.rs`, `src/main.rs` | synthetisches GDI-Testbild; Test-CLI | bleibt im Prototyp |
| `testdata/`, `out/` (gitignored) | synthetische Bilder und SSE-Datei, Probe-Ausgaben, Übergabeseite, Modellliste | – |
