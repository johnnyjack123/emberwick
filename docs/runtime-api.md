# Emberwick Runtime: lokale KI-Laufzeit (Runtime-API)

Andere Programme des Nutzers (eigene Skripte, Apps, später ein Obsidian-Plugin) können lokale Texterkennung
(PaddleOCR), Spracherkennung (Parakeet bzw. Whisper), Einbettungen (EmbeddingGemma 300M bzw. multilingual-e5-small),
eine semantische Suche in Notizordnern und Sprachausgabe (Stimmen von Windows) über eine gemeinsame Laufzeit nutzen,
statt sie selbst einzubauen. Alles läuft auf dem Gerät, nichts geht ins Netz.

Protokollversion: **1**. Alle Namen unten (Pipe, Registry-Schlüssel, Programme) kommen aus Konstanten in
`emberwick-core` (`crates/core/src/app.rs`).

## Überblick

```
Client ──(Named Pipe \\.\pipe\Emberwick.Runtime.<h>, JSON-RPC 2.0, eine Zeile pro Nachricht)──► Laufzeit
   │                                                                                              ├─ Modul ocr
   └─ startet die Laufzeit, wenn die Pipe fehlt                                                    ├─ Modul stt
                                                                                                  ├─ Modul embed
                                                                                                  ├─ Modul index
                                                                                                  ├─ Modul photos
                                                                                                  ├─ Modul tts
                                                                                                  ├─ Modul wakeword
                                                                                                  └─ Modul llm ──► Foundry Local
```

- Die Laufzeit ist ein eigenes Produkt und braucht die Apps von Emberwick (Bildschirmsuche, Assistent) nicht. Sie läuft als
  `emberwick-runtime.exe`; `emberwick.exe --runtime` startet diese und beendet sich (nur ohne sie daneben läuft die
  Laufzeit in `emberwick.exe` selbst).
- **Start bei Bedarf:** Fehlt die Pipe, startet der Client die Laufzeit (als Programm oder über den Link
  `emberwick-runtime:`) und verbindet sich, sobald die Pipe da ist (Kaltstart bis zur ersten Antwort gemessen ~30 ms).
- **Ende ohne Bedarf:** Ohne Clients und ohne geladene Modelle beendet sich die Laufzeit nach etwa 10 s. Im Leerlauf
  kostet sie also keinen Arbeitsspeicher.
