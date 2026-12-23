# Lokale KI-Laufzeit (Runtime-API)

Andere Programme des Nutzers (eigene Skripte, Apps, später ein Obsidian-Plugin) können lokale Texterkennung
(PaddleOCR) und Spracherkennung (Parakeet bzw. Whisper) über eine gemeinsame Laufzeit nutzen, statt sie selbst
einzubauen. Alles läuft auf dem Gerät, nichts geht ins Netz.

Protokollversion: **1**. „Circle to Search“, „cts“ und alle Namen unten (Pipe, Registry-Schlüssel, Programme) sind
Arbeitsnamen; sie kommen aus Konstanten in `pilotlight-core` (`crates/core/src/app.rs`).

## Überblick

```
Client ──(Named Pipe \\.\pipe\Pilotlight.Runtime.<SID>, JSON-RPC 2.0, eine Zeile pro Nachricht)──► Laufzeit
   │                                                                                              ├─ Modul ocr
   └─ startet die Laufzeit, wenn die Pipe fehlt                                                    └─ Modul stt
```

- Die Laufzeit ist ein eigenes Produkt und braucht die Apps (Circle to Search, Assistent) nicht. Sie läuft als
  `pilotlight-runtime.exe` oder als `pilotlight.exe --runtime`.
- **Start bei Bedarf:** Fehlt die Pipe, startet der Client die Laufzeit und verbindet sich, sobald die Pipe da ist
  (Kaltstart bis zur ersten Antwort gemessen ~30 ms).
- **Ende ohne Bedarf:** Ohne Clients und ohne geladene Modelle beendet sich die Laufzeit nach etwa 10 s. Im Leerlauf
  kostet sie also keinen Arbeitsspeicher.
- **Eine Instanz:** Eine Sperre (Mutex `Local\Pilotlight.Runtime.<SID>`) sorgt für genau eine Laufzeit pro Benutzer.
  Starten mehrere Clients gleichzeitig eine, beenden sich alle bis auf die erste.
- Die Laufzeit besteht aus **Modulen** (heute `ocr` und `stt`, geplant `embed`, `index`, `wakeword`). Jedes lädt sein
  Modell beim ersten Aufruf und gibt es nach einer eigenen Leerlaufzeit wieder frei (Standard: OCR 60 s,
  Spracherkennung 120 s).

## Starten

Ein Client verbindet sich mit `\\.\pipe\Pilotlight.Runtime.<SID>`. `<SID>` ist die SID des angemeldeten Benutzers
(z. B. `S-1-5-21-…-1001`, siehe `whoami /user`), denn Pipe-Namen gelten rechnerweit: So hat
jeder gleichzeitig angemeldete Benutzer (schneller Benutzerwechsel) seine eigene Laufzeit. Den vollständigen Namen
trägt der Installer auch in die Registry ein (`Pipe`, unten); Clients ohne einfachen Zugriff auf die SID lesen ihn
dort. Schlägt das Verbinden mit „nicht gefunden“ fehl
(`ERROR_FILE_NOT_FOUND`, in Node `ENOENT`), startet er die Laufzeit und versucht es alle 25–50 ms erneut, bis etwa
15 s vergangen sind.

Welches Programm die Laufzeit ist, steht in der Registry des Benutzers:

| | |
|---|---|
| Schlüssel | `HKEY_CURRENT_USER\Software\Pilotlight\Runtime` |
| Wert | `Path` (REG_SZ): vollständiger Pfad zur Programmdatei |
| Wert | `Pipe` (REG_SZ): vollständiger Pipe-Name, z. B. `\\.\pipe\Pilotlight.Runtime.S-1-5-21-…-1001` |
| Aufruf | `"<Path>" --runtime`, ohne Fenster, ohne auf das Ende zu warten |

Der Installer trägt den Wert ein (heute `…\Programs\Pilotlight\pilotlight.exe`) und entfernt ihn beim Deinstallieren.
Der Rust-Client sucht außerdem `PILOTLIGHT_RUNTIME_EXE` (Umgebungsvariable, für Entwicklung) und `pilotlight-runtime.exe` bzw.
`pilotlight.exe` neben dem eigenen Programm.