- **Eine Instanz:** Eine Sperre (Mutex `Local\Emberwick.Runtime.<h>`, `<h>` wie im [Pipe-Namen](#pipe-name)) sorgt
  für genau eine Laufzeit pro Benutzer.
  Starten mehrere Clients gleichzeitig eine, beenden sich alle bis auf die erste.
- Die Laufzeit besteht aus **Modulen** (`ocr`, `stt`, `embed`, `index`, `photos`, `tts`, `wakeword`, `llm`). Jedes
  lädt sein Modell beim ersten Aufruf und gibt es nach einer eigenen Leerlaufzeit wieder frei (Standard: OCR 60 s,
  Spracherkennung 120 s, Einbettungen 180 s, Suchvektoren 300 s, Sprachausgabe 30 s nach dem Ende des Vorlesens,
  Weckwort 30 s nach dem letzten Abo). Das Sprachmodell (`llm`) hält nicht die Laufzeit, sondern Foundry Local; es
  beendet sich nach 10 Minuten ohne Anfrage ([Sprachmodell](#sprachmodell-llm)).
- **Hintergrundarbeit:** Solange ein Ordner für die semantische Suche freigegeben ist, startet eine geplante Aufgabe
  die Laufzeit alle 15 Minuten (nur am Netzteil), damit sie die Indizes abgleicht; danach beendet sie sich wieder
  ([Semantische Suche](#semantische-suche-index)).

## Starten

Ein Client verbindet sich mit der Pipe des Benutzers, unter dem er läuft (`\\.\pipe\Emberwick.Runtime.<h>`, siehe
[Pipe-Name](#pipe-name)). Schlägt das Verbinden mit „nicht gefunden“ fehl (`ERROR_FILE_NOT_FOUND`, in Node
`ENOENT`), startet er die Laufzeit und versucht es alle 25–50 ms erneut, bis etwa 15 s vergangen sind. Starten kann
er sie auf zwei Wegen:

- **Programm starten** (Rust-Client, Skripte): `"<Path>" --runtime` aus der Registry, unten.
- **Link öffnen** (Clients, die keine Programme starten dürfen, etwa ein Obsidian-Plugin ohne `child_process`):
  `emberwick-runtime:` öffnen, siehe [Start über den Link](#start-über-den-link-emberwick-runtime).

Was der Installer in die Registry des Benutzers einträgt:

| | |
|---|---|
| Schlüssel | `HKEY_CURRENT_USER\Software\Emberwick\Runtime` |
| Wert | `Path` (REG_SZ): vollständiger Pfad zur Programmdatei |
| Wert | `Pipe` (REG_SZ): vollständiger Pipe-Name, z. B. `\\.\pipe\Emberwick.Runtime.754cd07360a89ac4`; derselbe, den ein Client [berechnet](#pipe-name) |
| Aufruf | `"<Path>" --runtime`, ohne Fenster, ohne auf das Ende zu warten |

Der Installer trägt die Werte ein (`…\Programs\Emberwick\emberwick-runtime.exe`; bis 0.1.3 `emberwick.exe`, das
weiterhin an `emberwick-runtime.exe` weiterreicht) und entfernt sie beim Deinstallieren. Der Rust-Client sucht
außerdem `EMBERWICK_RUNTIME_EXE` (Umgebungsvariable, für Entwicklung) und `emberwick-runtime.exe` bzw. `emberwick.exe`
neben dem eigenen Programm.

- Den Prozess losgelöst starten (Node: `spawn(path, ["--runtime"], {detached: true, stdio: "ignore"}).unref()`),
  damit er andere Clients weiter bedienen kann, wenn der startende Client endet.
- Ein doppelter Start schadet nicht: Die zweite Laufzeit wartet bis zu 3 s auf die Sperre und beendet sich, wenn die
  erste weiterläuft.
- Beim Beenden nimmt die Laufzeit zuerst keine Verbindungen mehr an, dann gibt sie die Sperre frei. Dazu belegt sie
  ihre wartenden Instanzen kurz selbst; wer in diesem Moment kommt, bekommt `ERROR_PIPE_BUSY` und wartet wie unter
  [Transport](#transport). Kam in letzter Sekunde doch noch ein Client an, bleibt die Laufzeit für ihn da. Sonst
  schließt sie die Pipe (sie verschwindet), und ein Client, der jetzt kommt oder gewartet hat, startet die nächste
  Laufzeit; die wartet auf die Sperre. Eine Verbindung, die zustande kommt, beantwortet die Laufzeit also immer; es
  geht keine verloren.

### Pipe-Name

```
\\.\pipe\Emberwick.Runtime.<h>
<h> = die ersten 16 Hex-Zeichen (klein) von SHA-256( UTF-8( ascii_klein("<Domäne>\<Benutzer>") ) )
```

- **`<Domäne>\<Benutzer>`** ist das Konto, unter dem der Prozess läuft: `<Computername>\<Kontoname>` bei lokalen und
  Microsoft-Konten, `AzureAD\<Name>` bei Microsoft Entra ID, `<NetBIOS-Domäne>\<Name>` bei Domänenkonten.
  Laufzeit und Rust-Client fragen Windows nach dem Namen der SID ihres Prozesses (`LookupAccountSidW`). Andere
  Clients nehmen die Umgebungsvariablen: `` `${process.env.USERDOMAIN}\\${process.env.USERNAME}` ``. Beides ergibt
  denselben Namen, denn Windows setzt `USERDOMAIN` und `USERNAME` bei der Anmeldung aus demselben Konto; ebenso in
  Prozessen, die die Aufgabenplanung (`--index-sync`) oder ein geöffneter Link starten.
- **`ascii_klein`** ersetzt nur `A`–`Z` durch `a`–`z`; alle anderen Zeichen (`Ö`, `É`, …) bleiben, wie sie sind. Bei
  einer Domänenanmeldung übernimmt Windows in `USERNAME` die Schreibweise der Eingabe, deshalb zählt sie nicht.
  Volle Unicode-Kleinschreibung weicht zwischen Sprachen und Versionen ab (`İ`, `ẞ`); ASCII rechnet jede Sprache
  gleich. In JavaScript: `key.replace(/[A-Z]/g, (c) => c.toLowerCase())`.
- **Ein Hash statt des Namens:** Er ist kurz, enthält kein `\` (in Pipe-Namen verboten) und keine Leerzeichen, und die
  Liste der Pipes, die jeder Benutzer des Rechners lesen kann, zeigt keine Benutzernamen.
- **Eindeutig:** Pipe-Namen gelten rechnerweit. Zwei gleichzeitig angemeldete Benutzer (schneller Benutzerwechsel)
  haben verschiedene Konten, also verschiedene Namen und je eine eigene Laufzeit. Alle Prozesse eines Benutzers
  rechnen denselben Namen, ob mit oder ohne Paket-Identität.
- **Warum die Laufzeit das Token fragt und nicht die Umgebung:** Jeder Prozess erbt seine Umgebung von dem, der ihn
  startet. Nähme die Laufzeit `USERNAME`, könnte ein Client mit geänderter Umgebung eine zweite Laufzeit desselben
  Benutzers unter anderem Namen starten, die mit der ersten auf denselben Daten arbeitet. Das Token kann der
  Startende nicht ändern; Sperre und Pipe bleiben genau einmal pro Benutzer.
- **Wenn etwas fehlt:** Kann Windows die SID nicht benennen (nie beobachtet), nehmen Laufzeit und Rust-Client
  `USERDOMAIN\USERNAME`; fehlt auch eine der beiden Variablen (manche Dienst-Umgebungen), die SID selbst
  (`S-1-5-21-…`, genauso gehasht). Ein Client ohne die Variablen findet die Laufzeit dann über den Registry-Wert
  `Pipe`.
- **Bekannte Abweichung:** Wird ein Konto umbenannt, behalten die Variablen den alten Namen bis zur nächsten
  Anmeldung, die Laufzeit nimmt den neuen. Bis dahin finden Clients, die aus der Umgebung rechnen, die Laufzeit
  nicht.
- **Entwicklung und Tests:** `EMBERWICK_RUNTIME_PIPE` ersetzt den Namen (Name oder ganzer Pfad). Die installierte
  Laufzeit ignoriert alle `EMBERWICK_*`-Variablen.

Testvektoren (Konto → Pipe):

| Konto | Pipe |
|---|---|
| `DESKTOP-ABC123\Jonas` | `\\.\pipe\Emberwick.Runtime.754cd07360a89ac4` |
| `desktop-abc123\JONAS` | `\\.\pipe\Emberwick.Runtime.754cd07360a89ac4` |
| `AzureAD\JörgÖlmann` (Schlüssel `azuread\jörgÖlmann`) | `\\.\pipe\Emberwick.Runtime.11130cd084906963` |
| `CONTOSO\j.doe` | `\\.\pipe\Emberwick.Runtime.a71cbf2098e9dbb7` |

Die Tests von `emberwick-core` (`paths::tests::the_runtime_pipe_belongs_to_the_account`) prüfen dieselben Werte.

### Start über den Link `emberwick-runtime:`

Für Clients, die keine Programme starten dürfen: Sie öffnen den Link `emberwick-runtime:`, und Windows startet die
Laufzeit. In Electron `shell.openExternal("emberwick-runtime:")`; in Obsidian öffnet auch
`window.open("emberwick-runtime:")` den Link über Windows. Der Installer registriert ihn pro Benutzer:

| Schlüssel unter `HKEY_CURRENT_USER\Software\Classes\emberwick-runtime` | Wert |
|---|---|
| (Standard) | `URL:Emberwick Runtime (lokale KI-Laufzeit starten)` bzw. `URL:Emberwick Runtime (start the local AI runtime)` |
| `URL Protocol` | leer (macht den Schlüssel zum Link-Typ) |
| `shell\open\command`, (Standard) | `"<Programmordner>\emberwick-runtime.exe" --runtime`, also derselbe Aufruf wie `Path` |

- **Kein `%1`:** Der Link erreicht das Programm nie. Was hinter `emberwick-runtime:` steht, ist bedeutungslos, und
  ein präparierter Link kann keine Argumente einschleusen. Selbst ein angehängter Link bliebe wirkungslos, denn das
  Programm wertet hinter `--runtime` nichts aus.
- **Harmlos:** Jede Website kann den Link anbieten, und nach der Rückfrage des Browsers öffnet Windows ihn. Er
  startet nur die Laufzeit, genau wie ein Client: Läuft schon eine, beendet sich die neue über die Sperre. Sonst
  wartet sie ohne Fenster, Dialog oder Arbeit auf Clients und beendet sich nach etwa 10 s wieder. Ihr Arbeitsordner
  wird ihr Programmordner, nicht der des Programms, das den Link geöffnet hat.
- **Ablauf im Client:** Den Link nur öffnen, wenn das Verbinden mit `ENOENT` scheitert, und nur einmal pro Versuch;
  dann bis etwa 15 s lang erneut verbinden. Kommt keine Pipe, ist Emberwick nicht installiert oder die Laufzeit
  startet nicht. Ohne Registrierung fragt Windows, mit welcher App es den Link öffnen soll; ob der Installer da war,
  kann ein Client vorher an `%LOCALAPPDATA%\Programs\Emberwick\emberwick.exe` sehen (Standard-Programmordner).
- **Paket-Identität:** Der Link ist ein klassischer Eintrag, kein Teil des Sparse-Pakets; er wirkt mit und ohne
  Paket. Ist das Paket registriert, läuft `emberwick-runtime.exe` als dessen Anwendung `App`, egal wer es startet:
  über den Link also genauso wie über einen Client (`runtime.status` nennt sie unter `identity`; Einzelheiten in
  `packaging/README.md`, „Link für die Laufzeit“).
- Die Deinstallation entfernt den Schlüssel, wenn sein Befehl in den eigenen Programmordner zeigt.

## Transport

| | |
|---|---|
| Pipe | `\\.\pipe\Emberwick.Runtime.<h>` (aus dem Konto des Benutzers, siehe [Pipe-Name](#pipe-name)) |
| Art | Byte-Stream, Duplex |
| Kodierung | UTF-8 |
| Rahmen | eine JSON-Nachricht pro Zeile, abgeschlossen mit `\n` (`\r\n` wird akzeptiert, leere Zeilen ignoriert) |
| Größte Nachricht | 64 MiB pro Zeile (`limits.max_message_bytes` in `runtime.hello`) |
| Gleichzeitige Clients | beliebig viele |

- Sind gerade alle wartenden Instanzen belegt, meldet Windows `ERROR_PIPE_BUSY`. Dann mit `WaitNamedPipe` warten
  und erneut verbinden. Node (`net.connect`) und der Rust-Client tun das selbst. Die Laufzeit hält zwei wartende
  Instanzen offen, damit das selten vorkommt. Scheitert `WaitNamedPipe` mit `ERROR_FILE_NOT_FOUND` (Node meldet dann
  `ENOENT`), hat sich die Laufzeit gerade beendet: weiter wie unter [Starten](#starten).
- Innerhalb einer Verbindung dürfen mehrere Anfragen gleichzeitig unterwegs sein. Antworten kommen in der Reihenfolge,
  in der sie fertig werden; die `id` ordnet sie zu. `runtime.*` antwortet sofort, auch während eine Erkennung läuft.
  Pro Verbindung sind höchstens 8 Modell-Anfragen gleichzeitig offen.
- Anfragen an dasselbe Modell laufen nacheinander (jedes Modell nutzt schon mehrere Kerne). Die Wartezeit steht in
  `timing_ms.queued`.
- Bricht der Client die Verbindung ab, verwirft die Laufzeit offene Antworten. Eine laufende Spracherkennung hört
  beim nächsten Abschnitt auf.

## Sicherheit

- **Nur der eigene Benutzer.** Die Pipe hat eine Zugriffsliste mit genau einem Eintrag: der SID des angemeldeten
  Benutzers. Er ist auch ihr Besitzer, selbst wenn die Laufzeit mit Administratorrechten läuft
  (`O:<SID>D:P(A;;GA;;;<SID>)`). Andere Benutzer, Dienste und Programme mit anderem Konto kommen nicht hinein.
- **Kein Netzwerk.** `PIPE_REJECT_REMOTE_CLIENTS`: Verbindungen von anderen Rechnern (SMB) lehnt Windows ab.
- **Kein Hijacking.** Die Laufzeit legt die Pipe mit `FILE_FLAG_FIRST_PIPE_INSTANCE` an. Hat ein anderes Programm den
  Namen schon belegt, scheitert das, und die Laufzeit beendet sich (Log-Eintrag), statt eine fremde Pipe
  mitzubenutzen. Clients verbinden sich mit `SECURITY_IDENTIFICATION`, damit ein fremder Pipe-Besitzer nicht in ihrem
  Namen handeln kann. Der Rust-Client prüft nach dem Verbinden außerdem den Besitzer der Pipe
  (`GetSecurityInfo`, `OWNER_SECURITY_INFORMATION`): Gehört sie nicht dem eigenen Benutzer, trennt er und meldet
  „Ein fremdes Programm belegt den Namen der lokalen KI-Laufzeit“. Den Benutzer als Besitzer eintragen kann nur er
  selbst oder ein Administrator.
- **Dateipfade** liest die Laufzeit mit den Rechten des Benutzers, also genau die Dateien, die der Client selbst lesen
  könnte. Pfade müssen absolut sein.
- **Keine Inhalte im Log.** Das Log (`%LOCALAPPDATA%\Emberwick\logs\runtime.log`) enthält Client-Namen, PIDs,
  Programmpfade, Methoden, Ordnerpfade und Zeiten, aber keine erkannten Texte, Bilder, Audiodaten, Notizinhalte oder
  Suchanfragen.
- **Ordner nur mit Zustimmung.** Die semantische Suche liest nur Ordner, die der Nutzer einem Programm freigegeben hat
  ([Freigaben und Zustimmung](#freigaben-und-zustimmung)). Auch darin liest sie nie, was der Dateischutz (fsguard)
  sperrt (`.env`, `.env.*`, `*.key`, `*.pem`, `*.pfx`, `*.p12`, `.git`), keine versteckten Ordner (`.obsidian`,
  `.trash`, alles mit Punkt am Anfang) und folgt keinen Verknüpfungen oder Junctions. Sie schreibt nie in den Ordner.
- Grenzen gegen versehentliche Überlast: 64 MiB pro Nachricht, 40 Megapixel pro Bild, 256 MB pro Bilddatei,
  60 Minuten Audio.

**Der Pipe-Name ist keine Sicherheitsgrenze, und er war es nie.** Jeder Benutzer des Rechners kann ihn ausrechnen
(Konto oder SID sind kein Geheimnis: SIDs stehen etwa in der Profilliste der Registry) und eine Pipe dieses Namens
anlegen, solange sie frei ist. Was schützt, sind die Zugriffsliste, `FILE_FLAG_FIRST_PIPE_INSTANCE` und die Prüfungen
der Clients oben. Der Name sorgt nur für Eindeutigkeit: Pipe-Namen gelten rechnerweit, und bei mehreren gleichzeitig
angemeldeten Benutzern hat jeder seine eigene Laufzeit; keiner sieht die Pipe des anderen als „Zugriff verweigert“.
Der Wechsel von der SID zum Hash des Kontos ändert nur, wie Clients den Namen finden. Ein Client, der
den Besitzer nicht prüfen kann (Node ohne natives Modul), verlässt sich darauf, dass kein anderer gleichzeitig
angemeldeter Benutzer den Namen vorher belegt hat; das war mit der SID im Namen genauso.

## Module

Ein Modul ist ein Dienst mit eigenem Lebenszyklus:

| Zustand | Bedeutung |
|---|---|
| nicht installiert | Modelle fehlen. Aufrufe enden mit `-32001` und dem Hinweis auf die Seite „Modelle“ von „Emberwick Runtime“ |
| installiert, eingeschaltet | nutzbar; das Modell lädt beim ersten Aufruf |
| installiert, abgeschaltet | `[runtime.<id>] enabled = false` in den Einstellungen. Modelle und Daten bleiben, Aufrufe enden mit `-32008` |

- **Abschalten** behält Modelle und Daten. **Sauber deinstallieren** löscht alles, was zum Modul gehört: seine
  Modellpakete und seine Datenordner. Was das ist, steht im Manifest (`runtime.modules`). Beides macht die
  Laufzeit-Verwaltung („Emberwick Runtime“ im Startmenü, Seite „Module“); ihre Seite „Modelle“ lädt Pakete mit
  SHA-256-Prüfung und wählt das Einbettungsmodell.
- Das Manifest jedes Moduls (in `emberwick-models`, `crates/models/src/modules.rs`): `id`, Name und Beschreibung auf
  Deutsch und Englisch, Methoden und Notifications, die Modellpakete, die ihm gehören (und welche davon mit den
  aktuellen Einstellungen gebraucht werden), Pakete anderer Module, die es mitnutzt (`uses`, z. B. `vad` beim
  Weckwort; Deinstallieren lässt sie liegen), seine Datenordner (`%LOCALAPPDATA%\Emberwick\modules\<id>`) und die
  Standard-Leerlaufzeit. Kein Paket gehört zwei Modulen.
- Programme prüfen damit, ob die Module, die sie brauchen, installiert und eingeschaltet sind (ein Diktat-Plugin
  braucht `stt`, eine semantische Suche `embed` und `index`, eine Fotosuche `photos` und `index`, ein Chat-Plugin
  `llm`, der Assistent optional `wakeword`).
- Die Einstellungen (`%APPDATA%\Emberwick\config.toml`, Abschnitte `[runtime.ocr]`, `[runtime.stt]`,
  `[runtime.embed]` (dazu `model = "gemma"` oder `"e5"`), `[runtime.index]` (dazu `speed = "eco"` oder `"fast"`),
  `[runtime.photos]`, `[runtime.tts]`, `[runtime.wakeword]` und `[runtime.llm]` (`idle_s` dort in ganzen Minuten),
  jeweils mit `enabled` und `idle_s`) liest die
  Laufzeit bei jeder Modell-Anfrage und jedem `runtime.status` neu; Änderungen wirken ohne Neustart. Ein
  abgeschaltetes Modul gibt sein Modell dann sofort frei.
- `speed` bestimmt, wie neue Notizen und Fotos eingelesen werden (immer nur am Netzteil): `eco` (Standard) rechnet
  mit zwei Threads im EcoQoS-Modus von Windows. `fast` bittet Windows um hohe Priorität (HighQoS; ohne sie hält
  Windows die fensterlose Laufzeit auf den Effizienzkernen) und nutzt alle Kerne bis auf zwei: Notizen bettet es
  zu mehreren gleichzeitig ein, jede auf einem Kern mit einer eigenen Sitzung des Modells (je 80 MB bei Gemma,
  130 MB bei e5, zusammen höchstens 1 GB und ein Viertel des freien Arbeitsspeichers; nur während des Abgleichs
  und mit mindestens vier Abschnitten je Sitzung), Fotos mit so vielen Threads, bis zu vier gleichzeitig
  dekodiert. Gemessen etwa viermal so schnell wie `eco`. Die Modelle für Notizen und Fotos laden beim Wechsel
  neu, die Vektoren bleiben.
- Die Schalter gelten für alle Programme. Bildschirmsuche und Assistent laden dieselben Modelle zwar selbst,
  beachten `[runtime.ocr]` und `[runtime.stt]` aber ebenso und zeigen sonst einen Hinweis mit dem Weg in die
  Verwaltung (`emberwick-runtime-manager --page ocr` bzw. `--page stt`). Das Sprachmodell lässt der Assistent wie
  jedes Programm von der Laufzeit starten (`llm.endpoint`); ist `[runtime.llm]` aus, zeigt er den Hinweis mit
  `--page sprachmodell`.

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
  "runtime":"Emberwick Runtime","version":"0.1.0","protocol":1,
  "modules":{
    "ocr":{"state":"idle","methods":["ocr.recognize"],"notifications":[]},
    "stt":{"state":"loaded","methods":["stt.transcribe"],"notifications":["stt.segment"]},
    "tts":{"state":"idle","methods":["tts.voices","tts.speak", …],"notifications":["tts.segment","tts.done"]},
    "llm":{"state":"idle","methods":["llm.endpoint"],"notifications":["llm.progress"]}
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
  "runtime":"Emberwick Runtime","version":"0.1.0","protocol":1,
  "pid":28540,"uptime_ms":17,"clients":1,
  "programs":[
    {"name":"Emberwick","exe":"C:\\…\\Emberwick\\emberwick.exe","dir":"C:\\…\\Emberwick",
     "modules":["wakeword","tts"],"last_ms":1766580000123,"connected":true}
  ],
  "memory":{"private_bytes":1851392,"working_set":11091968},
  "identity":"Emberwick.App_ka8g0gt6d0c2y!App",
  "modules":{
    "ocr":{
      "name":"Texterkennung","state":"idle","installed":true,"enabled":true,"loaded":false,
      "engine":"paddle","active_requests":0,"idle_unload_s":60,"last_load_ms":null,
      "packages":[
        {"id":"ocr","name":"Texterkennung (PP-OCRv5 mobile, lateinisch)","required":true,"requires":[],
         "state":"complete","size":12876261,"folder":"C:\\Users\\me\\AppData\\Local\\Emberwick\\models\\ocr","problems":[]}
      ]
    },
    "stt":{
      "name":"Spracherkennung","state":"idle","installed":true,"enabled":true,"loaded":false,
      "engine":"parakeet","active_requests":0,"idle_unload_s":120,"last_load_ms":null,
      "packages":[
        {"id":"vad","name":"Spracherkennung: Silero VAD","required":true,"requires":[],"state":"complete",
         "size":2204103,"folder":"…","problems":[]},
        {"id":"parakeet","name":"Spracherkennung: Parakeet TDT 0.6B v3 (int8)","required":true,"requires":["vad"],
         "state":"complete","size":660163211,"folder":"…","problems":[]},
        {"id":"whisper","name":"Spracherkennung: Whisper small (q8_0)","required":false,"requires":["vad"],
         "state":"missing","size":264464607,"folder":"…","problems":["ggml-small-q8_0.bin fehlt"]}
      ]
    }
  }
}}
```

Fehlt ein Paket mit `"required":true`, ist das Modul `not_installed`, und `problem` sagt, was zu tun ist (z. B.
„Das Modul „Spracherkennung“ ist nicht installiert. Die Modelle lassen sich in Emberwick Runtime unter „Modelle“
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

`programs` sagt, welche Programme seit dem Start der Laufzeit welche Module aufgerufen haben, das zuletzt genutzte
zuerst; abgelehnte Aufrufe zählen mit. Ein Programm ist wie bei den Freigaben sein Name aus `runtime.hello` mit dem
Ordner seiner Programmdatei. `last_ms` ist die Unix-Zeit des letzten Aufrufs, `connected`, ob es gerade verbunden ist.
Die Liste steht nur im Speicher und beginnt mit jedem Start der Laufzeit leer; Methoden `runtime.*` zählen nicht.

Das Sprachmodell hat eine eigene Form, denn sein Modell hält Foundry Local:

```json
"llm":{"name":"Sprachmodell","state":"running","enabled":true,"server":"foundry-local",
       "base_url":"http://127.0.0.1:5273/v1","running":true,"idle_unload_s":600}
```

`state` ist hier `disabled`, `idle` (Foundry Local läuft nicht) oder `running` (es läuft; ob es das Modell geladen
hat, sagt erst `llm.endpoint`). `runtime.status` fragt dafür nur, ob der Port antwortet, und startet nichts.

`memory` sind die privaten Bytes und das Working Set der Laufzeit. `identity` ist die Anwendung des Sparse-Pakets, als
die sie läuft (`null` ohne registriertes Paket); für sie gilt der Mikrofon-Schalter des Pakets in Windows.
`packages` sind alle Modellpakete des Moduls;
`required` sagt, ob es mit den aktuellen Einstellungen gebraucht wird (Spracherkennung: Silero VAD und entweder
Parakeet oder Whisper). `requires` nennt die Pakete, ohne die ein Paket nicht läuft: Parakeet, Whisper und das Weckwort
brauchen Silero VAD (`vad`), die Stimmen je Sprache den gemeinsamen Audio-Decoder (`tts-pocket-mimi`). Ein
Installationswerkzeug lädt sie zuerst und entfernt sie erst mit dem letzten Paket, das sie braucht. `state` meldet
`loaded`/`loading` vorrangig: Ein gerade abgeschaltetes Modul kann noch kurz `loaded` sein.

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
    "data":["C:\\Users\\…\\Emberwick\\modules\\stt"]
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

### `embed.texts`

Einbettungen (Vektoren) für Texte, z. B. für eine eigene Suche oder zum Vergleichen. Das Modell folgt den
Einstellungen (`[runtime.embed] model`: `gemma` = EmbeddingGemma 300M, 768 Dimensionen, genauer; `e5` =
multilingual-e5-small, 384 Dimensionen, schneller). Die Präfixe, die das Modell erwartet, setzt die Laufzeit selbst.

| Feld | Typ | |
|---|---|---|
| `texts` | Liste von Texten | 1–256 Texte, je höchstens 16 384 Zeichen (längere werden gekürzt) |
| `kind` | Text, optional | `document` (Standard) oder `query` (Suchanfrage) |
| `titles` | Liste von Texten, optional | Titel je Text (nur `document`; gleich viele wie `texts`) |
| `dims` | Zahl, optional | kürzere Vektoren (Gemma: 768, 512, 256, 128; e5: 384) |
| `format` | Text, optional | `int8` (Standard) oder `f32` |

```json
{"jsonrpc":"2.0","id":6,"method":"embed.texts","params":{"texts":["Wie backe ich Brot?"],"kind":"query","format":"f32"}}
```

```json
{"jsonrpc":"2.0","id":6,"result":{
  "model":"EmbeddingGemma 300M","dims":768,"format":"f32",
  "vectors":[[0.0123,-0.0456, …]],"truncated":[false],
  "timing_ms":{"queued":0,"load":1450,"embed":38}
}}
```

- Die Vektoren haben die Länge 1; das Skalarprodukt ist die Kosinus-Ähnlichkeit.
- `int8`: je Vektor ganze Zahlen von −127 bis 127 und in `scales` ein Faktor (Wert ≈ Zahl × Faktor).
- `truncated`: Der Text war länger, als das Modell liest (Gemma 2048, e5 512 Token), und wurde abgeschnitten.
- Vektoren verschiedener Modelle sind nicht vergleichbar; `model` sagt, welches gerechnet hat.

## Sprachausgabe (`tts`)

Liest Markdown oder Text vor, über den Standard-Lautsprecher oder in eine WAV-Datei. Es gibt zwei Arten von
Stimmen:

- **Eigene Stimmen** (Pocket TTS von Kyutai, lokal mit ONNX Runtime): george, vera, caro_davy und bill_boerst, je
  Sprache ein Paket (`tts-pocket-de`, `tts-pocket-en`) und dazu der gemeinsame Audio-Decoder (`tts-pocket-mimi`).
  Ids `pocket:de-DE:george`, `pocket:en-US:george`. Sie sind die Standardstimmen, sobald ihre Pakete da sind.
  Welche Sprachen geladen werden sollen, steht in `[runtime] languages` (Laufzeit-Verwaltung › Modelle ›
  Sprachen). Geladen wird eine Sprache, sobald ein Satz in ihr kommt: rund 250 MB für eine, rund 400 MB für
  beide; nach `idle_s` ist der Speicher wieder frei. Abspielen und WAV-Dateien teilen sich die geladenen
  Stimmen; eine Datei wird zwischen zwei Sätzen der laufenden Ausgabe berechnet.
- **Stimmen von Windows** (OneCore: z. B. Katja, Hedda, Stefan, Zira, David): immer da, ohne Download. Sie
  sprechen, wenn keine eigene Stimme installiert oder gewählt ist.

Das Modul braucht deshalb keine Modellpakete und ist immer installiert. Die Laufzeit zerlegt den Text in Sätze, Listenpunkte und Tabellenzeilen,
macht Zahlen, Daten, Einheiten, Abkürzungen und Adressen sprechbar („am 3. Oktober“, „21,5 °C“, „z. B.“,
`https://example.com/x` → „example punkt com“), lässt Emoji weg und sagt statt eines Codeblocks „Das Codebeispiel
steht im Text.“ Von Tabellen liest sie die ersten fünf Zeilen.

**Sprache je Satz:** Ohne `lang` und `voice` erkennt die Laufzeit die Sprache jedes Satzes (deutsch oder
englisch, an häufigen Wörtern und Buchstabenfolgen). Kurze Sätze, die das nicht verraten („OK.“, „Emberwick
Runtime installieren.“), behalten die Sprache davor. Wechselt eine Antwort die Sprache, liest jeder Satz die Stimme
seiner Sprache: die aus `voices`, sonst bei eigenen Stimmen dieselbe wie in der anderen Sprache (george bleibt
george), sonst die automatische. Fehlt für eine Sprache jede Stimme, liest die der anderen Sprache. `lang` oder
`voice` legen die Sprache für die ganze Ausgabe fest.

**Welche Stimme spricht:** Die Laufzeit hat dafür keine Einstellung. Ein Programm schickt die Stimmen, die sein
Nutzer gewählt hat, mit jeder Anfrage (`voices`, eine je Sprache). Ohne Angabe wählt die Laufzeit automatisch: die
erste eigene Stimme der Sprache (george), sonst die Standardstimme von Windows. So hört jedes Programm ohne eigene
Wahl dasselbe, und die Wahl eines Programms gilt nur für seine Ausgaben.

Es spricht immer nur eine Stimme: Ausgaben aller Clients stellen sich hintereinander an. Eine Ausgabe
(„Utterance“, Id `u<Zahl>`) gehört der Verbindung, die sie gestartet hat. Nur diese bekommt ihre Notifications und
darf sie ergänzen oder stoppen; schließt die Verbindung, endet die Ausgabe.

### `tts.voices`

| Feld | Typ | |
|---|---|---|
| `lang` | `"de"`/`"en"`, optional | nur Stimmen dieser Sprache |

```json
{"jsonrpc":"2.0","id":5,"result":{
  "voices":[{"id":"pocket:de-DE:george","name":"George","language":"de-DE","gender":"male","engine":"pocket"},
            {"id":"onecore:de-DE:Katja","name":"Katja","language":"de-DE","gender":"female","engine":"onecore"}, …],
  "defaults":{"de":"pocket:de-DE:george","en":"pocket:en-US:george"}
}}
```

`defaults` ist die Stimme, die ohne `voice` und `voices` spricht: george, wenn das Paket der Sprache installiert ist,
sonst die Standardstimme von Windows für diese Sprache, sonst eine bevorzugte (Katja, Zira). `null`, wenn für die
Sprache keine Stimme installiert ist (Windows-Einstellungen › Zeit und Sprache › Sprache: Sprachpaket mit
„Sprachausgabe“).

### `tts.speak`

| Feld | Typ | |
|---|---|---|
| `text` | Text | Markdown (Standard) oder Text; darf leer sein, wenn mit `tts.append` mehr folgt |
| `format` | `"markdown"`/`"text"`, optional | `text`: keine Markdown-Auszeichnung, nur Absätze und Sätze |
| `lang` | `"auto"`/`"de"`/`"en"`, optional | Standard `auto`: am Text erkannt, sonst die Sprache der App |
| `voices` | Objekt, optional | Eine Stimme je Sprache: `{"de": id, "en": id}`, Ids aus `tts.voices`. Die Sprache wird weiter Satz für Satz erkannt, jeder Satz liest die Stimme seiner Sprache. Fehlt eine Sprache, ist sie `null` oder leer, wählt die Laufzeit automatisch. Eine Stimme, die nicht (mehr) installiert ist, gilt als nicht angegeben (die `tts.segment` nennen, wer liest); eine Stimme der falschen Sprache ergibt `-32602`. Andere Schlüssel werden übergangen |
| `voice` | Text, optional | Stimmen-Id aus `tts.voices`; legt auch die Sprache fest und gilt vor `voices`. Unbekannt: `-32602` |
| `rate` | Zahl 0,5–2, optional | Sprechtempo, Standard 1. Eigene Stimmen werden zeitgestreckt (WSOLA), die Tonhöhe bleibt |
| `volume` | Zahl 0–1, optional | Standard 1 (die Systemlautstärke gilt zusätzlich) |
| `final` | true/false, optional | Standard `true`. `false`: weiterer Text folgt mit `tts.append` |
| `queue` | true/false, optional | Standard `false`: ersetzt laufende Ausgaben dieser Verbindung (sie enden mit `replaced`). `true`: stellt sich an |
| `output` | `"play"` oder `{"path": …}`, optional | Standard `play`. Mit absolutem Pfad auf `.wav`: schreibt eine WAV-Datei (16 Bit mono), spielt nichts; braucht `final: true` |

Abspielen antwortet sofort mit der Id; das Vorlesen läuft danach und meldet sich mit Notifications:

```json
{"jsonrpc":"2.0","id":6,"method":"tts.speak","params":{"text":"## Wetter\n\nMorgen wird es 9 °C. ","final":false,
 "voices":{"de":"onecore:de-DE:Katja","en":"pocket:en-US:george"},"rate":1.1}}
{"jsonrpc":"2.0","id":6,"result":{"utterance":"u3","load_ms":2}}
{"jsonrpc":"2.0","method":"tts.segment","params":{"utterance":"u3","index":0,"text":"Wetter.","lang":"de",
 "voice":"onecore:de-DE:Katja","start_ms":0,"duration_ms":810}}
{"jsonrpc":"2.0","method":"tts.done","params":{"utterance":"u3","reason":"end"}}
```

- `tts.segment` kommt, wenn ein Abschnitt zu klingen beginnt. `text` ist, was gesprochen wird (nach der
  Aufbereitung), `lang` und `voice` sagen, wer ihn spricht, `start_ms` die Position in der Ausgabe, `duration_ms`
  seine Länge samt Pause danach. Wer mitliest, kann damit den Satz hervorheben. Eigene Stimmen beginnen zu
  sprechen, bevor der Satz fertig berechnet ist (Blöcke zu 80 ms); dann ist `duration_ms` `null`.
- `tts.done` kommt genau einmal je Ausgabe. `reason`: `end` (fertig), `stopped` (`tts.stop` oder Verbindung zu),
  `replaced` (eine neue Ausgabe ohne `queue`), `error` (dann mit `error`, z. B. keine Stimme für die Sprache).
- Gestreamt (`final: false`) beginnt das Vorlesen mit dem ersten vollständigen Satz, während der Rest noch
  entsteht. Ohne `lang` wird die Sprache Satz für Satz erkannt.
- In eine Datei antwortet `tts.speak` erst, wenn sie geschrieben ist:

```json
{"jsonrpc":"2.0","id":7,"result":{"path":"C:\\Users\\me\\antwort.wav","duration_ms":4210,"sample_rate":24000,
 "lang":"de","voice":"pocket:de-DE:george","segments":[{"text":"…","lang":"de","voice":"pocket:de-DE:george",
 "start_ms":0,"duration_ms":1830}, …]}}
```

`lang` und `voice` des Ergebnisses sind die des ersten Abschnitts. Sprechen Abschnitte mit verschiedenen
Abtastraten (eigene Stimmen 24 kHz, Windows 22,05 kHz), wird auf die des ersten umgerechnet.

**Herkunft und Nutzung der eigenen Stimmen.** Pocket TTS stammt von Kyutai (Manu Orsini, Simon Rouard, Gabriel
De Marmiesse, Václav Volhejn, Neil Zeghidour, Alexandre Défossez) und steht unter CC BY 4.0
(`kyutai/pocket-tts-without-voice-cloning`); die Stimmen george und vera kommen aus VCTK (CC BY 4.0), caro_davy
und bill_boerst aus Voice-Zero/LibriVox (CC0). Die Pakete enthalten die umgewandelten Modelle mit `NOTICE.md`
(was geändert wurde) und dem Lizenztext.

Zur Information: Die Modellkarte von Kyutai
([huggingface.co/kyutai/pocket-tts-without-voice-cloning](https://huggingface.co/kyutai/pocket-tts-without-voice-cloning),
Abschnitt „Prohibited use“) verlangt, dass die Nutzung alle geltenden Gesetze einhält, und nennt als untersagt
unter anderem: Stimmen ohne ausdrückliche und rechtmäßige Einwilligung nachzuahmen oder zu klonen; Falsch- und
Desinformation oder Täuschung (etwa Fake News, betrügerische Anrufe); rechtswidrige, schädliche, verleumderische,
beleidigende, belästigende, diskriminierende, hasserfüllte oder die Privatsphäre verletzende Inhalte. Kyutai lehnt
jede Haftung für Nutzung ab, die dem nicht entspricht. Die Laufzeit klont keine Stimmen; sie spricht nur mit den
mitgelieferten.

### `tts.append`, `tts.stop`, `tts.pause`, `tts.resume`

| Methode | Felder | Ergebnis |
|---|---|---|
| `tts.append` | `utterance`, `text`, `final` (Standard `false`), `voices` (optional, wie bei `tts.speak`: gilt ab dem nächsten noch nicht berechneten Satz) | `{"utterance":"u3"}`; `-32003`, wenn die Ausgabe schon zu Ende ist oder nicht dieser Verbindung gehört |
| `tts.stop` | `utterance`, optional; ohne: alle Ausgaben dieser Verbindung | `{"stopped":1}` |
| `tts.pause` / `tts.resume` | – | `{"paused":true}` bzw. `false`; hält die Stimme an (nur, wenn diese Verbindung etwas vorliest) |

Stoppen und Anhalten blenden in 15 ms aus statt hart abzuschneiden. SSML und gestreamtes Audio zum Client
(`tts.chunk`) gibt es noch nicht.

## Weckwort (`wakeword`)

Hört auf Phrasen, die der Nutzer je dreimal aufgenommen hat („Hallo Rechner“), und meldet sie den Programmen, denen
er sie freigegeben hat. Erkannt wird nur auf dem Rechner, ohne vortrainierte Wörter: Die Laufzeit vergleicht die
Merkmale des Mikrofons mit denen der Aufnahmen (Query by Example mit den Merkmalsmodellen von openWakeWord und
Dynamic Time Warping), aber erst, wenn Silero VAD Sprache hört. Das Modul braucht das Paket `wakeword`
(openWakeWord 0.5.1, Apache-2.0, 2,4 MB) und nutzt `vad` aus der Spracherkennung mit; beim Deinstallieren bleibt
`vad`.

**Wem was gehört:** Die Weckwörter gehören dem **Nutzer**, nicht einem Programm. Jedes hat eine Kennung (`id`,
16 Hex-Zeichen), seinen Namen (so geschrieben, wie es aufgenommen wurde), eigene Aufnahmen, eine eigene
Empfindlichkeit und eine eigene Statistik. Ein neues Weckwort aufnehmen kann jedes Programm; neu aufnehmen, die
Empfindlichkeit ändern, testen und löschen darf nur das Programm, mit dem es aufgenommen wurde (Name und
Programmordner wie bei den Freigaben, siehe „Freigaben und Zustimmung“), und die Laufzeit-Verwaltung. Von den
übrigen Weckwörtern sieht ein Programm nur Kennung und Namen (`wakeword.phrases`). Phrasen werden verglichen ohne
Groß- und Kleinschreibung und überzählige Leerzeichen; jede gibt es nur einmal.

**Zwei Zustimmungen je Programm und Weckwort:**

1. `wakeword.notify`: Das Programm erfährt, wann der Nutzer das Weckwort sagt (`wakeword.detected`). Ohne sie gibt
   es kein Abo.
2. `wakeword.audio`: Das Programm bekommt mit `wakeword.take_audio`, was der Nutzer direkt danach sagt (höchstens
   10 s Ton ab dem Ende des Weckworts).

Beide holt die Laufzeit-Verwaltung ein wie eine Ordnerfreigabe, jede mit eigenem Dialog, nacheinander. Die zweite
sagt ausdrücklich, dass das Programm bekommt, was der Nutzer als Nächstes sagt. So schleicht sich keine von beiden
mit der anderen ein. Die Verwaltung zeigt auf der Seite „Weckwort“ je Weckwort, welche Programme was dürfen und ob
sie gerade zuhören, und widerruft jede Zustimmung einzeln. Sie selbst braucht keine Zustimmung.

**Der Assistent** von Emberwick nutzt das wie jedes andere Programm, ohne Abkürzung: Schaltet der Nutzer auf der
Seite „Assistent“ der App „Weckwort verwenden“ ein und wählt ein Weckwort, fragt die App mit
`wakeword.request {"id": …, "audio": true}` nach beiden Zustimmungen für das Programm `Emberwick`. App und
Hintergrundprozess (`emberwick-app.exe`, `emberwick.exe`) liegen im selben Ordner und gelten als ein Programm, genau
wie bei den Ordnerfreigaben. Der Hintergrundprozess abonniert danach mit `"ask": false`; fehlt die Zustimmung, wartet
er auf die nächste Änderung der Einstellungen, statt beim Anmelden einen Dialog zu öffnen, den niemand ausgelöst hat.

**Mehrere Weckwörter:** Jedes wird für sich erkannt, mit einem Vergleich je Weckwort, gleich wie viele Programme es
abonniert haben; die Erkennung geht an alle. Versehentliche Auslösungen addieren sich deshalb ungefähr je Weckwort,
und die Rechenlast steigt je Weckwort ein wenig. Klingt ein neues Weckwort wie ein vorhandenes, warnt
`wakeword.add_samples` (`similar`): Sagt der Nutzer das eine, kann das andere mit auslösen.

**Wann zugehört wird:** nur, solange ein Abo besteht, und nur, wenn

- die Sitzung entsperrt und der Bildschirm an ist,
- kein anderes Programm das Mikrofon nutzt (laut den Datenschutzeinstellungen von Windows; die Laufzeit pausiert,
  bis es wieder frei ist),
- keine Verbindung pausiert hat (`wakeword.pause`, z. B. solange der Assistent offen ist),
- mit `only_on_ac` der Rechner am Netzteil hängt.

Sonst ist das Mikrofon zu; die Laufzeit prüft die Bedingungen alle 2 s und meldet Wechsel mit `wakeword.state`.

**Windows-Mikrofon:** Desktop-Programme fragt Windows nicht, bevor sie das Mikrofon öffnen; sperren die Schalter unter
Einstellungen › Datenschutz und Sicherheit › Mikrofon den Zugriff, schlägt das Öffnen fehl. Die Laufzeit liest die
Schalter vor dem Öffnen (nur lesend, `emberwick_core::privacy`) und erkennt die Sperre auch am Fehler beim Öffnen.
Dann meldet sie `wakeword.state` `error` mit `reason: "microphone_denied"`, `message` sagt, welcher Schalter aus ist,
und `blocker` nennt ihn, wenn er bekannt ist: `policy` (Gruppenrichtlinie), `device` („Zugriff auf das Mikrofon“ für
das Gerät), `apps` („Apps den Zugriff auf das Mikrofon erlauben“), `app` (der Schalter des Programms in der Liste),
`desktop_apps` („Desktop-Apps den Zugriff auf das Mikrofon erlauben“). Fehlt `blocker`, kam die Sperre erst beim
Öffnen ans Licht. Die Laufzeit versucht es alle 10 s erneut und meldet `listening`, sobald der Nutzer den Zugriff
erlaubt. Ein Programm zeigt dann einen Knopf, der `ms-settings:privacy-microphone` öffnet. Die Laufzeit ändert die
Schalter nie. `runtime.status` meldet den Zustand auch ohne Abo (siehe unten).
Solange sie zuhört, zeigt Windows das Mikrofon-Symbol in der Taskleiste, und unter Einstellungen › Datenschutz ›
Mikrofon steht `emberwick-runtime.exe` als Programm, das gerade zuhört. Programme, die das Weckwort nutzen, sollen
das dem Nutzer sagen. Das Abo hält die Laufzeit am Leben (kein Beenden nach 10 s), die Modelle bleiben geladen.

**Datenschutz:** Audio verlässt die Laufzeit nur über `wakeword.take_audio`, nur mit der Zustimmung `wakeword.audio`,
nur für eine eigene Erkennung, einmal, innerhalb von 10 s und erst ab dem Ende des Weckworts. Gespeichert werden die
Merkmale der Aufnahmen mit den Zustimmungen (`modules\wakeword\enrollments.json`) und ein Protokoll der Auslösungen
ohne Audio (`modules\wakeword\triggers.jsonl`: Zeit, Kennung und Name des Weckworts, Programme, Sicherheit; 90 Tage,
höchstens 5000 Zeilen). Abschalten behält beides; Deinstallieren löscht Modelle, Aufnahmen, Zustimmungen und
Protokoll. Die Phrase sollte nicht zu kurz sein: Unter 8 Lauten löst sie öfter versehentlich aus, unter 6 sehr oft
(`wakeword.check`).

**Aufnahmen von früher:** `enrollments.json` der Version 1 (Aufnahmen je Programm) schreibt die Laufzeit beim ersten
Laden um (Version 2): Jede Phrase wird ein Weckwort des Nutzers, gibt es sie bei mehreren Programmen, mit den
jüngsten Aufnahmen. Aufgenommen hat es das Programm von damals, die Empfindlichkeit ist `normal`, und es gibt **keine
Zustimmungen**: Jedes Programm, auch der Assistent, fragt einmal neu. Die Kennung leitet sich aus der Phrase ab, ein
zweites Umschreiben ergibt dieselbe.

### `wakeword.check`

| Feld | Typ | |
|---|---|---|
| `phrase` | Text, 1–64 Zeichen | |

```json
{"jsonrpc":"2.0","id":1,"result":{"phrase":"Hey Pille","normalized":"hey pille","phones":6,"length":"short",
 "warnings":["short"],"message":"Eher kurz: Längere Phrasen lösen seltener versehentlich aus."}}
```

`length`: `good` (ab 8 Lauten), `short`, `too_short` (unter 6). `warnings` enthält zusätzlich `single_word`.
Die Laute schätzt eine einfache Regel aus den Buchstaben (Doppellaute wie „ei“, „sch“ zählen einmal).

### `wakeword.phrases`

Ohne Felder. Alle Weckwörter des Nutzers mit dem, was dieses Programm damit darf:

```json
{"jsonrpc":"2.0","id":2,"result":{"phrases":[
  {"id":"5c1f0a9e3d2b7c41","phrase":"Hey Pilo","editable":true,"consents":{"notify":true,"audio":true},
   "details":{"sensitivity":"normal","threshold":0.5,"takes":3,"speech_ms":[820,790,860],"created_ms":…}},
  {"id":"a90e44c1b2d35f60","phrase":"Hallo Notizbuch","editable":false,"consents":{"notify":false,"audio":false}}]}}
```

`editable`: Dieses Programm hat es aufgenommen (oder ist die Verwaltung); nur dann kommen `details` mit.

### `wakeword.add_samples`

| Feld | Typ | |
|---|---|---|
| `phrase` | Text | ein neues Weckwort, oder eines, das dieses Programm ändern darf |
| `id` | Text, statt `phrase` | ein vorhandenes neu aufnehmen; Name und Kennung bleiben |
| `samples` | Liste von 1–5 Audio-Objekten | wie `audio` bei `stt.transcribe` (`path`, `wav_base64` oder `pcm16_base64` mit `sample_rate`), je höchstens 10 s |
| `replace` | true/false, optional | Standard `true`: ersetzt frühere Aufnahmen; `false` ergänzt (höchstens 5) |
| `sensitivity` | `"sensitive"`/`"normal"`/`"strict"`, optional | Standard bei neuen `normal` |
| `dry_run` | true/false, optional | nur prüfen, nichts speichern (für die Rückmeldung nach jeder Aufnahme) |

```json
{"jsonrpc":"2.0","id":3,"result":{"id":"5c1f0a9e3d2b7c41","phrase":"Hey Kilo","stored":3,"check":{…},
 "takes":[{"ok":true,"speech_ms":820,"frames":14,"warnings":[],"messages":[]},
          {"ok":true,"speech_ms":790,"frames":13,"warnings":["quiet"],"messages":["Sehr leise: näher ans Mikrofon gehen."]},
          {"ok":true,"speech_ms":860,"frames":14,"warnings":[],"messages":[]}],
 "similar":[{"id":"…","phrase":"Hey Pilo","similarity":0.77}],
 "similar_message":"Klingt ähnlich wie „Hey Pilo“. Beide werden getrennt erkannt: …","details":{…}}}
```

- Probleme (`ok: false`, `problem`): `no_speech`, `too_short` (unter 0,3 s Sprache), `too_long` (über 3,5 s).
  Warnungen: `clipped`, `quiet`, `different` (klingt anders als die übrigen; ab drei Aufnahmen).
- `similar`: andere Weckwörter, die ähnlich klingen, das ähnlichste zuerst. Verglichen werden die Aufnahmen beider:
  der Mittelwert der besten Übereinstimmung, mit der der Detektor des einen die Aufnahmen des anderen fände, in beide
  Richtungen, der höhere Wert. Ab 0,45 (die Schwelle von `sensitive`) gilt es als ähnlich. Gemessen mit sechs
  Stimmen: „Hey Jarvis“ und „Hey Pilo“ 0,34–0,44; Paare, die sich in einem Laut unterscheiden („Hey Pilo“, „Hey
  Kilo“, „Pillow“; „Hey Jarvis“, „Hey Travis“), 0,5–0,83. Auch bei `dry_run`, damit die Warnung vor dem Speichern
  kommt. Gespeichert wird trotzdem.
- Gespeichert wird nur, wenn alle Aufnahmen brauchbar sind; sonst `-32003` mit dem Bericht in `data`. Ein Weckwort,
  das ein anderes Programm aufgenommen hat, ergibt `-32009`.
- Ein neues Weckwort hat keine Zustimmungen, auch nicht für das Programm, das es aufgenommen hat.
- Laufende Abos des Weckworts nutzen die neuen Aufnahmen sofort.

### `wakeword.update`, `wakeword.delete`

| Methode | Felder | Ergebnis |
|---|---|---|
| `wakeword.update` | `id`, `sensitivity` | `{"id":…,"details":{…}}`; laufende Abos nutzen die neue Schwelle sofort |
| `wakeword.delete` | `id` | `{"deleted":1,"id":…}`; mit den Aufnahmen gehen alle Zustimmungen; Abos enden mit `wakeword.state` `stopped`, `reason: "deleted"` |

Nur für das Programm, das es aufgenommen hat, und die Verwaltung; sonst `-32009`.

### `wakeword.request`

| Feld | Typ | |
|---|---|---|
| `id` | Text | das Weckwort |
| `audio` | true/false, optional | auch nach dem Ton danach fragen |

Fragt den Nutzer nach dem, was diesem Programm fehlt (erst `wakeword.notify`, dann `wakeword.audio`), ohne schon
zuzuhören, etwa wenn der Nutzer ein Weckwort in den Einstellungen eines Programms einschaltet. Wartet, solange der
Nutzer entscheidet (je Dialog höchstens 2 Minuten):

```json
{"jsonrpc":"2.0","id":4,"result":{"id":"5c1f0a9e3d2b7c41","phrase":"Hey Pilo","consents":{"notify":true,"audio":false}}}
```

Lehnt der Nutzer die erste ab: `-32010` (bzw. `-32011`, `-32012`). Lehnt er nur den Ton ab, steht das in
`consents.audio`; das Programm kann das Weckwort trotzdem abonnieren.

### `wakeword.subscribe`, `wakeword.unsubscribe`

| Feld | Typ | |
|---|---|---|
| `id` | Text | das Weckwort (`phrase` mit dem Text geht auch); unbekannt: `-32014` |
| `audio` | true/false, optional | auch nach dem Ton fragen (wie `wakeword.request`) |
| `ask` | true/false, optional | Standard `true`: fehlende Zustimmungen erfragen. `false`: nie fragen; ohne `wakeword.notify` dann `-32009` |
| `only_on_ac` | true/false, optional | nur am Netzteil zuhören |
| `test` | true/false, optional | Testmodus, nur für das Programm, das das Weckwort ändern darf, und auch nur mit `wakeword.notify`: `wakeword.score` laufend; solange ein Test läuft, melden andere Abos keine Erkennungen (der Assistent öffnet sich nicht, während der Nutzer übt) |

Die Schwelle folgt der Empfindlichkeit des Weckworts: 0,45 / 0,5 / 0,55 für `sensitive` / `normal` / `strict`.

```json
{"jsonrpc":"2.0","id":5,"result":{"subscription":1,"id":"5c1f0a9e3d2b7c41","phrase":"Hey Pilo","threshold":0.5,
 "sensitivity":"normal","consents":{"notify":true,"audio":true},"listening":{"state":"listening","reason":null}}}
{"jsonrpc":"2.0","method":"wakeword.detected","params":{"subscription":1,"detection":"5f0c…","id":"5c1f0a9e3d2b7c41",
 "phrase":"Hey Pilo","confidence":0.62,"time_ms":1766580000123,"word_start_ms":1766580000123,
 "word_end_ms":1766580000123,"latency_ms":140,"test":false}}
```

- `wakeword.detected`: `confidence` 0–1 (1 − mittlerer Abstand des besten Pfads) im Moment des Auslösens. Die
  Erkennung meldet sich, sobald die Ähnlichkeit die Schwelle überschreitet, oft noch während der letzten Silbe;
  `confidence` liegt deshalb meist knapp über der Schwelle. `word_start_ms`/`word_end_ms` sind die Unix-Zeit des
  erkannten Weckworts (das Ende, wie es im Moment der Meldung geschätzt wird), `latency_ms` die Zeit von dort bis zur
  Meldung. Nach einer Erkennung ruht dasselbe Abo 2 s.
- `wakeword.state`: `{"subscription":1,"state":"listening"|"paused"|"stopped"|"error","reason":…,"message":…}`;
  `reason` bei `paused`: `paused` (eine Verbindung pausiert), `locked`, `screen_off`, `microphone_busy`, `battery`;
  bei `stopped`: `revoked` (Zustimmung widerrufen), `deleted` (Weckwort gelöscht); bei `error`:
  `microphone_denied` (Windows sperrt das Mikrofon, dazu `blocker`, siehe „Windows-Mikrofon“), sonst `null`.

  ```json
  {"jsonrpc":"2.0","method":"wakeword.state","params":{"subscription":1,"state":"error","reason":"microphone_denied",
   "blocker":"app","message":"Emberwick ist in der Liste der Apps ausgeschaltet (Windows-Einstellungen › …)."}}
  ```

- In `runtime.status` steht unter `modules.wakeword.listening` derselbe Zustand ohne `subscription`, dazu
  `subscriptions`, `paused_by` und, wenn die Laufzeit vom Mikrofon aufnimmt, `microphone`: was die Schalter von
  Windows für die Laufzeit erlauben, `{"access":"allowed"|"ask"|"blocked","blocker":…}` (`ask`: Windows fragt beim
  ersten Öffnen). So zeigt ein Programm die Sperre, bevor der Nutzer das Weckwort einschaltet.
- `wakeword.score` (nur `test`): `{"subscription":1,"confidence":0.31,"gate":true,"level":0.4}` alle 80 ms, solange
  Sprache zu hören ist, sonst alle 400 ms; `level` ist der Pegel 0–1.
- `wakeword.unsubscribe {subscription?}` beendet ein oder alle Abos dieser Verbindung (`{"removed":1}`); eine
  geschlossene Verbindung beendet ihre Abos von selbst.

### `wakeword.pause`, `wakeword.resume`

Ohne Felder (`wakeword.pause` optional `ms`); Ergebnis `{"paused":true}` bzw. `false`. Eine Pause gehört der
Verbindung, die sie setzt, und gilt für alle Abos aller Programme, bis sie `wakeword.resume` ruft, `ms` vergangen
sind oder die Verbindung schließt. Der Assistent pausiert so, solange er offen ist und selbst zuhört.

### `wakeword.take_audio`

| Feld | Typ | |
|---|---|---|
| `detection` | Text, optional | Standard: die jüngste Erkennung dieses Programms |
| `max_ms` | 100–10000, optional | höchstens so viel nach dem Ende des Weckworts |

```json
{"jsonrpc":"2.0","id":6,"result":{"detection":"5f0c…","id":"5c1f0a9e3d2b7c41","phrase":"Hey Pilo",
 "pcm16_base64":"…","sample_rate":16000,"channels":1,"start_ms":…,"end_ms":…,"word_start_ms":…,"word_end_ms":…}}
```

Liefert, was das Mikrofon **ab dem Ende des Weckworts** bis jetzt aufgenommen hat (der Anfang des Satzes danach),
einmal je Erkennung und nur in den ersten 10 s; danach `-32014`. Ohne die Zustimmung `wakeword.audio`: `-32009`
(gefragt wird hier nie). `start_ms` ist das Ende des Weckworts, `word_end_ms` dasselbe.

Wo das Weckwort endet, bestimmt die Laufzeit genauer, als die Meldung es kann: Der Pfad des Vergleichs zeigt, welche
Stelle des Mikrofons dem Ende der Aufnahmen entspricht, und der Detektor verfolgt ihn nach der Meldung noch 400 ms
weiter und nimmt die Stelle mit der höchsten Übereinstimmung. `take_audio` wartet darauf höchstens 0,8 s. Gemessen
auf synthetischen Strömen (sechs Stimmen, Befehl 150 ms nach dem Weckwort): Abweichung vom wahren Ende im Median
+22 ms („Hey Jarvis“) bzw. +32 ms („Hey Pilo“), 80 % zwischen −50 und +95 ms, nie mehr als 150 ms; die erste
Schätzung allein lag im Median 160–200 ms zu früh und hätte das Ende des Weckworts mitgegeben. Was dennoch davon im
Transkript landet, schneidet das Programm selbst ab: `emberwick_runtime_client::wakeword::strip_phrase` entfernt die
Phrase am Anfang ohne Rücksicht auf Groß- und Kleinschreibung, Satzzeichen und kleine Verschreiber.

Der Assistent holt den Ton, sobald sein eigenes Mikrofon läuft, und verwirft den überlappenden Teil anhand von
`end_ms`.

### `wakeword.feedback`, `wakeword.stats`

| Methode | Felder | Ergebnis |
|---|---|---|
| `wakeword.feedback` | `detection`, `false_trigger` (Standard `true`) | `{"recorded":true}`; für die Statistik, z. B. wenn der Assistent ohne Eingabe geschlossen wurde |
| `wakeword.stats` | `id`, `days` 1–90 (Standard 7) | `{"phrase":"5c1f…","detections":4,"false_triggers":1,"period_days":7,"days":[{"date":"2026-12-24","detections":4,"false_triggers":1,"mean_confidence":0.58}]}` |

Die Statistik zählt die Auslösungen des Weckworts für alle Programme zusammen. Sehen darf sie das Programm, das es
aufgenommen hat, jedes mit der Zustimmung `wakeword.notify` und die Verwaltung.

## Semantische Suche (`index`)

Die Laufzeit hält für Ordner mit Notizen (z. B. einen Obsidian-Tresor) einen Suchindex und findet Notizen nach
Bedeutung, nicht nur nach Wörtern; für Fotoordner findet sie Fotos nach dem, was sie zeigen
([Fotos](#fotos-modul-photos)). Ein Ordner wird einmal indexiert, auch wenn mehrere Programme ihn nutzen; jedes
Programm sieht nur die Ordner, die ihm freigegeben sind, und darin nur, wofür sie ihm freigegeben sind: Notizen,
Fotos oder beides. Jede Art braucht ihre eigene Zustimmung.

- **Was gelesen wird:** `.md`, `.markdown` und `.txt` bis 2 MB, in allen Unterordnern. Nie: versteckte Einträge
  (Name beginnt mit `.`, also `.obsidian`, `.trash`, `.git`), was der Dateischutz sperrt (`.env`, `*.key`, …),
  Verknüpfungen und Junctions. Die Laufzeit schreibt nie in den Ordner.
- **Aufteilung:** Jede Notiz wird in Abschnitte von etwa 256 Token geschnitten, mit ihrem Überschriftenpfad
  (`Reisen › Norwegen`); Titel aus dem Front Matter (`title:`) oder dem Dateinamen, `tags:` werden mitgespeichert.
- **Speicher:** eine SQLite-Datenbank je Ordner unter `%LOCALAPPDATA%\Emberwick\index\<index>.db`, die Freigaben in
  `index\folders.json`. Die Vektoren (int8) liegen während einer Suche im Arbeitsspeicher und werden nach der
  Leerlaufzeit des Moduls `index` freigegeben.
- **Abgleich ohne Dateiwächter:** Solange mindestens ein Ordner freigegeben ist, startet eine geplante Aufgabe
  (Aufgabenplanung, Ordner `\Emberwick`, „Index Sync <SID>“) alle 15 Minuten `<Laufzeit> --index-sync`, nur am
  Netzteil. Ein Abgleich liest nur die Verzeichniseinträge (Zeit, Größe). Gelöschte und umbenannte Notizen verlassen
  den Index sofort, auch im Akkubetrieb. Neue und geänderte Notizen werden nur am Netzteil gelesen und eingebettet,
  mit zwei Threads im Effizienzmodus (EcoQoS) oder, mit `speed = "fast"`, auf allen Kernen bis auf zwei
  ([Module](#module)); ein unterbrochener Abgleich macht beim nächsten Mal weiter. Danach
  gibt die Laufzeit das Modell frei und beendet sich. `index.sync` startet einen Abgleich sofort.
- **Eine Suche gleicht nie vorher ab.** Jedes Ergebnis nennt den Zeitpunkt des letzten vollständigen Abgleichs
  (`synced_at`). Notizen, die seitdem gelöscht wurden, lässt die Suche weg.
- Mit dem letzten freigegebenen Ordner verschwindet die geplante Aufgabe; das Deinstallieren entfernt sie ebenfalls.

### Fotos (Modul `photos`)

Fotos liegen im selben Index wie Notizen (gleiche Ordner, Freigaben, Datenbank, Abgleich und `index.search`), aber
in eigenen Tabellen: Ihre Vektoren kommen aus einem anderen Modell (SigLIP 2 B/16-224, 768 Dimensionen, 4 Bit) und
sind mit denen der Notizen nicht vergleichbar.

- **Was gelesen wird:** `jpg`, `jpeg`, `jpe`, `jfif`, `png`, `heic`, `heif`, `hif`, `avif`, `webp`, `jxl`, `tif`,
  `tiff`, `bmp`, `gif` und RAW (`dng`, `cr2`, `cr3`, `nef`, `arw`, `raf`, `orf`, `rw2`, `pef`, `srw` und weitere), mit
  den Decodern von Windows (WIC). HEIC braucht die „HEVC-Videoerweiterungen“, RAW die „Raw-Bilderweiterung“ und JPEG
  XL die „JPEG XL-Bilderweiterung“ aus dem Microsoft Store; fehlt ein Decoder, wird das Foto übersprungen und gezählt
  (`skipped.heic_codec` bzw. `skipped.codec`) und beim nächsten Abgleich erneut versucht, sobald Windows es lesen
  kann. Bilder unter 64 Pixeln Seitenlänge (`too_small`) und kaputte Dateien (`unreadable`) werden übersprungen.
  Die EXIF-Ausrichtung wird angewandt, RAW-Fotos über ihre eingebettete Vorschau gelesen. Die Laufzeit öffnet Fotos
  nur lesend und schreibt nie hinein.
- **Gespeichert je Foto:** der Vektor (int8), Schlagwörter, Breite und Höhe, Aufnahmezeit (`taken`, EXIF) und Kamera.
  Schlagwörter kommen aus einem festen Wortschatz von 242 Begriffen auf Deutsch und Englisch: Ein Foto bekommt die
  bis zu zehn Begriffe mit Kosinus ≥ 0,08 zu seinem Bildvektor; ab 0,09 werden sie angezeigt und sind über `keyword`
  durchsuchbar (Deutsch und Englisch). Die Vektoren der Begriffe berechnet die Laufzeit einmal mit dem Textturm (rund
  eine halbe Minute) und legt sie unter `modules\photos\tags-<hash>.bin` ab.
- **Abgleich:** derselbe wie für Notizen (geplante Aufgabe, nur am Netzteil, zwei Threads und EcoQoS oder schnell,
  unterbrechbar).
  Fotos erkennt er an Größe und Änderungszeit, ohne sie zu lesen; ein verschobenes Foto (gleiche Größe und Zeit unter
  neuem Pfad) behält Vektor und Schlagwörter. Neue Fotos liest er von den neuesten zum ältesten und lädt dafür nur den
  Bildturm. Fehlen danach noch die Vektoren der Schlagwörter, gibt er den Bildturm frei, berechnet sie mit dem
  Textturm (Phase `tags`) und vergibt die Schlagwörter aus den gespeicherten Vektoren; beide Türme sind nie zugleich
  geladen.
- **Suche:** `index.search` mit `kind: "photo"` lädt den Textturm (einmal gut 1,5 s) und vergleicht die Anfrage mit
  den Fotos; `keyword` sucht in Dateinamen, Ordnernamen und Schlagwörtern und braucht kein Modell.

### `index.add_folder`

Gibt einen Ordner für dieses Programm frei und startet seinen ersten Abgleich. Ist er dem Programm noch nicht
freigegeben, fragt die Laufzeit den Nutzer ([Freigaben und Zustimmung](#freigaben-und-zustimmung)); die Antwort
kommt erst, wenn er entschieden hat (höchstens 2 Minuten).

| Feld | Typ | |
|---|---|---|
| `path` | Text | absoluter Pfad eines Ordners. Nicht erlaubt: ein ganzes Laufwerk und Ordner, die die Daten der Laufzeit enthalten oder in ihnen liegen |
| `kind` | Text, optional | `notes` (Standard) oder `photos`: wofür der Ordner freigegeben wird. Für die andere Art fragt die Laufzeit erneut |

```json
{"jsonrpc":"2.0","id":7,"method":"index.add_folder","params":{"path":"C:\\Users\\me\\Documents\\Tresor"}}
```

```json
{"jsonrpc":"2.0","id":7,"result":{
  "index":"78420129c992db41","path":"C:\\Users\\me\\Documents\\Tresor","added_ms":1798072808894,
  "state":"queued","created":true,"approved":"now"
}}
```

- `index`: Kennung des Ordners (aus dem Pfad abgeleitet, bleibt gleich). `created`: Der Ordner war noch für kein
  Programm indexiert. `approved`: `now` (gerade freigegeben) oder `before` (war es schon; dann ohne Rückfrage).
- Fehler: `-32010` abgelehnt, `-32011` keine Antwort, `-32012` keine Verwaltung installiert, `-32602` unzulässiger
  Ordner oder unbekannte Art, `-32003` Ordner fehlt oder ist nicht lesbar, `-32008` mit `kind: "photos"`, wenn das
  Modul `photos` abgeschaltet ist.
- Damit der Dialog vorn erscheint und nicht nur in der Taskleiste blinkt, erlaubt das fragende Programm der Laufzeit
  vorher, das Vordergrundfenster zu wechseln: `AllowSetForegroundWindow(<PID der Laufzeit>)`, die PID liefert
  `GetNamedPipeServerProcessId` auf dem Pipe-Handle (oder `pid` aus `runtime.status`). Der Rust-Client
  (`Client::add_folder`) tut das selbst; die Laufzeit reicht das Recht an die Verwaltung weiter. Windows lässt das nur
  zu, wenn das Programm gerade selbst vorn ist.

### `index.remove`

Das Programm gibt einen Ordner ab (`index` oder `folder`), mit `kind` (`notes` oder `photos`) nur für diese Art.
Nutzt ihn kein Programm mehr, löscht die Laufzeit seinen Index; liest niemand mehr seine Notizen oder Fotos, löscht
sie nur diesen Teil. Ohne Ordner entfällt die geplante Aufgabe.

```json
{"jsonrpc":"2.0","id":8,"method":"index.remove","params":{"index":"78420129c992db41"}}
```

```json
{"jsonrpc":"2.0","id":8,"result":{"index":"78420129c992db41","removed":true,"index_deleted":true}}
```

### `index.list`

Die Ordner, die diesem Programm freigegeben sind, mit ihrem Zustand:

```json
{"jsonrpc":"2.0","id":9,"result":{"indexes":[{
  "index":"78420129c992db41","path":"C:\\Users\\me\\Documents\\Tresor","added_ms":1798072808894,
  "state":"ready","files":1834,"chunks":2710,"embedded":2710,"pending_files":0,"pending_chunks":0,
  "model":"embeddinggemma-300m-q4@ad1dfee86e3f","synced_at":1798073100000,"scanned_at":1798073100000,
  "last_sync":{"finished_at":1798073100100,"report":{"files":1834,"added":0,"changed":1,"removed":0, … ,"complete":true,"ms":61}},
  "content":["notes"]
}]}}
```

`content` sagt, wofür der Ordner diesem Programm freigegeben ist (`notes`, `photos`). Nur mit `notes` gibt es die
Zahlen der Notizen (`files`, `chunks`, …), nur mit `photos` das Objekt `photos`:

```json
"photos":{"photos":4211,"embedded":4180,"pending":0,"model":"siglip2-b16-224@03e61be280fb",
          "skipped":{"heic_codec":27,"codec":0,"too_small":4,"unreadable":0},
          "synced_at":1798073100000,"scanned_at":1798073100000}
```

`state`:

| Wert | Bedeutung |
|---|---|
| `new` | noch nie abgeglichen |
| `queued` | Abgleich wartet |
| `syncing` | Abgleich läuft; `sync` sagt `phase` (`scan`, `read`, `embed`, bei Fotos `photos` und einmalig `tags`), `done` und `total` |
| `pending` | Notizen oder Fotos warten auf das Netzteil oder das Modell (`pending_files`, `pending_chunks`, `photos.pending`) |
| `ready` | auf dem Stand des letzten Abgleichs |

`synced_at` ist der letzte vollständige Abgleich (Millisekunden seit 1970, UTC), `scanned_at` der letzte überhaupt.
`db_bytes` ist die Größe der Datenbank des Ordners (mit dem Write-Ahead-Log), sobald es sie gibt.
`last_sync` gibt es nur, wenn diese Laufzeit seit ihrem Start abgeglichen hat; `report.stopped` sagt, warum ein
Abgleich aufgehört hat (`battery`, `no_model`, `cancelled`). Für Fotos steht der Bericht in `report.photos`
(`added`, `changed`, `renamed`, `removed`, `embedded`, `retagged`, `pending`, `skipped`, `stopped`, …); ein Ordner nur
für Fotos hat nur diesen.

### `index.status`

Wie ein Eintrag von `index.list` für einen Ordner (`index` oder `folder`), dazu `on_ac_power`, `scheduled` (die
geplante Aufgabe gibt es), `embed_model`, `model_ready`, `photo_model` und `photo_model_ready`.

### `index.sync`

Startet den Abgleich sofort und antwortet gleich; den Fortschritt melden `index.progress`-Notifications.

| Feld | Typ | |
|---|---|---|
| `index` / `folder` | Text, optional | nur dieser Ordner; ohne beide alle Ordner des Programms |
| `all` | true/false, optional | alle indexierten Ordner aller Programme (so ruft es die geplante Aufgabe); die Antwort nennt dann nur die Anzahl |
| `any_app` | true/false, optional | nur für die Verwaltung („Jetzt abgleichen“): `index` darf ein Ordner eines beliebigen Programms sein; allen anderen antwortet die Laufzeit mit `-32013` |

```json
{"jsonrpc":"2.0","id":10,"result":{"queued":1,"indexes":["78420129c992db41"]}}
```

Während des Abgleichs bekommt jede Verbindung, deren Programm den Ordner nutzen darf (höchstens alle 0,5 s je Phase):

```json
{"jsonrpc":"2.0","method":"index.progress","params":{"index":"78420129c992db41","phase":"embed","done":120,"total":310}}
{"jsonrpc":"2.0","method":"index.progress","params":{"index":"78420129c992db41","phase":"done","report":{ … }}}
```

### `index.search`

| Feld | Typ | |
|---|---|---|
| `query` | Text | die Anfrage, höchstens 2000 Zeichen |
| `mode` | Text, optional | `semantic` (Standard, nach Bedeutung), `hybrid` (Bedeutung und Wörter), `keyword` (nur Wörter, BM25; braucht kein Modell) |
| `k` | Zahl, optional | höchstens so viele Ergebnisse, 1–100, Standard 10 |
| `index` | Text, optional | nur dieser Ordner |
| `folder` | Text, optional | absoluter Pfad: ein freigegebener Ordner oder ein Unterordner davon (z. B. ein Ordner im Tresor). Bei `index.search` zählen alle freigegebenen Ordner, die ihn enthalten (nur darunter) oder in ihm liegen (ganz), etwa ein Fotoordner in einem Notizordner |
| `path_prefix` | Text, optional | Unterordner relativ zum Ordner, `/`-getrennt (`Projekte/2026`) |
| `kind` | Text oder Liste, optional | `note` (Standard), `photo` oder `["note","photo"]` |
| `min_score` | Zahl, optional | nur `semantic`: Ergebnisse unter dieser Kosinus-Ähnlichkeit fallen weg |
| `per_note` | true/false, optional | Standard `true`: je Notiz nur der beste Abschnitt |

Ohne `index` und `folder` durchsucht die Laufzeit alle Ordner des Programms, je Art nur die dafür freigegebenen.
Mit beiden Arten rangiert sie jede für sich (die Werte sind nicht vergleichbar) und liefert bis zu `k` Notizen,
dann bis zu `k` Fotos; jedes Ergebnis trägt `kind`. Die Antwort nennt `kinds`, `photo_model` und
`timing_ms.embed_photo`.

```json
{"jsonrpc":"2.0","id":11,"method":"index.search","params":{"query":"Wie backe ich Brot?","k":5}}
```

```json
{"jsonrpc":"2.0","id":11,"result":{
  "query":"Wie backe ich Brot?","mode":"semantic","model":"EmbeddingGemma 300M",
  "results":[{
    "path":"C:\\Users\\me\\Documents\\Tresor\\Rezepte\\Brot.md","relative_path":"Rezepte/Brot.md",
    "title":"Brot","heading":"Sauerteig","line":5,
    "snippet":"Sauerteig über Nacht gehen lassen, dann bei 250 Grad backen.",
    "score":0.61,"index":"78420129c992db41","synced_at":1798073100000
  }],
  "indexes":[{"index":"78420129c992db41","path":"C:\\Users\\me\\Documents\\Tresor","synced_at":1798073100000,
              "scanned_at":1798073100000,"pending_files":0,"pending_chunks":0}],
  "timing_ms":{"embed":25,"search":3}
}}
```

- `score`: `semantic` Kosinus-Ähnlichkeit (−1…1), `hybrid` Reciprocal Rank Fusion, `keyword` BM25; nur innerhalb
  einer Anfrage vergleichbar.
- `heading`: Überschriftenpfad des Abschnitts (die H1 fehlt, wenn sie dem Titel gleicht); `line`: Zeile in der Datei,
  ab 1, Front Matter mitgezählt.
- `indexes` nennt jeden durchsuchten Ordner mit seinem Stand, auch wenn er nichts gefunden hat.
- Ein Foto als Ergebnis:
  `{"kind":"photo","path":"C:\\Users\\me\\Pictures\\2024\\IMG_2041.jpg","relative_path":"2024/IMG_2041.jpg",
  "title":"IMG_2041.jpg","index":"…","modified_ms":…,"bytes":…,"taken":"2024-08-12T14:03:00","width":4032,
  "height":3024,"camera":"Google Pixel 8","tags":[{"id":"cat","de":"Katze","en":"cat","score":0.11}],"score":0.12}`.
  SigLIP-Werte sind niedrig: Fotos, die zur Anfrage passen, liegen meist bei 0,10–0,14, unpassende unter 0,09.
- Fehler: `-32009` Ordner nicht freigegeben; `-32001`/`-32008`, wenn `semantic` oder `hybrid` das Modell nicht
  laden kann (dann geht `keyword`); `-32602` für eine unbekannte Art.

### `photos.tags`

Die Schlagwörter eines Fotos (`path`, absolut, in einem für Fotos freigegebenen Ordner), alle gespeicherten mit
`shown` (ab 0,09 angezeigt), dazu die Felder eines Suchergebnisses und `state`: `ready`, `pending` (noch nicht
eingelesen) oder `skipped` (mit `skip`: `heic_codec`, `codec`, `too_small`, `unreadable`). Fehler: `-32009` nicht
freigegeben, `-32014` nicht im Index.

### `photos.similar`

Die Fotos, die einem Foto im Index am ähnlichsten sind (`path`, `k` 1–100, Standard 20), aus allen Fotoordnern des
Programms, ohne das Foto selbst: `{"path":…,"results":[…],"timing_ms":{"search":4}}`. Braucht kein Modell. Ein Foto,
das noch nicht eingelesen ist, ergibt `-32014` mit `data.state` (`pending` oder `skipped`).

## Sprachmodell (`llm`)

Ein Sprachmodell auf diesem Gerät für jedes Programm: Phi-4-mini, bereitgestellt von **Foundry Local** (Microsoft,
OpenAI-kompatible Chat-Schnittstelle). Die Laufzeit startet Foundry Local, lädt das Modell und sagt, wohin die
Fragen gehen; die Fragen selbst schickt das Programm direkt an Foundry Local (`POST {base_url}/chat/completions`,
Streaming wie bei OpenAI). So braucht kein Programm die Befehlszeile von Foundry, und der Schalter des Moduls gilt
für alle, auch für den Assistenten.

- **Zugriff:** offen, ohne Zustimmung. Foundry Local fragt selbst nicht nach Freigaben: Solange es läuft, erreicht
  es jedes Programm auf diesem Gerät unter `http://127.0.0.1:5273/v1`. Eine Zustimmung in der Laufzeit würde also
  nichts schützen. `runtime.status` zeigt trotzdem, welche Programme `llm.endpoint` gerufen haben.
- **Installieren** nur in der Verwaltung (Seite „Modelle“, Foundry Local über winget, das Modell über Foundry). Die
  Laufzeit lädt nie etwas herunter.
- **Arbeitsspeicher:** Das Modell hält rund 4 GB, aber im Prozess von Foundry Local, nicht in der Laufzeit. Foundry
  beendet sich nach `[runtime.llm] idle_s` ohne Anfrage (ganze Minuten, Standard 10); die Laufzeit beendet sich
  unabhängig davon wie gewohnt. „Jetzt entladen“ auf der Seite „Sprachmodell“ der Verwaltung beendet Foundry sofort.

### `llm.endpoint`

| Feld | Typ | |
|---|---|---|
| `model` | Text, optional | Alias oder Kennung eines Modells, das Foundry Local schon heruntergeladen hat (Buchstaben, Ziffern, `.-_:`); Standard `phi-4-mini` |

```json
{"jsonrpc":"2.0","id":7,"method":"llm.endpoint"}
```

Läuft Foundry Local nicht, startet die Laufzeit es (`foundry server start`, rund 3 s) und lädt das Modell (rund 8 s).
Dabei kommen Notifications `llm.progress` mit einem Text für die Oberfläche:

```json
{"jsonrpc":"2.0","method":"llm.progress","params":{"message":"Foundry Local wird gestartet …"}}
{"jsonrpc":"2.0","method":"llm.progress","params":{"message":"Modell wird geladen …"}}
```

```json
{"jsonrpc":"2.0","id":7,"result":{"base_url":"http://127.0.0.1:5273/v1","api":"openai-chat-completions",
  "model":"Phi-4-mini-instruct-generic-gpu:5","server":"foundry-local","idle_unload_s":600}}
```

`model` ist die Kennung, die in die Anfragen gehört (nicht der Alias). Hält Foundry das Modell schon, kostet die
Antwort eine Frage an Foundry (~0,3 s). Mehrere Programme gleichzeitig starten Foundry nur einmal. Legt das Programm
während des Starts auf, bricht die Laufzeit ab.

Fehler: `-32008` Modul aus; `-32001` mit `data: {"module":"llm"}`, wenn Foundry Local oder das Modell fehlt (die
Nachricht sagt, was); `-32002`, wenn Foundry nicht startet oder das Modell nicht lädt; `-32602` bei einem `model`, das
kein Modellname ist.

## Freigaben und Zustimmung

Ein Programm (das Paar aus dem **Namen** aus `runtime.hello` und dem **Ordner seiner Programmdatei**) bekommt einen
Ordner nur, wenn der Nutzer zustimmt, ebenso ein Weckwort und den Ton danach (siehe „Weckwort“). Die Laufzeit liest den Pfad der Programmdatei selbst aus der Pipe
(`GetNamedPipeClientProcessId`, `QueryFullProcessImageNameW`); der Name trennt Skripte, die sich einen Interpreter
teilen. Programme mit demselben Namen im selben Ordner gelten als ein Programm: So teilen sich die Client-App und der
Launcher von Emberwick (`emberwick-app.exe` und `emberwick.exe`, beide mit dem Namen `Emberwick`) eine Freigabe, die
der Nutzer einmal erteilt hat. Ein Programm in einem anderen Ordner kann eine Freigabe nicht mit dem gleichen Namen
erben. Das schützt vor Programmen, die mehr verlangen, als sie sollen, nicht vor Schadsoftware unter demselben Konto
(die könnte die Dateien ohnehin lesen oder eine Programmdatei in den Ordner legen).

Die Laufzeit hat keine Oberfläche. Zustimmung holt die **Laufzeit-Verwaltung** (eigene App „Emberwick Runtime“) ein:

1. Ein Programm ruft `index.add_folder` für einen Ordner, der ihm (für diese Art) nicht freigegeben ist, oder
   `wakeword.request`/`wakeword.subscribe` für ein Weckwort, dessen Zustimmung ihm fehlt.
2. Die Laufzeit legt eine Anfrage an (Kennung: 32 Hex-Zeichen, gültig 2 Minuten) und startet die Verwaltung:
   `"<Manager>" --consent <id>`. `<Manager>` steht in `HKEY_CURRENT_USER\Software\Emberwick\Runtime`, Wert `Manager`
   (REG_SZ, vollständiger Pfad, vom Installer eingetragen; für Entwicklung `EMBERWICK_RUNTIME_MANAGER`). Fehlt er
   oder startet er nicht: sofort `-32012`.
3. Die Verwaltung verbindet sich und liest die Anfrage mit `runtime.consent.get {"id": …}`:
   `{"id":"…","kind":"index.folder","app":{"name":"obsidian-semantic-search","exe":"C:\\…\\Obsidian.exe","dir":"C:\\…"},
   "folder":"C:\\Users\\me\\Documents\\Tresor","content":"notes","expires_in_ms":118500,"answered":false}`.
   `content` ist `notes` oder `photos`; der Dialog sagt, was gelesen würde. `kind` ist `index.folder`,
   `wakeword.notify` oder `wakeword.audio`; Weckwort-Anfragen tragen statt `folder` das Weckwort:
   `{"id":"…","kind":"wakeword.audio","app":{…},"phrase":{"id":"5c1f0a9e3d2b7c41","name":"Hey Pilo"},…}`. Eine Art,
   die sie nicht kennt, zeigt die Verwaltung nicht an (die Anfrage läuft dann ab).
   Läuft sie schon, findet sie alle offenen Anfragen mit `runtime.consent.list` (`{"requests":[…]}`).
4. Sie zeigt Programm (Name und vollständiger Pfad der Programmdatei) und Ordner bzw. Weckwort und antwortet mit
   `runtime.consent.answer {"id": …, "allow": true|false}`. Der Dialog steht über allen Fenstern, blinkt in der
   Taskleiste, hat „Ablehnen“ im Fokus und nimmt „Erlauben“ erst nach einer Sekunde an; Esc und Schließen lehnen ab.
   Startet die Laufzeit für eine weitere Anfrage eine zweite Verwaltung, übergibt diese an den offenen Dialog, der die
   Anfragen nacheinander zeigt („Anfrage 2 von 3“) und dafür jede Sekunde `runtime.consent.list` fragt.
5. `index.add_folder` kehrt zurück: freigegeben, `-32010` (abgelehnt) oder nach 2 Minuten `-32011`. Legt das
   Programm vorher auf, verfällt die Anfrage. Fragt dasselbe Programm zweimal nach demselben Ordner, warten beide auf
   eine Antwort. Für Weckwörter genauso, siehe `wakeword.request`.

`runtime.consent.*`, `runtime.approvals.*` und `runtime.wakeword.*` beantwortet die Laufzeit nur einer Verbindung,
deren Programmdatei die eingetragene Verwaltung ist; allen anderen mit `-32013`. Eine unbekannte oder abgelaufene Kennung ergibt `-32014`.

### `runtime.approvals.list`

Alle indexierten Ordner (wie `index.list`, also auch mit `db_bytes`) mit `apps`:
`[{"name":…,"exe":…,"dir":…,"approved_ms":…,"via":"consent","content":["notes","photos"]}]` (`via` ist
`dev-auto-approve`, wenn die Entwickler-Freigabe sie erteilt hat; `content`, wofür sie gilt). `exe` ist die Programmdatei, die die Freigabe bekommen hat, `dir` ihr Ordner;
die Freigabe gilt für alle Programme mit `name` in `dir`.

### `runtime.approvals.revoke`

| Feld | Typ | |
|---|---|---|
| `index` | Text | der Ordner |
| `app` | Objekt, optional | das Programm genau wie in `approvals.list` (`{"name":…,"exe":…,"dir":…}`); es zählen `name` (ohne Groß- und Kleinschreibung) und der Ordner von `exe`, `dir` darf fehlen. Ohne: alle Programme |
| `kind` | Text, optional | `notes` oder `photos`: nur diese Art entziehen. Ohne: beide |

Antwort `{"index":…,"revoked":1,"index_deleted":true}`. Ohne Programm wird der Index gelöscht.

### `runtime.wakeword.list`

Alle Weckwörter mit dem Programm, das sie aufgenommen hat, der Statistik der letzten 7 Tage und den Programmen, denen
sie freigegeben sind:

```json
{"phrases":[{"id":"5c1f0a9e3d2b7c41","phrase":"Hey Pilo","recorded_by":{"name":"Emberwick","exe":"C:\\…\\emberwick-app.exe","dir":"C:\\…"},
 "details":{"sensitivity":"normal","threshold":0.5,"takes":3,…},"detections_7d":9,"false_triggers_7d":2,
 "apps":[{"name":"Emberwick","exe":"C:\\…\\emberwick.exe","dir":"C:\\…","approved_ms":…,"via":"consent",
          "consents":["notify","audio"],"listening":true}]}]}
```

`listening`: Das Programm hat das Weckwort gerade abonniert. Mit `wakeword.update` und `wakeword.delete` ändert und
löscht die Verwaltung jedes Weckwort.

### `runtime.wakeword.revoke`

| Feld | Typ | |
|---|---|---|
| `id` | Text | das Weckwort |
| `app` | Objekt, optional | das Programm wie in `runtime.wakeword.list` (`name` und `exe` zählen). Ohne: alle Programme |
| `consent` | `"notify"` oder `"audio"`, optional | `audio`: nur den Ton entziehen; sonst alles (ohne Benachrichtigung ist der Ton nichts wert) |

Antwort `{"id":…,"revoked":1}`. Programme, die nicht mehr benachrichtigt werden dürfen, hören sofort auf
(`wakeword.state` `stopped`, `reason: "revoked"`); mit `audio` hören sie weiter, `wakeword.take_audio` ergibt `-32009`.

**Ohne Verwaltung (Entwicklung):** `EMBERWICK_DEV_AUTO_APPROVE=1` in der Umgebung der Laufzeit gibt jeden Ordner und
jedes Weckwort ohne Rückfrage frei (mit Warnung im Log und `via: "dev-auto-approve"`). Nichts setzt die Variable, auch kein Installer.

**Umgebungsvariablen und die installierte Laufzeit.** Die Laufzeit erbt die Umgebung des Programms, das sie startet.
Damit kein Programm darüber Zustimmungen umgeht, gilt:

1. Die **installierte** Laufzeit (ihre Programmdatei ist die unter `Path` eingetragene) entfernt beim Start jede
   Variable, die mit `EMBERWICK_` beginnt (auch in anderer Schreibweise), aus ihrer Umgebung und nennt sie im Log:
   `EMBERWICK_DATA_DIR`, `EMBERWICK_CONFIG_DIR`, `EMBERWICK_MODELS_DIR`, `EMBERWICK_ORT_DLL`,
   `EMBERWICK_RUNTIME_PIPE`, `EMBERWICK_RUNTIME_EXE`, `EMBERWICK_RUNTIME_MANAGER`, `EMBERWICK_DEV_AUTO_APPROVE`,
   `EMBERWICK_CONSENT_TIMEOUT_MS`, `EMBERWICK_RUNTIME_GRACE_MS`, `EMBERWICK_INDEX_TASK`, `EMBERWICK_POWER`,
   `EMBERWICK_TTS_SINK` und jede künftige. Die Verwaltung, die sie startet, erbt sie damit auch nicht; die
   installierte Verwaltung (`Manager`) entfernt sie zusätzlich selbst.
2. Jede andere Kopie der Laufzeit (Entwicklung, Tests, ein Programm, das eine eigene mitbringt) nimmt
   `EMBERWICK_DEV_AUTO_APPROVE`, `EMBERWICK_RUNTIME_MANAGER` und `EMBERWICK_CONSENT_TIMEOUT_MS` nur an, wenn
   `EMBERWICK_DATA_DIR` auf einen anderen Ordner als `%LOCALAPPDATA%\Emberwick` zeigt. Solche Freigaben landen dann in
   jenem Ordner, nie in den Freigaben des Nutzers.

Was das nicht verhindert: Schadsoftware unter demselben Konto kann `folders.json` oder die Registry selbst ändern.

## Fehlercodes

| Code | Name | Bedeutung |
|---|---|---|
| -32700 | Parse error | Zeile ist kein gültiges JSON (`id` ist dann `null`) |
| -32600 | Invalid request | kein Objekt, `jsonrpc` nicht `"2.0"`, `method` fehlt, Stapelanfrage |
| -32601 | Method not found | unbekannte Methode |
| -32602 | Invalid params | Parameter fehlen, haben den falschen Typ oder liegen außerhalb der Grenzen; relativer Pfad |
| -32603 | Internal error | Fehler in der Laufzeit |
| -32001 | Model missing | Modelle des Moduls fehlen. `data`: `{"module":"stt","missing":[{"package":"parakeet","name":"…","problems":["…"]}]}`. Abhilfe: in Emberwick Runtime unter „Modelle“ installieren |
| -32002 | Service unavailable | Modul kann nicht laden (z. B. ONNX Runtime fehlt oder ist beschädigt). `data`: `{"module":"ocr"}` |
| -32003 | Invalid input | Datei fehlt oder ist nicht lesbar, Bild/Audio nicht dekodierbar, zu groß oder zu lang; `tts.*` mit einer Ausgabe, die nicht (mehr) läuft |
| -32004 | Message too large | Zeile über 64 MiB; sie wird verworfen (`id` ist `null`), die Verbindung bleibt offen |
| -32005 | Busy | mehr als 8 offene Modell-Anfragen auf dieser Verbindung |
| -32006 | Processing failed | Erkennung ist fehlgeschlagen |
| -32007 | Unsupported protocol | `runtime.hello` mit einer anderen Protokollversion. `data`: `{"protocol":1}` |
| -32008 | Module disabled | Modul ist ausgeschaltet (in Emberwick Runtime, `[runtime.<id>] enabled = false`). `data`: `{"module":"ocr"}` |
| -32009 | Not approved | Der Ordner oder das Weckwort (bzw. der Ton danach) ist diesem Programm nicht freigegeben; ein Weckwort, das ein anderes Programm aufgenommen hat, lässt sich nicht ändern |
| -32010 | Consent denied | Der Nutzer hat die Freigabe abgelehnt |
| -32011 | Consent timeout | Keine Antwort innerhalb von 2 Minuten (oder das Programm hat aufgelegt) |
| -32012 | Consent unavailable | Keine Laufzeit-Verwaltung installiert, die fragen könnte |
| -32013 | Not manager | Nur die Laufzeit-Verwaltung darf diese Methode aufrufen |
| -32014 | Not found | Anfrage oder Index unbekannt (oder abgelaufen); Weckwort unbekannt oder gelöscht, keine abholbare Erkennung |

## Versionierung

- `protocol` (in `runtime.hello` und `runtime.status`) steigt nur bei inkompatiblen Änderungen: wenn sich Bedeutung
  oder Form bestehender Felder ändert oder Methoden wegfallen.
- Neue Methoden, Module, Notifications und zusätzliche Felder erhöhen die Version nicht. Clients prüfen über
  `modules`, ob etwas da ist, und ignorieren unbekannte Felder.
- Methoden heißen `<modul>.<verb>`; Methoden nur für die Laufzeit-Verwaltung `runtime.<bereich>.<verb>`.

## Beispiel: Node.js (z. B. in einem Obsidian-Plugin)

Obsidian-Plugins laufen auf dem Desktop in Electron. Das Beispiel braucht nur Nodes `net`, `crypto` und `readline`
und Electrons `shell`; es startet kein Programm selbst (kein `child_process`), liest nicht in der Registry und
startet die Laufzeit über den Link `emberwick-runtime:`.

```js
const net = require("net");
const crypto = require("crypto");
const readline = require("readline");
const { shell } = require("electron");

// Die Pipe gehört dem angemeldeten Benutzer; ihr Name ist ein Hash seines Kontos (siehe "Pipe-Name").
function pipePath() {
  const account = `${process.env.USERDOMAIN ?? ""}\\${process.env.USERNAME ?? ""}`;
  const key = account.replace(/[A-Z]/g, (c) => c.toLowerCase()); // nur A-Z, alles andere bleibt
  const hash = crypto.createHash("sha256").update(key, "utf8").digest("hex").slice(0, 16);
  return `\\\\.\\pipe\\Emberwick.Runtime.${hash}`;
}

function openPipe() {
  return new Promise((resolve, reject) => {
    const socket = net.connect(pipePath());
    socket.once("connect", () => resolve(socket));
    socket.once("error", reject);
  });
}

// Verbindet sich; fehlt die Pipe, öffnet es den Link, der die Laufzeit startet, und versucht es erneut.
async function connectSocket(timeoutMs = 15000) {
  const deadline = Date.now() + timeoutMs;
  let started = false;
  for (;;) {
    try {
      return await openPipe();
    } catch (e) {
      if (e.code !== "ENOENT") throw e;
      if (Date.now() > deadline) {
        throw new Error("Die lokale KI-Laufzeit startet nicht. Ist Emberwick installiert?");
      }
      if (!started) {
        // In Obsidian geht auch window.open("emberwick-runtime:").
        await shell.openExternal("emberwick-runtime:");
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

Das Crate `emberwick-runtime-client` (`crates/runtime-client`) ist ein blockierender Client mit `serde_json` und `windows`
als einzigen Abhängigkeiten. `Client::connect()` startet die Laufzeit bei Bedarf.

```rust
use emberwick_runtime_client::Client;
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
mit eigener Startfunktion. Für die semantische Suche gibt es Abkürzungen:

```rust
rt.add_folder(Path::new(r"C:\Users\me\Documents\Tresor"))?; // wartet auf die Zustimmung des Nutzers
let r = rt.search("Wie backe ich Brot?", json!({"k": 5}))?;
let vectors: Vec<Vec<f32>> = rt.embed(&["Brot backen"], true)?; // true: als Suchanfrage
```

## Befehlszeile

```powershell
emberwick-runtime.exe --rpc runtime.status | Out-String
emberwick.exe --rpc ocr.recognize '{\"image\":{\"path\":\"C:\\Users\\me\\bild.png\"}}' | Out-String
emberwick.exe --rpc stt.transcribe '@C:\Users\me\anfrage.json' | Out-String
emberwick-runtime.exe --rpc index.add_folder '{\"path\":\"C:\\Users\\me\\Documents\\Tresor\"}' | Out-String
emberwick-runtime.exe --rpc index.search '{\"query\":\"Wie backe ich Brot?\"}' | Out-String
emberwick-runtime.exe --rpc index.list | Out-String
emberwick-runtime.exe --index-sync
```

- Startet die Laufzeit bei Bedarf und gibt das Ergebnis als JSON aus; Notifications gehen zeilenweise auf stderr.
- Parameter als JSON oder `@Datei` (spart das Maskieren von Anführungszeichen in PowerShell).
- Exit-Code: 0 Ergebnis, 1 JSON-RPC-Fehler (ausgegeben als `{"error":{…}}`), 2 falscher Aufruf, 3 Laufzeit nicht
  erreichbar.
- Beide Programme sind Fensterprogramme; PowerShell wartet nur mit `| Out-String` (oder einer Umleitung) auf das Ende.
- `--rpc` stellt sich als `emberwick.exe --rpc` vor; zusammen mit dem Ordner der aufgerufenen Programmdatei ist das
  das Programm, für das `index.add_folder` einen Ordner freigibt. Freigaben über `emberwick-runtime.exe --rpc` gelten
  also für weitere `--rpc`-Aufrufe aus demselben Ordner, nicht für die App oder den Launcher (anderer Name).
- `--index-sync` (so ruft die geplante Aufgabe auf) bittet die Laufzeit, alle Ordner abzugleichen, und endet sofort;
  die Laufzeit gleicht ab und beendet sich danach. Exit-Code 0 angestoßen, 1 Fehler, 3 Laufzeit nicht erreichbar.

## Für Entwickler

- `EMBERWICK_RUNTIME_PIPE` überschreibt den Pipe-Namen (Laufzeit, Rust-Client, `--rpc`), `EMBERWICK_RUNTIME_EXE` das Programm,
  das der Rust-Client startet. Damit laufen Tests neben einer installierten Laufzeit, ohne sie zu berühren; die
  Sperre hängt am Pipe-Namen.
- `EMBERWICK_RUNTIME_GRACE_MS` verkürzt die Wartezeit, bevor sich eine leere Laufzeit beendet.
- `EMBERWICK_INDEX_TASK=off`: keine geplante Aufgabe anlegen (Tests, Messungen). `EMBERWICK_POWER=ac|battery`: so tun,
  als liefe der Rechner am Netzteil bzw. auf Akku. `EMBERWICK_CONSENT_TIMEOUT_MS`: kürzere Frist für Zustimmungen.
  `EMBERWICK_RUNTIME_MANAGER`: Programmdatei der Verwaltung statt des Registry-Werts. `EMBERWICK_DEV_AUTO_APPROVE=1`:
  Ordner ohne Rückfrage freigeben (siehe oben). Diese drei gelten nur mit eigenem `EMBERWICK_DATA_DIR`, und die
  installierte Laufzeit ignoriert alle `EMBERWICK_*` (siehe „Umgebungsvariablen und die installierte Laufzeit“).
- `EMBERWICK_TTS_SINK=null`: die Sprachausgabe spielt ins Leere (in Echtzeit), nichts ist zu hören. Die
  Integrationstests setzen es immer.
- `EMBERWICK_LOG_DEBUG=1`: das Log enthält auch die Routinezeilen (`DEBUG`): jede Verbindung, jedes Vorstellen
  nach dem ersten eines Programms und jeden Aufruf, der schneller als eine Sekunde fertig war. Ohne die Variable
  stehen dort nur Zustimmungen, Ordner, Abgleiche, langsame Aufrufe und Fehler; eine Seite, die jede Sekunde fragt,
  füllte das Log sonst mit rund 300 KB pro Stunde.
- `EMBERWICK_WAKEWORD_SOURCE=<wav>|silence`: das Weckwort hört eine WAV-Datei (bzw. leises Rauschen) statt des
  Mikrofons, ohne Sperr-, Bildschirm- und Mikrofon-Bedingungen; `EMBERWICK_WAKEWORD_SPEED` spielt sie schneller ab
  (`0`: so schnell wie möglich). Die Integrationstests setzen `silence`, wenn sie keine Datei angeben: Kein Test
  öffnet das Mikrofon.
- Die Verwaltung ohne Laufzeit ansehen: `emberwick-runtime-manager.exe --demo [--page 0-3] [--theme light|dark]
  [--lang de|en] [--snapshot <png>]`, den Dialog mit `--consent demo-1 --demo`. Ohne `--demo` nimmt der Dialog keine
  Entwickleroptionen an.
- Integrationstests: `crates/runtime/tests/runtime.rs` (starten `emberwick-runtime.exe` auf eigenen Pipes).