- Den Prozess losgelöst starten (Node: `spawn(path, ["--runtime"], {detached: true, stdio: "ignore"}).unref()`),
  damit er andere Clients weiter bedienen kann, wenn der startende Client endet.
- Ein doppelter Start schadet nicht: Die zweite Laufzeit wartet bis zu 3 s auf die Sperre und beendet sich, wenn die
  erste weiterläuft.
- Beim Beenden nimmt die Laufzeit zuerst keine Verbindungen mehr an (die Pipe verschwindet), dann gibt sie die
  Sperre frei. Ein Client, der genau dann kommt, startet die nächste Laufzeit; die wartet auf die Sperre. Es geht
  also keine Verbindung verloren. Kam in letzter Sekunde doch noch ein Client an, bleibt die Laufzeit für ihn da.

## Transport

| | |
|---|---|
| Pipe | `\\.\pipe\Pilotlight.Runtime.<SID>` (SID des Benutzers, siehe [Starten](#starten)) |
| Art | Byte-Stream, Duplex |
| Kodierung | UTF-8 |
| Rahmen | eine JSON-Nachricht pro Zeile, abgeschlossen mit `\n` (`\r\n` wird akzeptiert, leere Zeilen ignoriert) |
| Größte Nachricht | 64 MiB pro Zeile (`limits.max_message_bytes` in `runtime.hello`) |
| Gleichzeitige Clients | beliebig viele |

- Sind gerade alle wartenden Instanzen belegt, meldet Windows `ERROR_PIPE_BUSY`. Dann mit `WaitNamedPipe` warten
  und erneut verbinden. Node (`net.connect`) und der Rust-Client tun das selbst. Die Laufzeit hält zwei wartende
  Instanzen offen, damit das selten vorkommt.
- Innerhalb einer Verbindung dürfen mehrere Anfragen gleichzeitig unterwegs sein. Antworten kommen in der Reihenfolge,
  in der sie fertig werden; die `id` ordnet sie zu. `runtime.*` antwortet sofort, auch während eine Erkennung läuft.
  Pro Verbindung sind höchstens 8 Modell-Anfragen gleichzeitig offen.
- Anfragen an dasselbe Modell laufen nacheinander (jedes Modell nutzt schon mehrere Kerne). Die Wartezeit steht in
  `timing_ms.queued`.
- Bricht der Client die Verbindung ab, verwirft die Laufzeit offene Antworten. Eine laufende Spracherkennung hört
  beim nächsten Abschnitt auf.

## Sicherheit

- **Nur der eigene Benutzer.** Die Pipe hat eine Zugriffsliste mit genau einem Eintrag: der SID des angemeldeten
  Benutzers (`D:P(A;;GA;;;<SID>)`). Andere Benutzer, Dienste und Programme mit anderem Konto kommen nicht hinein.
- **Kein Netzwerk.** `PIPE_REJECT_REMOTE_CLIENTS`: Verbindungen von anderen Rechnern (SMB) lehnt Windows ab.
- **Kein Hijacking.** Die Laufzeit legt die Pipe mit `FILE_FLAG_FIRST_PIPE_INSTANCE` an. Hat ein anderes Programm den
  Namen schon belegt, scheitert das, und die Laufzeit beendet sich (Log-Eintrag), statt eine fremde Pipe
  mitzubenutzen. Clients verbinden sich mit `SECURITY_IDENTIFICATION`, damit ein fremder Pipe-Besitzer nicht in ihrem
  Namen handeln kann.
- **Dateipfade** liest die Laufzeit mit den Rechten des Benutzers, also genau die Dateien, die der Client selbst lesen
  könnte. Pfade müssen absolut sein.
- **Keine Inhalte im Log.** Das Log (`%LOCALAPPDATA%\Pilotlight\logs\runtime.log`) enthält Client-Namen, PIDs,
  Methoden und Zeiten, aber keine erkannten Texte, Bilder oder Audiodaten.
- Grenzen gegen versehentliche Überlast: 64 MiB pro Nachricht, 40 Megapixel pro Bild, 256 MB pro Bilddatei,
  60 Minuten Audio.

Pipe-Namen sind rechnerweit; deshalb endet der Name auf die SID des Benutzers. Bei mehreren gleichzeitig angemeldeten
Benutzern hat jeder seine eigene Laufzeit, keiner sieht die Pipe des anderen als „Zugriff verweigert“.

## Module

Ein Modul ist ein Dienst mit eigenem Lebenszyklus:

| Zustand | Bedeutung |
|---|---|
| nicht installiert | Modelle fehlen. Aufrufe enden mit `-32001` und dem Hinweis auf „Modelle“ in der App |
| installiert, eingeschaltet | nutzbar; das Modell lädt beim ersten Aufruf |
| installiert, abgeschaltet | `[runtime.<id>] enabled = false` in den Einstellungen. Modelle und Daten bleiben, Aufrufe enden mit `-32008` |

- **Abschalten** behält Modelle und Daten. **Sauber deinstallieren** löscht alles, was zum Modul gehört: seine
  Modellpakete und seine Datenordner. Was das ist, steht im Manifest (`runtime.modules`). Eine Oberfläche dafür gibt
  es noch nicht.
- Das Manifest jedes Moduls (in `pilotlight-models`, `crates/models/src/modules.rs`): `id`, Name und Beschreibung auf
  Deutsch und Englisch, Methoden und Notifications, die Modellpakete, die ihm gehören (und welche davon mit den
  aktuellen Einstellungen gebraucht werden), seine Datenordner (`%LOCALAPPDATA%\Pilotlight\modules\<id>`) und die
  Standard-Leerlaufzeit. Kein Paket gehört zwei Modulen.
- Programme prüfen damit, ob die Module, die sie brauchen, installiert und eingeschaltet sind (ein Diktat-Plugin
  braucht `stt`, eine semantische Suche später `embed` und `index`, der Assistent optional `wakeword`).
- Die Einstellungen (`%APPDATA%\Pilotlight\config.toml`, Abschnitte `[runtime.ocr]`, `[runtime.stt]` mit
  `enabled` und `idle_s`) liest die Laufzeit bei jeder Modell-Anfrage und jedem `runtime.status` neu; Änderungen
  wirken ohne Neustart. Ein abgeschaltetes Modul gibt sein Modell dann sofort frei.
- Die Schalter gelten für Programme, die die Laufzeit nutzen. Circle to Search und der Assistent laden dieselben
  Modelle heute noch selbst.

## Nachrichten

JSON-RPC 2.0 mit benannten Parametern (Objekt). Stapelanfragen (Arrays) werden nicht unterstützt.

```json
{"jsonrpc":"2.0","id":1,"method":"runtime.status","params":{}}
{"jsonrpc":"2.0","id":1,"result":{ … }}
{"jsonrpc":"2.0","id":2,"error":{"code":-32001,"message":"Das Modul „Spracherkennung“ ist nicht installiert. …","data":{ … }}}
{"jsonrpc":"2.0","method":"stt.segment","params":{ … }}
```

- `id`: Zahl oder Text. Ohne `id` ist es eine Notification; die Laufzeit führt sie aus, antwortet aber nicht (auch
  nicht mit einem Fehler).
- Fehlermeldungen (`message`) und Namen (`name` in `runtime.status`) folgen der Sprache der App (Einstellung
  `general.language`: Deutsch oder Englisch) und können Nutzern direkt gezeigt werden. Programme werten `code` aus,
  der in jeder Sprache gleich bleibt. `runtime.modules` liefert Namen in beiden Sprachen.
- Unbekannte Felder in `params` werden ignoriert. Neue Felder in Antworten können jederzeit dazukommen; Clients
  sollten sie ignorieren.

## Methoden

### `runtime.hello`

Stellt den Client vor (für das Log) und prüft die Protokollversion. Optional, aber empfohlen als erste Anfrage.

| Feld | Typ | |
|---|---|---|
| `client` | Text, optional | Name des Programms, z. B. `"obsidian-semantic-search"` |
| `version` | Text, optional | Version des Programms |
| `protocol` | Zahl, optional | Protokollversion, die der Client spricht. Weicht sie ab: Fehler `-32007` |

```json
{"jsonrpc":"2.0","id":1,"method":"runtime.hello","params":{"client":"mein-skript","version":"1.0","protocol":1}}
```

```json
{"jsonrpc":"2.0","id":1,"result":{
  "runtime":"Circle to Search","version":"0.1.0","protocol":1,
  "modules":{
    "ocr":{"state":"idle","methods":["ocr.recognize"],"notifications":[]},
    "stt":{"state":"loaded","methods":["stt.transcribe"],"notifications":["stt.segment"]}
  },
  "limits":{"max_message_bytes":67108864,"max_image_pixels":40000000,"max_audio_ms":3600000}
}}
```

`modules` listet, was diese Laufzeit kann, mit dem Zustand jedes Moduls (siehe `runtime.status`). Spätere Versionen
ergänzen Module; ein Client prüft, ob das Modul, das er braucht, dabei ist.

### `runtime.status`

Zustand der Laufzeit und ihrer Module. Lädt nichts.

```json
{"jsonrpc":"2.0","id":2,"method":"runtime.status"}
```

```json
{"jsonrpc":"2.0","id":2,"result":{
  "runtime":"Circle to Search","version":"0.1.0","protocol":1,
  "pid":28540,"uptime_ms":17,"clients":1,
  "memory":{"private_bytes":1851392,"working_set":11091968},
  "modules":{
    "ocr":{
      "name":"Texterkennung","state":"idle","installed":true,"enabled":true,"loaded":false,
      "engine":"paddle","active_requests":0,"idle_unload_s":60,"last_load_ms":null,
      "packages":[
        {"id":"ocr","name":"Texterkennung (PP-OCRv5 mobile, lateinisch)","required":true,"state":"complete",
         "size":12876261,"folder":"C:\\Users\\me\\AppData\\Local\\Pilotlight\\models\\ocr","problems":[]}
      ]
    },
    "stt":{
      "name":"Spracherkennung","state":"idle","installed":true,"enabled":true,"loaded":false,
      "engine":"parakeet","active_requests":0,"idle_unload_s":120,"last_load_ms":null,
      "packages":[
        {"id":"vad","name":"Spracherkennung: Silero VAD","required":true,"state":"complete","size":2204103,"folder":"…","problems":[]},
        {"id":"parakeet","name":"Spracherkennung: Parakeet TDT 0.6B v3 (int8)","required":true,"state":"complete",
         "size":660163211,"folder":"…","problems":[]},
        {"id":"whisper","name":"Spracherkennung: Whisper small (q8_0)","required":false,"state":"missing",
         "size":264464607,"folder":"…","problems":["ggml-small-q8_0.bin fehlt"]}
      ]
    }
  }
}}
```

Fehlt ein Paket mit `"required":true`, ist das Modul `not_installed`, und `problem` sagt, was zu tun ist (z. B.
„Das Modul „Spracherkennung“ ist nicht installiert. Die Modelle lassen sich in der App unter „Modelle“
herunterladen.“). Ein Modul, das bereit ist, hat kein Feld `problem`.

`state`:

| Wert | Bedeutung |
|---|---|
| `not_installed` | Modelle fehlen; Aufrufe enden mit `-32001` |
| `disabled` | in den Einstellungen abgeschaltet; Aufrufe enden mit `-32008` |
| `unavailable` | Modelle da, aber das Modul kann nicht laden (z. B. ONNX Runtime fehlt); Aufrufe enden mit `-32002` |
| `idle` | bereit, Modell nicht im Speicher; der nächste Aufruf lädt es |
| `loading` | Modell wird gerade geladen |
| `loaded` | Modell im Speicher |

`memory` sind die privaten Bytes und das Working Set der Laufzeit. `packages` sind alle Modellpakete des Moduls;
`required` sagt, ob es mit den aktuellen Einstellungen gebraucht wird (Spracherkennung: Silero VAD und entweder
Parakeet oder Whisper). `state` meldet `loaded`/`loading` vorrangig: Ein gerade abgeschaltetes Modul kann noch kurz
`loaded` sein.

### `runtime.modules`

Die Manifeste aller Module, auch nicht installierter. Für Programme, die ihre Voraussetzungen prüfen, und für
Installationswerkzeuge.

```json
{"jsonrpc":"2.0","id":5,"method":"runtime.modules"}
```

```json
{"jsonrpc":"2.0","id":5,"result":{"modules":[
  { "id":"ocr", … },
  {
    "id":"stt",
    "name":{"de":"Spracherkennung","en":"Speech recognition"},
    "description":{"de":"Macht aus Aufnahmen Text (Parakeet oder Whisper, Silero VAD), mit Zeitmarken.",
                   "en":"Turns recordings into text (Parakeet or Whisper, Silero VAD), with timestamps."},
    "methods":["stt.transcribe"],"notifications":["stt.segment"],
    "installed":true,"enabled":true,"default_idle_unload_s":120,
    "packages":[ … wie in runtime.status … ],
    "data":["C:\\Users\\…\\Pilotlight\\modules\\stt"]
  }
]}}
```

`data` sind die Ordner, die dem Modul gehören (sie müssen nicht existieren). Beim sauberen Deinstallieren werden sie
zusammen mit den `packages` gelöscht.

### `ocr.recognize`

Texterkennung auf einem Bild. Genau eine Bildquelle:

| Feld | Typ | |
|---|---|---|
| `image.path` | Text | absoluter Pfad zu PNG, JPEG, BMP, GIF, TIFF (alles, was Windows dekodieren kann) |
| `image.png_base64` | Text | Bilddatei in Base64 (PNG, JPEG, …; der Name ist historisch) |
| `image.bgra_base64` | Text | rohe Pixel, 4 Byte pro Pixel in der Reihenfolge B, G, R, A, Zeilen von oben nach unten |
| `image.width`, `image.height` | Zahl | nur bei `bgra_base64`, je 1–16384 |
| `image.stride` | Zahl, optional | Bytes pro Zeile bei `bgra_base64`, Standard `width × 4` |
| `dpi_scale` | Zahl, optional | Skalierung, mit der das Bild aufgenommen wurde (1,0 bei 100 %, 1,5 bei 150 %); 0,5–4, Standard 1 |

Durchsichtige Bereiche werden auf Weiß gelegt. Der Zeichenvorrat (Latein oder alle) folgt den Einstellungen (`[ocr] charset`).

```json
{"jsonrpc":"2.0","id":3,"method":"ocr.recognize","params":{"image":{"path":"C:\\Users\\me\\Bilder\\screenshot.png"}}}
```

```json
{"jsonrpc":"2.0","id":3,"result":{
  "width":900,"height":300,
  "text":"https://docs.beispiel.de/anleitung/schritt-3?lang=de\nfor zeile in\n…",
  "lines":[
    {
      "text":"https://docs.beispiel.de/anleitung/schritt-3?lang=de",
      "confidence":0.992,
      "box":{"x":16.9,"y":4.8,"width":305.0,"height":19.8},
      "quad":[[16.9,4.8],[321.9,4.8],[321.9,24.6],[16.9,24.6]],
      "words":[
        {"text":"https://docs.beispiel.de/anleitung/schritt-3?lang=de","confidence":0.992,
         "box":{"x":18.5,"y":4.8,"width":299.7,"height":19.8},"quad":[[18.5,4.8],[318.2,4.8],[318.2,24.6],[18.5,24.6]]}
      ]
    },
    {
      "text":"for zeile in",
      "confidence":1.0,
      "box":{"x":809.4,"y":1.8,"width":87.5,"height":21.9},
      "quad":[[809.4,1.8],[896.9,1.8],[896.9,23.7],[809.4,23.7]],
      "words":[
        {"text":"for","confidence":1.0,"box":{"x":814.8,"y":1.8,"width":18.1,"height":21.9},"quad":[[814.8,1.8],[833.0,1.8],[833.0,23.7],[814.8,23.7]]},
        …
      ]
    },
    …
  ],
  "timing_ms":{"decode":11,"queued":0,"load":237,"recognize":730}
}}
```

- Koordinaten in Pixeln des übergebenen Bildes, Ursprung oben links, eine Nachkommastelle.
- `quad`: die vier Ecken (oben links, oben rechts, unten rechts, unten links), auch bei schrägem Text. `box`: das
  achsenparallele Rechteck darum.
- `confidence`: 0–1, mittlere Zeichenwahrscheinlichkeit.
- `lines` in Lesereihenfolge; `text` ist sie mit `\n` verbunden.
- `timing_ms.load` ist nur beim Aufruf gesetzt, der das Modell geladen hat, sonst `null`.

### `stt.transcribe`

Spracherkennung auf einer Aufnahme (keine Live-Mikrofonaufnahme). Genau eine Audioquelle:

| Feld | Typ | |
|---|---|---|
| `audio.path` | Text | absoluter Pfad zu einer WAV-Datei (PCM 8–32 Bit oder 32-Bit-Float, beliebige Rate, mono oder mehrkanalig) |
| `audio.wav_base64` | Text | WAV-Datei in Base64 |
| `audio.pcm16_base64` | Text | rohe 16-Bit-Samples (Little Endian, Kanäle verschränkt) |
| `audio.sample_rate` | Zahl | nur bei `pcm16_base64`, 8000–192000 |
| `audio.channels` | Zahl, optional | nur bei `pcm16_base64`, 1–8, Standard 1 |
| `notify` | true/false, optional | Abschnitte schon während der Erkennung als `stt.segment` schicken |

Die Laufzeit mischt auf mono, rechnet auf 16 kHz um, teilt die Aufnahme an Sprechpausen (Silero VAD) und erkennt
jeden Abschnitt. Die Engine folgt den Einstellungen (`[speech] engine`; Standard Parakeet, erkennt die Sprache selbst; Whisper
nur, wenn diese Version es enthält).

```json
{"jsonrpc":"2.0","id":4,"method":"stt.transcribe","params":{"audio":{"path":"C:\\Users\\me\\diktat.wav"},"notify":true}}
```

Während der Erkennung (nur mit `notify: true`), je Abschnitt:

```json
{"jsonrpc":"2.0","method":"stt.segment","params":{"request":4,"index":0,"start_ms":24,"end_ms":4456,
 "text":"Fasse mir bitte den Text auf meinem Bildschirm in drei Sätzen zusammen."}}
```

Ergebnis:

```json
{"jsonrpc":"2.0","id":4,"result":{
  "text":"Fasse mir bitte den Text auf meinem Bildschirm in drei Sätzen zusammen.",
  "segments":[{"start_ms":24,"end_ms":4456,"text":"Fasse mir bitte den Text auf meinem Bildschirm in drei Sätzen zusammen."}],
  "duration_ms":4995,
  "engine":"parakeet",
  "timing_ms":{"decode":10,"queued":0,"load":1388,"transcribe":349}
}}
```

- `request` in `stt.segment` ist die `id` der Anfrage, `index` zählt ab 0. Alle Notifications einer Anfrage kommen
  vor ihrem Ergebnis.
- Zeiten in Millisekunden ab Beginn der Aufnahme.
- Eine Aufnahme ohne Sprache ergibt `"text":""` und keine Abschnitte.

## Fehlercodes

| Code | Name | Bedeutung |
|---|---|---|
| -32700 | Parse error | Zeile ist kein gültiges JSON (`id` ist dann `null`) |
| -32600 | Invalid request | kein Objekt, `jsonrpc` nicht `"2.0"`, `method` fehlt, Stapelanfrage |
| -32601 | Method not found | unbekannte Methode |
| -32602 | Invalid params | Parameter fehlen, haben den falschen Typ oder liegen außerhalb der Grenzen; relativer Pfad |
| -32603 | Internal error | Fehler in der Laufzeit |
| -32001 | Model missing | Modelle des Moduls fehlen. `data`: `{"module":"stt","missing":[{"package":"parakeet","name":"…","problems":["…"]}]}`. Abhilfe: in der App unter „Modelle“ installieren |
| -32002 | Service unavailable | Modul kann nicht laden (z. B. ONNX Runtime fehlt oder ist beschädigt). `data`: `{"module":"ocr"}` |
| -32003 | Invalid input | Datei fehlt oder ist nicht lesbar, Bild/Audio nicht dekodierbar, zu groß oder zu lang |
| -32004 | Message too large | Zeile über 64 MiB; sie wird verworfen (`id` ist `null`), die Verbindung bleibt offen |
| -32005 | Busy | mehr als 8 offene Modell-Anfragen auf dieser Verbindung |
| -32006 | Processing failed | Erkennung ist fehlgeschlagen |
| -32007 | Unsupported protocol | `runtime.hello` mit einer anderen Protokollversion. `data`: `{"protocol":1}` |
| -32008 | Module disabled | Modul ist in den Einstellungen abgeschaltet. `data`: `{"module":"ocr"}` |

## Versionierung

- `protocol` (in `runtime.hello` und `runtime.status`) steigt nur bei inkompatiblen Änderungen: wenn sich Bedeutung
  oder Form bestehender Felder ändert oder Methoden wegfallen.
- Neue Methoden, Module, Notifications und zusätzliche Felder erhöhen die Version nicht. Clients prüfen über
  `modules`, ob etwas da ist, und ignorieren unbekannte Felder.
- Methoden heißen `<modul>.<verb>`. Geplant sind `embed.texts` (Einbettungen) und `index.*` (Ordner indizieren,
  `index.search`) für die semantische Suche sowie ein optionales Weckwort-Modul.

## Beispiel: Node.js (z. B. in einem Obsidian-Plugin)

Obsidian-Plugins laufen auf dem Desktop in Electron und dürfen Nodes `net` und `child_process` verwenden.

```js
const net = require("net");
const readline = require("readline");
const { execFileSync, spawn } = require("child_process");

const REG_KEY = "HKCU\\Software\\Pilotlight\\Runtime";

// Ein Wert, den der Installer unter REG_KEY eingetragen hat ("Path" oder "Pipe").
function registryValue(name) {
  try {
    const out = execFileSync("reg", ["query", REG_KEY, "/v", name], {
      encoding: "utf8",
      stdio: ["ignore", "pipe", "ignore"],
    });
    const m = out.match(new RegExp(`${name}\\s+REG_SZ\\s+(.+)`));
    return m ? m[1].trim() : null;
  } catch {
    return null;
  }
}

// Die Pipe gehört dem angemeldeten Benutzer: Ihr Name endet auf seine SID.
function pipePath() {
  const registered = registryValue("Pipe");
  if (registered) return registered;
  // Ohne Installer (Entwicklerstand): SID selbst ermitteln, Ausgabe "domäne\name","S-1-5-…".
  const csv = execFileSync("whoami", ["/user", "/fo", "csv", "/nh"], { encoding: "utf8" });
  const sid = csv.trim().split(",").pop().replace(/"/g, "");
  return `\\\\.\\pipe\\Pilotlight.Runtime.${sid}`;
}

function openPipe() {
  return new Promise((resolve, reject) => {
    const socket = net.connect(pipePath());
    socket.once("connect", () => resolve(socket));
    socket.once("error", reject);
  });
}

// Verbindet sich; fehlt die Pipe, startet es die Laufzeit und versucht es erneut.
async function connectSocket(timeoutMs = 15000) {
  const deadline = Date.now() + timeoutMs;
  let started = false;
  for (;;) {
    try {
      return await openPipe();
    } catch (e) {
      if (e.code !== "ENOENT" || Date.now() > deadline) throw e;
      if (!started) {
        const exe = registryValue("Path");
        if (!exe) throw new Error("Die lokale KI-Laufzeit ist nicht installiert.");
        spawn(exe, ["--runtime"], { detached: true, stdio: "ignore" }).unref();
        started = true;
      }
      await new Promise((r) => setTimeout(r, 50));
    }
  }
}

async function connectRuntime() {
  const socket = await connectSocket();
  const pending = new Map();
  const listeners = new Map(); // Notification-Name -> Funktion
  let nextId = 1;

  readline.createInterface({ input: socket }).on("line", (line) => {
    const msg = JSON.parse(line);
    if (msg.id === undefined) {
      listeners.get(msg.method)?.(msg.params);
      return;
    }
    const p = pending.get(msg.id);
    if (!p) return;
    pending.delete(msg.id);
    if (msg.error) {
      const err = new Error(msg.error.message);
      err.code = msg.error.code;
      err.data = msg.error.data;
      p.reject(err);
    } else {
      p.resolve(msg.result);
    }
  });
  socket.on("close", () => {
    for (const p of pending.values()) p.reject(new Error("Verbindung zur Laufzeit getrennt."));
    pending.clear();
  });

  const call = (method, params = {}) =>
    new Promise((resolve, reject) => {
      const id = nextId++;
      pending.set(id, { resolve, reject });
      socket.write(JSON.stringify({ jsonrpc: "2.0", id, method, params }) + "\n");
    });
  return { call, on: (m, f) => listeners.set(m, f), close: () => socket.end() };
}

(async () => {
  const rt = await connectRuntime();
  const hello = await rt.call("runtime.hello", { client: "beispiel", version: "1.0", protocol: 1 });
  console.log("Module:", Object.keys(hello.modules));

  const ocr = await rt.call("ocr.recognize", { image: { path: "C:\\Users\\me\\Bilder\\screenshot.png" } });
  console.log(ocr.text);

  rt.on("stt.segment", (s) => console.log(`[${s.start_ms} ms] ${s.text}`));
  try {
    const stt = await rt.call("stt.transcribe", { audio: { path: "C:\\Users\\me\\diktat.wav" }, notify: true });
    console.log(stt.text);
  } catch (e) {
    if (e.code === -32001) console.log("Spracherkennung nicht installiert:", e.message);
    else if (e.code === -32008) console.log("Spracherkennung abgeschaltet:", e.message);
    else throw e;
  }
  rt.close();
})();
```

## Rust

Das Crate `pilotlight-runtime-client` (`crates/runtime-client`) ist ein blockierender Client mit `serde_json` und `windows`
als einzigen Abhängigkeiten. `Client::connect()` startet die Laufzeit bei Bedarf.

```rust
use pilotlight_runtime_client::Client;
use serde_json::json;

let mut rt = Client::connect()?; // Error::NotInstalled, wenn keine Laufzeit gefunden wird
rt.hello("mein-programm")?;
let r = rt.call("ocr.recognize", json!({"image": {"path": r"C:\Users\me\bild.png"}}))?;
println!("{}", r["text"]);
let r = rt.call_with("stt.transcribe", json!({"audio": {"path": r"C:\Users\me\diktat.wav"}, "notify": true}), &mut |n| {
    println!("{}: {}", n.method, n.params["text"]);
})?;
```

`Client::connect_to(pipe, timeout)` verbindet sich ohne zu starten, `Client::connect_or_start(pipe, timeout, start)`
mit eigener Startfunktion.

## Befehlszeile

```powershell
pilotlight-runtime.exe --rpc runtime.status | Out-String
pilotlight.exe --rpc ocr.recognize '{\"image\":{\"path\":\"C:\\Users\\me\\bild.png\"}}' | Out-String
pilotlight.exe --rpc stt.transcribe '@C:\Users\me\anfrage.json' | Out-String
```

- Startet die Laufzeit bei Bedarf und gibt das Ergebnis als JSON aus; Notifications gehen zeilenweise auf stderr.
- Parameter als JSON oder `@Datei` (spart das Maskieren von Anführungszeichen in PowerShell).
- Exit-Code: 0 Ergebnis, 1 JSON-RPC-Fehler (ausgegeben als `{"error":{…}}`), 2 falscher Aufruf, 3 Laufzeit nicht
  erreichbar.
- Beide Programme sind Fensterprogramme; PowerShell wartet nur mit `| Out-String` (oder einer Umleitung) auf das Ende.

## Für Entwickler

- `PILOTLIGHT_RUNTIME_PIPE` überschreibt den Pipe-Namen (Laufzeit, Rust-Client, `--rpc`), `PILOTLIGHT_RUNTIME_EXE` das Programm,
  das der Rust-Client startet. Damit laufen Tests neben einer installierten Laufzeit, ohne sie zu berühren; die
  Sperre hängt am Pipe-Namen.
- `PILOTLIGHT_RUNTIME_GRACE_MS` verkürzt die Wartezeit, bevor sich eine leere Laufzeit beendet.
- Integrationstests: `crates/runtime/tests/runtime.rs` (starten `pilotlight-runtime.exe` auf eigenen Pipes).
