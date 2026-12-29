# Fenster, Seiten und Einstellungen – Neuplanung (PLAN-UI)

Stand: 25.12.2026, Version 0.1.1 (Commit `d26ba6a`). Geschrieben als unabhängige Neuplanung nach dem ersten
End-to-End-Test. Entschieden am 25.12.: Umsetzung in den Phasen von Abschnitt 13, offene Fragen (Abschnitt 12) wie
empfohlen.

Platzhalter in UI-Texten: `{App}` = `app::DISPLAY_NAME`, `{Runtime}` = `app::RUNTIME_DISPLAY_NAME`,
`{Assistent}` und `{Bildschirmsuche}` = `app::ASSISTANT` und `app::SCREEN_SEARCH`. Zeilenangaben beziehen sich auf
den genannten Stand.

---

## 0. Kurzfassung

Es bleibt bei zwei Fenstern, aber jedes bekommt genau eine Aufgabe.

- **{App}** ist für die **Apps**, also das, was man benutzt: Assistent, Bildschirmsuche, Schnellsuche (bisher
  „Launcher“/„Suche“), dazu Allgemeines. Der Verlauf gehört zum Assistenten, weil nur er dorthin schreibt. Hier steht nur das Verhalten der Apps: Anbieter, Stimme,
  Diktat-Zeiten, Weckwort-Auswahl, Ordner, Tastenkürzel. Jede App-Seite zeigt oben in derselben Form, welche Module sie
  braucht und wie es ihnen geht. Ein Klick darauf öffnet {Runtime} an der richtigen Stelle.
- **{Runtime}** ist für die **Module** (die „dummen“ Fähigkeiten), die **Modelle** und die **Programme**, die sie
  nutzen. Pro Modul gibt es eine Seite mit Schalter, Zustand, Zugriff und den Daten des Moduls. Die Weckwörter mit
  Aufnahme und Test ziehen dorthin um, ebenso die Ordner. Es gibt genau eine Seite „Modelle“, auch für das lokale
  Sprachmodell (Foundry Local), und eine Seite „Programme“ für alle Freigaben.

Was die App von einem Modul will, etwa Stimme und Tempo, schickt sie mit jeder Anfrage mit. Das Modul selbst hat dafür
keine Einstellung mehr. Zustimmungen und die Windows-Mikrofonfreigabe werden erklärt, bevor der Nutzer etwas
einschaltet, und genau dann ausgelöst, nie beim „Testen“. Das Backend bleibt fast unverändert. Nötig sind kleine
Erweiterungen: Paketabhängigkeiten, Stimme je Sprache pro Anfrage, Abfrage der Mikrofonfreigabe und das Verschieben
des Foundry-Codes (Abschnitt 11).

```
{App}                                   {Runtime}
├── Assistent                           ├── Übersicht
│   ├── Verlauf                         ├── Module
│   ├── Antworten                       │   ├── Texterkennung
│   ├── Sprache (Eingabe, Vorlesen)     │   ├── Spracherkennung
│   └── Weckwort                        │   ├── Sprachausgabe
├── Bildschirmsuche                     │   ├── Weckwort        (Aufnehmen, Testen, Freigaben)
├── Schnellsuche (Notiz-, Fotoordner)   │   ├── Einbettungen
├── ─────────                           │   ├── Notizsuche      (Ordner aller Programme)
├── Allgemein                           │   └── Fotosuche
└── {Runtime} ↗                         ├── Modelle            (einziger Ort für Downloads)
                                        ├── Programme          (wer was darf, auch das Obsidian-Plugin)
                                        └── Info
```

---

## 1. Was heute verwirrt: Befunde und Ursachen

| # | Beobachtung | Ursache im Code | Lösung |
|---|---|---|---|
| 1 | Modelle sind „verwendet“, aber nicht heruntergeladen | `Package::in_use(cfg)` hängt nur von den Einstellungen ab (Closures in `crates/models/src/lib.rs:202-466`). Das Abzeichen „verwendet“ zeigt das ohne Blick auf die Platte (`apps/emberwick-app/ui/models.slint:91-93`, gesetzt in `models_page.rs:358`; Verwaltung `manager.slint:396`, `window.rs:708`). Ab Werk sind alle Module an und beide Sprachen gewählt, deshalb ist nach einer frischen Installation fast jedes Paket „verwendet“ und fehlt zugleich. | Ein Paketzustand aus Bedarf × Vorhandensein (7.2) |
| 2 | Der Audio-Decoder wirkt wie ein loses Extra | `tts-pocket-mimi` (`lib.rs:389`) ist eine eigene Karte. Die Abhängigkeit steht nur implizit in `optional()` des Moduls `tts` (`crates/models/src/modules.rs:151-185`) und im Hilfetext „den alle brauchen“ (`models_page.rs:59`). Ein Paket kennt kein `requires`. | `requires` am Paket; der Decoder steckt im Sprachpaket (7.3) |
| 3 | Unklar, ob ein Modul läuft und ob andere Programme es nutzen dürfen | Der Schalter heißt je Modul anders: „Für andere Programme freigeben“ (`SHARE_WITH_PROGRAMS`, `apps/emberwick-app/src/settings/overrides.rs:93`, genutzt in 765/770/866) gegenüber „Modul X“ (777, 786, 843, 894). Er wirkt auch verschieden (`layout.rs:65-101`): Bei Texterkennung und Spracherkennung trifft er die eigenen Apps nicht, weil diese die Modelle selbst laden (`PLAN.md:187`); bei Weckwort, Suche und Fotos trifft er sie. Den Laufzustand (`runtime.status`) zeigt nur die Verwaltung (`window.rs:806-933`). | Einheitliches Modulmuster (5) |
| 4 | Die Weckwort-Zustimmung erscheint erst bei „Test“ | `wakeword.slint:216-217` sagt es selbst: „Beim ersten Test fragt die Laufzeit-Verwaltung …“. Die App ist für die Laufzeit ein gewöhnliches Programm und braucht `wakeword.notify` auch für den Testmodus (`docs/runtime-api.md:782-797`). Die Verwaltung braucht keine Zustimmung (`consent::is_manager_app`, `crates/runtime/src/wakeword/mod.rs:432, 476-480`). Ist `wakeword.enabled = true`, fehlt aber die Zustimmung, zeigt der Assistent-Schalter „Aus“ und eine Warnung (`wakeword_page.rs:113-175`). | Aufnehmen und Testen in {Runtime}; im Assistenten vor dem Schalter erklären (6.1) |
| 5 | Unklar, wie man mit Pocket eine Stimme wählt | Die Auswahl steht auf „Sprachausgabe“ (`tts.voice_de`/`voice_en`, `overrides.rs:630/637`). Die Liste wird nur beim Start gelesen (`settings/mod.rs:55`, `form.rs:50-58`), nach einem Pocket-Download erscheinen die Stimmen also erst nach einem Neustart der App. Die Laufzeit nimmt `[tts] voice_*` als Vorgabe für alle Programme (`crates/runtime/src/tts.rs:265-276`); der Assistent schickt keine Stimme mit (`apps/emberwick/src/assist/read_aloud.rs:329`). | Stimme im Assistenten, je Anfrage gesendet (8) |
| 6 | Die vier Einstellungen auf „Spracherkennung“ gehören eigentlich zum Assistenten | `speech.engine` (663), `speech.language` (668), `speech.silence_ms` (680), `speech.send_after_ms` (694). Die beiden Zeiten nutzt nur das Diktat des Assistenten (`apps/emberwick/src/assist/voice.rs:123-124`). `engine` und `language` betreffen Whisper, das nicht einkompiliert ist (`crates/speech/Cargo.toml`, Feature `whisper`); die Laufzeit nimmt dann Parakeet. | Zeiten in Assistent → Sprache; Whisper-Felder ausblenden (8, Q2) |
| 7 | Die Verwaltung war nur über einen Knopf in „Weckwort“ zu finden | Einstiege: `wakeword.slint:309-320` „Verwaltung öffnen“, `features.slint:159-175` „Freigaben in der Verwaltung“, `features.slint:303-327` ganz unten in „Allgemein“. Den Startmenü-Eintrag gibt es (`apps/emberwick-setup/src/env.rs:53`). Die App nennt das Programm abwechselnd „Laufzeit-Verwaltung“, „Verwaltung“, „Lokale KI-Laufzeit“ (`overrides.rs:140`) und „{Runtime}“. | Fester Eintrag „{Runtime} ↗“ in der Navigation, ein einziger Name (3, 4.3) |
| 8 | Zwei Modelle-Tabs, teils gleich, teils verschieden | Die App hat eine Seite „Modelle“ (`models.slint:289-373`) und dazu sechs Modellgruppen auf Funktionsseiten (`features.slint:202/221/241`, `wakeword.slint:462`, `search.slint:304/391`). Die Verwaltung hat ihre eigene Seite „Modelle“ (`manager.slint:475-562`). Es gibt zwei getrennte Download-Systeme (`models_page.rs:438-577`, `window.rs:1362-1510`), die dasselbe Paket gleichzeitig laden können. Doppelt sind auch Modulschalter (App-„share rows“, `layout.rs:128-146`, und Verwaltung `manager.slint:206-293`), Weckwörter, Ordner und die Wahl des Einbettungsmodells (`layout.rs:111-121`, Verwaltung `ModelChoice`). | Modelle nur in {Runtime} (7); die App verweist nur |
| 9 | „Der Hintergrunddienst läuft nicht“ nach dem Hinzufügen von Foundry Local | Siehe Anhang A.2. Der Toast hat mit Foundry nichts zu tun. Er kommt bei jedem Speichern, wenn `emberwick.exe` nicht läuft (`settings/mod.rs:781-808`, Text in 791). | Status und „Starten“ in Allgemein, verständlicher Toast (4.3.6) |
| 10 | Lädt Foundry jetzt das Modell herunter? | Nein, siehe Anhang A.3. Installation und Download startet nur „Einrichten …“ in der SetupCard (`settings.slint:459-518`), und das zeigt nur Schritttexte, keinen Fortschritt. | Lokales Sprachmodell unter „Modelle“ (7.5) |
| 11 | Dienst und App sind vermischt | Die Navigation der App (`app.slint:75-137`) mischt Apps (Assistent, Bildschirmsuche, Suche), Module (Spracherkennung, Sprachausgabe, Weckwort, Fotos), Verwaltung (Modelle) und Daten (Verlauf). | Trennung in App, Modul und Programm (3) |

---

## 2. Inventar

### 2.1 Client-App `apps/emberwick-app`

Fenster `ui/app.slint`:
- Navigation in 75-137: 0 Verlauf, 1 Assistent, 2 Bildschirmsuche, 3 Spracherkennung, 4 Sprachausgabe, 5 Weckwort,
  6 Suche, 7 Fotos, 8 Modelle, 9 Allgemein (unten).
- Toast in 160-167, ConfirmDialog in 171-177.
- Seitenkonstanten und `--page`-Namen in `src/main.rs:28-56`.
- `page_changed` (`main.rs:349-370`) liest die Modelle neu, sobald eine Seite mit Modellgruppe erscheint.
- Gemeinsame Bausteine:
  - `FeaturePage` (`features.slint:21-53`): Titel, Einleitung, Problem-InfoBar (44), SaveBar.
  - `SaveBar` (`settings.slint:849-880`): Speichern/Verwerfen, ein gemeinsamer Entwurf für alle Seiten.
  - `SettingRow`-Arten (`settings.slint:9-15`), aus `config.rs` und `overrides.rs` erzeugt; welche Seite welchen
    Schlüssel bekommt, entscheidet `src/settings/layout.rs:111-146`.

#### Verlauf (`ui/history.slint`)
| Element | Ort | Wirkung, Backend | Doppelt |
|---|---|---|---|
| Liste, Suche „Verlauf durchsuchen“ | 205-221 | Verlaufsdatenbank (`emberwick-store`) | – |
| „Verlauf leeren“ | 209 | löscht alle Unterhaltungen | – |
| Hinweis „Der Verlauf ist ausgeschaltet …“ | 225 | zeigt `history.enabled = false` an | Schalter steht auf „Assistent“ |
| „Weitere laden“ | 260 | Paging | – |
| Detail: kopieren, „Als Markdown exportieren“, „Unterhaltung löschen“, Anhänge | 180, 319, 326, 362 | – | – |

#### Assistent (`features.slint:180-191`, Zeilen aus `layout.rs` für die Präfixe `assistant`, `history`)
| Element | Ort | Wirkung, Backend | Doppelt |
|---|---|---|---|
| Anbieterliste mit Auswahl „antwortet“, Abzeichen „Antwortet“, Bearbeiten, Löschen | `settings.slint:521-650`, `schema.rs:96-207` | `assistant.providers`, `assistant.active` | – |
| „Hinzufügen …“ mit Vorlagen | `settings.slint:421-457`; Vorlagen `config.rs:418-457` (Foundry Local, LM Studio, Ollama) | neuer Eintrag | – |
| Name, Adresse, Modell (Auswahl über ModelPicker), Bildmodell | `overrides.rs:394, 400, 421, 434`; `settings.slint:172-307` | `providers.#.name/base_url/model/vision_model` | – |
| Lokaler Server, dazu die Karte „Foundry Local einrichten“ (Einrichten/Abbrechen, Schritttext) | `overrides.rs:449`; `settings.slint:459-518`; `src/foundry_setup.rs` | `providers.#.local_server`; winget, `foundry model download` (`crates/net/src/foundry.rs:323-411`) | Ziel: Modelle |
| Preise Eingabe, Ausgabe, Cache | `overrides.rs:460-477` | `providers.#.prices.*` | – |
| API-Schlüssel: Eingeben/Ersetzen, Prüfen, Löschen | `settings.slint:309-419` | Windows-Anmeldeinformationsverwaltung | – |
| Erweiterte Angaben, Websuche (an, Dienst, Brave-/Tavily-Schlüssel, SearXNG-Felder) | `overrides.rs:489-557` | `assistant.extended_metadata`, `assistant.web.*` | – |
| Denkaufwand, Systemprompt, Bildschirmkontext | 562, 574, 587 | `assistant.reasoning_effort/system_prompt/screen_context` | – |
| Datensammlung beim Anbieter, ZDR | 592, 606 | `assistant.provider.data_collection/zdr` | – |
| Unterhaltungen speichern, Bildschirmfotos mitspeichern, Aufbewahrung | 733, 742, 751 | `history.*` | gehört zur Seite Verlauf |
| „Weckwort verwenden“ | `features.slint:102-113` | `wakeword.enabled` plus `wakeword.request`; zeigt „Ein“ nur mit Zustimmung | – |
| Weckwort-Auswahl oder „Weckwort aufnehmen“ | 119-139 | `wakeword.phrase_id`; der Knopf öffnet die Seite Weckwort | Liste auf der Seite Weckwort |
| „Nur am Netzteil“ | 145-157 | `wakeword.only_on_ac` → `wakeword.subscribe only_on_ac` | – |
| Hinweis plus „Freigaben in der Verwaltung“ | 159-175; Texte `wakeword_page.rs:144-175` | öffnet `--page weckwort` (`wakeword_page.rs:40`) | Verwaltung Weckwort |

#### Bildschirmsuche (`features.slint:193-209`)
| Element | Ort | Wirkung, Backend | Doppelt |
|---|---|---|---|
| Verfahren (PaddleOCR oder Windows) | `overrides.rs:708` | `ocr.engine`, nur in den eigenen Apps (in-process) | – |
| Zeichenvorrat | 719 | `ocr.charset`, auch für `ocr.recognize` der Laufzeit (`crates/runtime/src/ocr.rs:23`) | – |
| Übergabe an Google Lens | 724 | `circle.lens_handoff` | – |
| Modellgruppe „Modelle“ [ocr] | 202; `models_page.rs:34-95` | Download, Prüfen | App-Modelle, Verwaltung |
| „Für andere Programme freigeben“, Entladen nach | `overrides.rs:765, 917` | `runtime.ocr.enabled/idle_s` | Verwaltung Module |

#### Spracherkennung (`features.slint:211-229`)
| Element | Ort | Wirkung, Backend | Doppelt |
|---|---|---|---|
| Erkennungsmodell | `overrides.rs:663` | `speech.engine`; ohne Whisper-Build wirkungslos | App „Verwenden“ |
| Sprache (nur Whisper) | 668 | `speech.language` | – |
| Satzende nach Stille | 680 | `speech.silence_ms`, nur Diktat des Assistenten | – |
| Absenden nach Stille | 694 | `speech.send_after_ms`, nur Diktat des Assistenten | – |
| Modellgruppe [vad, parakeet, whisper] | 221 | – | App-Modelle, Verwaltung; VAD noch einmal beim Weckwort |
| „Für andere Programme freigeben“, Entladen nach | 770, 931 | `runtime.stt.enabled/idle_s` | Verwaltung |

#### Sprachausgabe (`features.slint:231-247`)
| Element | Ort | Wirkung, Backend | Doppelt |
|---|---|---|---|
| Antworten vorlesen | `overrides.rs:618` (Sonderfall `layout.rs:111-121`) | `assistant.read_aloud` | – |
| Stimme Deutsch / Englisch mit „Probe hören“ | 630, 637; `settings.slint:740-760`; Vorschau `settings/mod.rs:564ff.` | `tts.voice_de/en`, Vorgabe der Laufzeit für alle Programme | – |
| Tempo | 649 | `tts.rate` | – |
| Modellgruppe „Stimmen“ [mimi, de, en] | 241 | – | App-Modelle, Verwaltung |
| „Für andere Programme freigeben“, Entladen nach | 866, 876 | `runtime.tts.enabled/idle_s` | Verwaltung |
| (Sprachen, ausgeblendet) | 871 | `runtime.languages` | Verwaltung Modelle |

#### Weckwort (`ui/wakeword.slint`, Logik `src/wakeword_page.rs`)
| Element | Ort | Wirkung, Backend | Doppelt |
|---|---|---|---|
| Einleitung | 128 | – | Verwaltung 654 |
| „Deine Weckwörter“, Liste mit Abzeichen „Assistent“ | 143-151 | `wakeword.phrases` | Verwaltung 646ff. |
| Aufnahmen „Neu aufnehmen“ | 185-190 | `wakeword.add_samples id` | – |
| Empfindlichkeit | 199-209 | `wakeword.update` | Verwaltung 699 |
| Testen mit Ähnlichkeit und Pegel | 216-253; `set_test` ab 1362 | `wakeword.subscribe test:true`, beim ersten Mal **Zustimmungsdialog** | – |
| Auslösungen „Aktualisieren“ | 279-284 | `wakeword.stats` | Verwaltung (7 Tage) |
| Programme „Verwaltung öffnen“ | 311-316 | `--page weckwort` | – |
| Weckwort löschen | 324-329 | `wakeword.delete` | Verwaltung 707 |
| Neues Weckwort: Phrase, drei Aufnahmen, Anhören, Ähnlichkeitswarnung, „Aufnahmen übernehmen“ | 343-451 | `wakeword.check`, `wakeword.add_samples` (`dry_run`), Mikrofon über `emberwick_speech::capture` | – |
| Modellgruppe [wakeword, vad] | 462 | – | App-Modelle, Verwaltung |
| Modulschalter, Entladen nach | `overrides.rs:894, 903` | `runtime.wakeword.enabled/idle_s` | Verwaltung |

#### Suche (`ui/search.slint:194-318`, Logik `src/search_page/`)
| Element | Ort | Wirkung, Backend | Doppelt |
|---|---|---|---|
| Einleitung „Der Launcher findet …“ | 197 | – | – |
| „Tastenkürzel belegt“ | 202 | Konfliktprüfung | – |
| „Ordner für die Notizsuche“ mit Hilfe und Fortschrittshinweis | 207-211 | – | – |
| Modell-InfoBar, Status-InfoBar, Lade-Anzeige | 220-242; Texte `search_page/logic.rs` (z. B. 598, 647 „… unten unter ‚Modelle‘ ergänzen“) | `index.list`, `index.status` | – |
| Ordnerkarte: Abgleichen, Öffnen, Entfernen | 61-170 (141, 148, 154) | `index.sync`, `index.remove` | Verwaltung Index, Freigaben |
| Leer-Hinweis „… Obsidian-Tresors“ | 251 | – | – |
| „Warte auf deine Zustimmung …“ | 273 | `index.add_folder` wartet auf den Dialog | – |
| „Ordner hinzufügen …“, „Alle abgleichen“, „Neu laden“ | 285, 291, 296 | – | – |
| Modellgruppe [embed-gemma, embed-e5] mit „Verwenden“ | 304 | `runtime.embed.model` | Verwaltung ModelChoice |
| Einbettungsmodell, Abgleich-Tempo | `overrides.rs:795, 828` | `runtime.embed.model`, `runtime.index.speed` | Verwaltung; Tempo auch auf Fotos |
| Launcher: an, Tastenkürzel, Apps, Dateien, Notizen, Fotos, „Assistent fragen“, „Im Web suchen“ | `overrides.rs:311-379` | `launcher.*` | – |
| Modulschalter, Entladen nach (Einbettungen, Index) | 777, 800, 786, 814 | `runtime.embed/index.*` | Verwaltung |

#### Fotos (`ui/search.slint:320-400`)
| Element | Ort | Wirkung, Backend | Doppelt |
|---|---|---|---|
| Fotoordner mit Karten, „Fotoordner hinzufügen …“, Zustimmung abwarten | 325-382 | `index.add_folder kind:photos` | Verwaltung Index, Freigaben |
| Foto-Modell-InfoBar | 332 | – | – |
| Modellgruppe [photos] | 391 | – | App-Modelle, Verwaltung |
| Abgleich-Tempo (zweites Mal), Modulschalter, Entladen nach | `layout.rs:111-121`; `overrides.rs:843, 852` | `runtime.index.speed`, `runtime.photos.*` | Seite Suche, Verwaltung |

#### Modelle (`ui/models.slint:289-373`, `src/models_page.rs`)
| Element | Ort | Wirkung, Backend | Doppelt |
|---|---|---|---|
| Einleitung, Modellordner „Öffnen“ und „Neu einlesen“ | 299-336 | `models::scan` | Verwaltung 542-553 |
| Gruppen nach Funktion (`GROUPS`) | `models_page.rs:34-95` | – | sechs Funktionsseiten |
| Paketkarte: „verwendet“, „noch nicht veröffentlicht“, Quelle · Lizenz · Sprachen, Herunterladen/Ergänzen, Abbrechen, Verwenden, Prüfen, Ordner, Details, Bedingungen, Ort, Quelle öffnen | 63-239 (91, 95, 106, 136, 144, 151, 158, 164, 170, 189, 207, 223) | eigene Download- und Prüfaufträge (`models_page.rs:438-577`) | Verwaltung `PackageCard` 375-470 |
| „Weitere Dateien im Modellordner“, freier Speicher | 349 | – | – |

#### Allgemein (`features.slint:249-406`)
| Element | Ort | Wirkung, Backend | Doppelt |
|---|---|---|---|
| Copilot-Taste, Tippen, Halten, Ersatz-Hook, zusätzliches Tastenkürzel samt Aktion | `overrides.rs:235-297` | `hotkeys.*` | – |
| Design, Sprache, Autostart | 945, 951, 962 | `ui.theme`, `general.*` | Setup-Checkbox Autostart |
| „Alle Einstellungen zurücksetzen“ | 258-261 | – | – |
| Info: Version, Details | 268-302 | – | – |
| Karte {Runtime}: „Diese App ist für deine eigenen Funktionen …“, Öffnen | 303-327 | startet den Manager (`src/info.rs:66`) | – |
| „Modelle und Lizenzen“ | 333-350 | – | – |
| Ordner: Protokolle, Daten, Einstellungen, Modelle | 355-404 | `src/info.rs` | Modellordner in der Verwaltung |

#### Meldungen
| Meldung | Ort |
|---|---|
| „Gespeichert.“ | `settings/mod.rs:781-808` |
| „Gespeichert. Der Hintergrunddienst läuft nicht; die Änderungen gelten beim nächsten Start.“ | `settings/mod.rs:791` |
| „Foundry Local ist eingerichtet. Mit ‚Speichern‘ übernehmen.“ | `foundry_setup.rs` |
| Stimmenhinweis „Stimmen kommen mit dem Sprachpaket in den Windows-Einstellungen …“ | `form.rs:604-628` |

### 2.2 Laufzeit-Verwaltung `apps/emberwick-runtime-manager`

Fenster `ui/manager.slint`:
- Seiten in `ManagerState.page`: 0 Module, 1 Modelle, 2 Freigaben, 3 Index, 4 Weckwort. Die Navigation (897-926)
  ordnet sie Module, Modelle, Freigaben, Weckwort, Index.
- `PageIntro` mit `notice` für Verbindungsprobleme (184-204; `window.rs:433-472`).
- Optionen in `src/main.rs`: `--page module|modelle|freigaben|index|weckwort`, `--demo`, `--consent <id>`,
  `--offscreen`, `--snapshot`, `--bench`, `--theme`, `--for`.
- Startet man das Programm ein zweites Mal, bringt das nur das vorhandene Fenster nach vorn
  (`window.rs:92-100`, `instance::activate_existing`). `--page` wird dabei nicht weitergereicht.

| Seite | Element | Ort | Wirkung, Backend | Doppelt |
|---|---|---|---|---|
| Module | Einleitung „Was die Laufzeit anderen Programmen anbietet …“ | 302-303 | – | – |
| Module | Karte je Modul: Status-Abzeichen, Beschreibung, Details („Belegt …“, „{n} Ordner“, Stimmen, „Nutzt Silero VAD …“, „Hört gerade zu“, „Genutzt von: …“) | 206-293; `window.rs:806-933`; Nutzer hart codiert in `users()` 784-804 | `runtime.status`, Scan, Freigaben | App-„share rows“ |
| Module | Schalter Ein/Aus | 251; `set_enabled` 1145 | `runtime.<id>.enabled` | App |
| Module | „Installieren ({size})“, Abbrechen, Fortschritt | 263; `ask_install`/`install` 1362-1400 | Download der fehlenden Pakete, Bedingungen bestätigen | App-Modellgruppen |
| Module | „Deinstallieren“ mit Text je Modul | 273; `ask_uninstall` 1582-1616 | löscht Pakete und Daten | – |
| Modelle | „Sprachen“ Deutsch/Englisch mit Hinweis | 486-489; `languages_note` 580-618; Setzen 620-641 | `runtime.languages` | – |
| Modelle | „Modell der semantischen Suche“ Gemma/e5 mit Bestätigung | 510-524; `ModelChoice` 311; `ask_embed_model` 1177 | `runtime.embed.model` | App Suche |
| Modelle | „Modellpakete“: Ordner, Öffnen, Paketkarten (verwendet, noch nicht veröffentlicht, Herunterladen/Ergänzen, Abbrechen, Prüfen, Bedingungen) | 542-553, 375-470; `package_row` 650-710 | eigene Aufträge (`download` 1400-1510, `verify` 1515) | App Modelle |
| Freigaben | je Programm: Name, Programmordner, Ordner mit Art, „Widerrufen“ | 564-644 (603, 636); `revoke` 1729-1786 | `runtime.approvals.list/revoke` | App-Ordnerkarten |
| Weckwort | Einleitung zu zwei Zustimmungen | 653-654 | – | App Weckwort |
| Weckwort | je Weckwort: „Aufgenommen mit …“, 7-Tage-Zahlen, Empfindlichkeit, Löschen | 660-710; `window/wake.rs` | `wakeword.phrases/stats/update/delete` | App Weckwort |
| Weckwort | je Programm: „Erfährt vom Weckwort“, Ton, „hört gerade zu“, „Ton entziehen“, „Widerrufen“ | 716-772 | `runtime.wakeword.list/revoke` | – |
| Weckwort | Leer: „… Das geht in Programmen, die Weckwörter anbieten.“ | 657 | Die Verwaltung kann nicht aufnehmen | – |
| Index | je Ordner: Stand, Details, Programme, „Jetzt abgleichen“ | 782-858 (841); `sync` 1788 | `index.*` | App Suche/Fotos |

Zustimmungsdialog `ui/consent.slint`:
- Arten: Ordner (96, Fotos 108), „Weckwort freigeben?“ (94), „Hören lassen, was du nach dem Weckwort sagst?“ (95).
- Erklärtexte in 158-197. Sie verweisen auf „Freigaben“ (167) und „Weckwort“ (182, 197).
- Knöpfe Erlauben (225) und Ablehnen; mehrere Anfragen nacheinander („Anfrage 2 von 3“).

### 2.3 Setup, Startmenü, Tray, Explorer, Pille
- Setup, Willkommen (`apps/emberwick-setup/src/ui.rs:169-262`): Autostart-Checkbox; Text „Modelle später in der App,
  bei der Funktion, die sie braucht“.
- Setup, fertig (430-500): Zeile 487 „Die Modelle lädst du in der App: bei jeder Funktion oder alle zusammen auf der
  Seite ‚Modelle‘“; Hinweis auf den Explorer-Eintrag (466-480).
- Setup-Optionen `--models keine|ocr|assistent|suche|fotos` (`args.rs`). Die Deinstallation (380-400) gehört nicht zu
  diesem Plan.
- Startmenü: {App} und {Runtime} (`env.rs:52-53`).
- Tray (`apps/emberwick/src/daemon/tray.rs:151-156`): Bildschirmsuche, Assistent, „Verlauf und Einstellungen“,
  Beenden.
- Explorer-Eintrag „Mit {App} durchsuchen“ (`apps/emberwick-shell`, startet `--launcher --folder`): Er hat keine
  Einstellung und erscheint in keiner Oberfläche außer dem Setup.
- Pille: Ist das Mikrofon verweigert, öffnet sie `ms-settings:privacy-microphone` (`assist/pill.rs:2480-2484`; Text
  `assist/voice.rs:263`). Den Verweis `--page` auf die Assistent-Seite nutzt sie ebenfalls (`pill.rs:65`).
- Texte, die auf „Modelle in der App“ zeigen: `crates/runtime/src/modules.rs:17`, `crates/runtime/src/stt.rs:67`,
  `models_page.rs:59`, `search_page/logic.rs:598/647`, `overrides.rs:711`, `window.rs:876`.

### 2.4 Wie der Modulzustand heute entsteht
| Dimension | Quelle | Angezeigt in |
|---|---|---|
| Installiert | `Module::missing(cfg, dir)` ist leer (`modules.rs`), dazu der Paketscan `models::scan`. App und Verwaltung scannen getrennt. | beiden |
| „Verwendet“ | `Package::in_use(cfg)`, nur aus den Einstellungen | beiden |
| Eingeschaltet | `runtime.<id>.enabled` (`config.rs:736-761`), ab Werk überall an | beiden |
| Laufzustand | `runtime.status` → `state` (`not_installed`, `disabled`, `unavailable`, `idle`, `loading`, `loaded`), `listening` (Weckwort), `clients`, Speicher | nur Verwaltung |
| Freigaben | `runtime.approvals.list` (Ordner) und `runtime.wakeword.list` (notify, audio), beide nur für die Verwaltung (sonst `-32013`). Die App kennt ihre eigenen über `index.list` und `wakeword.phrases` (`consents`). | Verwaltung, App teilweise |
| Wer nutzt das Modul | nicht erfasst; `users()` ist hart codiert (`window.rs:784-804`) | Verwaltung |
| Windows-Mikrofon | Nur im Fehlerfall (`SpeechError::MicrophoneAccessDenied`, `crates/speech/src/capture.rs:225`). Die Laufzeit liest den ConsentStore nur, um „Mikrofon belegt“ zu erkennen (`wakeword/sensors.rs:253-264`). `packaging/AppxManifest.xml` deklariert nur `runFullTrust` und `unvirtualizedResources`. | Pille im Fehlerfall |

### 2.5 Was eine Anfrage heute mitbringen kann
- **`tts.speak`/`tts.append`** kennen `text`, `format`, `lang`, `voice`, `rate`, `volume`, `final` und `output`
  (`crates/runtime/src/tts.rs:247-320`).
  - `voice` ist eine einzige Stimme und legt damit die Sprache der ganzen Ausgabe fest.
  - Ohne `voice` gelten `[tts] voice_de/voice_en`, ohne `rate` gilt `[tts] rate`.
  - Der Assistent schickt nur `text`, `final` und `queue` (`read_aloud.rs:329, 366`).
- **`stt.transcribe`** bekommt nur Audio; die Engine kommt aus `[speech] engine`. Die Stille-Zeiten gibt es hier
  nicht, sie gehören zum Diktat des Assistenten, der im eigenen Prozess erkennt.
- **`ocr.recognize`** bekommt ein Bild; der Zeichenvorrat kommt aus `[ocr] charset`.
- **`wakeword.subscribe`**: `only_on_ac`, `audio`, `ask` und `test` gelten schon jetzt je Abo.
- **`index.search`**: `mode`, `k` und `kinds` gelten schon jetzt je Anfrage.

**Folgerung:** Damit die App ihre Einstellungen sauber mit jeder Anfrage schicken kann, braucht nur die Stimme eine
kleine Erweiterung, nämlich eine Stimme je Sprache. Alles andere geht schon je Anfrage oder gehört wirklich zum
Modul.

---

## 3. Leitgedanken

1. **Drei Begriffe, je ein Ort.**
   - **Modul**: eine Fähigkeit der Laufzeit ohne eigene Meinung, also Texterkennung, Spracherkennung, Sprachausgabe,
     Weckwort, Einbettungen, Notizsuche und Fotosuche. Es gehört in {Runtime}, mit Schalter, Modellen, Laufzustand und
     der Frage, wer es nutzen darf.
   - **App**: etwas, das man benutzt und das Module einbindet, also Assistent, Bildschirmsuche und Schnellsuche. Sie
     gehört in {App}, mit Verhalten, Auslösern und Darstellung. Was sie von einem Modul will (Stimme, Tempo), schickt
     sie mit jeder Anfrage.
   - **Programm**: wer die Laufzeit nutzt, also {App} (App, Hintergrundprozess und Schnellsuche gelten als ein
     Programm), das Obsidian-Plugin oder andere. Es gehört in {Runtime} unter „Programme“.
2. **Jede Einstellung, jeder Download und jede Freigabe hat genau einen Ort.** Andere Stellen zeigen nur den Zustand
   und führen mit „›“ dorthin.
3. **Erst den Zustand zeigen, dann die Handlung.** Jedes Modul zeigt überall in derselben Form, ob es installiert und
   eingeschaltet ist, ob es gerade läuft und wer es nutzen darf (5).
4. **Erst erklären, dann fragen.** Zustimmungen der Laufzeit und Windows-Berechtigungen werden erklärt, bevor der
   Nutzer etwas einschaltet, und genau beim Einschalten ausgelöst (6).
5. **Ein Name je Sache.** Das andere Fenster heißt immer {Runtime}, nie „Verwaltung“, „Laufzeit-Verwaltung“ oder
   „Lokale KI-Laufzeit“. Die Module heißen überall wie im Manifest (`crates/models/src/modules.rs`).
6. **Was bleibt.** Fluent-Bausteine aus `crates/fluent`, Speichern über die SaveBar in {App}, sofortige Wirkung in
   {Runtime} (wie heute), Deutsch und Englisch für jeden Text. Am Hintergrundprozess ändert sich nichts; alle Fenster
   bleiben kurzlebig.

---

## 4. Zielstruktur

### 4.1 Zwei Fenster mit klaren Rollen

**Entscheidung:** Es bleibt bei zwei Fenstern. {App} enthält die Apps, {Runtime} die Module, Modelle und Programme.

Begründung:
- {App} bittet selbst um Zustimmung. Dürfte dasselbe Fenster Freigaben erteilen und verwalten, könnte es sich selbst
  etwas erlauben. Die Laufzeit beantwortet `runtime.consent.*`, `runtime.approvals.*` und `runtime.wakeword.*`
  deshalb nur der eingetragenen Verwaltung (`docs/runtime-api.md:1092ff.`).
- {Runtime} ist ein eigenes Produkt und muss ohne {App} Sinn ergeben, etwa für jemanden, der nur das Obsidian-Plugin
  nutzt.

Verworfene Alternativen:
- **Alles in {App}, {Runtime} nur noch als Dialog.** Das scheitert an beiden Gründen oben.
- **Alles in {Runtime}.** Anbieter, API-Schlüssel, Tastenkürzel und Verlauf haben in einem Produkt für fremde
  Programme nichts verloren.

Damit der Wechsel zwischen den Fenstern nicht stört:
- {App} hat einen festen Navigationseintrag „{Runtime} ↗“.
- Jede Modulzeile in {App} öffnet {Runtime} direkt auf der Seite des Moduls.
- {Runtime} reicht `--page` und `--install` an ein schon offenes Fenster weiter (F2).

Der Arbeitsspeicher ist kein Argument für oder gegen: Beide Fenster sind kurzlebig, und der Hintergrundprozess bleibt
unverändert.

### 4.2 Seitenbaum mit Begründung

```
{App}
├── Assistent           Eine App mit vier Unterseiten in der Seitenleiste (aufklappbarer Eintrag):
│   ├── Verlauf         Daten des Assistenten (nur er schreibt dorthin); die Verlaufs-Einstellungen stehen hier,
│   │                   neben den Daten. Startseite der App.
│   ├── Antworten       Anbieter, Modell, Websuche, Datenschutz beim Anbieter.
│   ├── Sprache         Diktat-Zeiten und Vorlesen (Stimme, Tempo): was der Assistent von STT und TTS will.
│   └── Weckwort        Welches Weckwort, ob er darauf hört, nur am Netzteil, Zustand der Freigabe.
├── Bildschirmsuche     Eine App: Verfahren der Texterkennung, Übergabe an Lens.
├── Schnellsuche        Eine App (bisher „Suche“ und „Fotos“): Quellen, Notiz- und Fotoordner, Explorer-Eintrag.
├── ─────────
├── Allgemein           Was für alle Apps gilt: Hintergrundprozess, Tastenkürzel, Darstellung, Info, Ordner.
└── {Runtime} ↗         Öffnet das andere Fenster.

{Runtime}
├── Übersicht           Läuft die Laufzeit, was fehlt, alle Module auf einen Blick.
├── Module              Eine Seite je Modul nach derselben Vorlage (4.4.2). Die Namen stehen direkt in der
│   ├── Texterkennung   Seitenleiste wie in den Windows-Einstellungen, damit jedes Modul ohne Suchen
│   ├── Spracherkennung zu finden ist.
│   ├── Sprachausgabe
│   ├── Weckwort        Die Weckwörter gehören dem Nutzer und nicht einer App; Aufnehmen und Testen
│   │                   (hier ohne Zustimmungsdialog) gehören deshalb zum Modul.
│   ├── Einbettungen
│   ├── Notizsuche      bisher „Semantische Suche“/„Index“; die Ordner aller Programme.
│   ├── Fotosuche
│   └── Sprachmodell    Modul `llm` (Foundry Local): Schalter, Zustand, „Jetzt entladen“, Leerlaufzeit (7.7, Q3).
│                       Eigene Seite, weil Foundry den Zustand hält und der Download unter Modelle bleibt.
├── Modelle             Der einzige Ort für Download, Prüfen, Entfernen und die Wahl von Varianten und Sprachen,
│                       auch für das lokale Sprachmodell.
├── Programme           Wer die Laufzeit nutzt und was er darf (Ordner, Weckwörter); ersetzt „Freigaben“ und die
│                       Programmliste von „Weckwort“.
└── Info                Version, Schnittstelle, Protokolle, Lizenzen der Modelle.
```

Begründung der einzelnen Schnitte:
- **Spracherkennung, Sprachausgabe und Weckwort verlieren ihre App-Seiten.** Sie sind Module. Was der Assistent von
  ihnen will, steht im Assistenten; alles andere steht auf der Modulseite.
- **„Suche“ und „Fotos“ werden zu einer Seite „Schnellsuche“.** Beide beschreiben dieselbe App, und dieselbe
  Einstellung `runtime.index.speed` stand bisher doppelt.
- **Der Verlauf wird Unterseite des Assistenten** (Entscheidung des Nutzers, 25.12.): Nur der Assistent schreibt in
  den Verlauf, die Bildschirmsuche nicht. Unterseiten in der Seitenleiste statt einer SelectorBar, weil der Verlauf
  eine volle Listenseite ist und die App dort startet.
- **Die Verlaufs-Einstellungen ziehen auf die Seite Verlauf.** Wer den Verlauf ausschalten oder kürzen will, sucht
  dort und nicht zwischen Anbieter und Systemprompt.
- **Die Tastenkürzel bleiben zentral in „Allgemein“.** Die Copilot-Taste und das zusätzliche Tastenkürzel verteilen
  Aktionen auf mehrere Apps, und Konflikte sieht man nur im Ganzen. Jede App-Seite zeigt deshalb nur eine Zeile
  „Öffnen mit: …  Ändern ›“.
- **{Runtime} führt die Module einzeln in der Seitenleiste.** Die Frage „Läuft das Weckwort?“ ist dann ein Klick und
  kein Suchen in einer Kartenliste.

### 4.3 Seiten von {App}

Alle App-Seiten fangen gleich an: Titel, ein Satz Einleitung, die Zeile „Öffnen mit“ und der Block **„Benötigte
Module“** (Aufbau in 5.5). Beim Assistenten stehen Kopf und Modulblock auf „Antworten“; „Sprache“ und „Weckwort“
zeigen nur die Zeilen ihrer Module (Spracherkennung, Sprachausgabe, Mikrofon bzw. Weckwort), der Verlauf keine.

#### 4.3.1 Assistent

```
Assistent
Beantwortet Fragen, auf Wunsch zu dem, was auf dem Bildschirm ist.
Öffnen mit: Copilot-Taste (kurz drücken) · Weckwort „Hey Jarvis“                    Ändern ›
┌ Benötigte Module ─────────────────────────────────────────────────────────────────────┐
│ ● Spracherkennung   Bereit                                                         ›  │
│ ● Sprachausgabe     Bereit · eigene Stimmen: Deutsch                               ›  │
│ ● Weckwort          Hört zu                                                        ›  │
│ ● Texterkennung     Bereit                                                         ›  │
└───────────────────────────────────────────────────────────────────────────────────────┘
Seitenleiste: Assistent ▾  Verlauf · Antworten · Sprache · Weckwort   (Unterseiten statt SelectorBar)
```

**Antworten**
```
Wer antwortet
  (•) OpenRouter · anthropic/claude-…                   Antwortet      [Bearbeiten] [Löschen]
  ( ) Auf diesem Gerät · Phi-4-mini                     ▲ Modell nicht geladen   [In {Runtime} laden ›]
  [Anbieter hinzufügen …]   OpenRouter · Anthropic · OpenAI-kompatibel · Auf diesem Gerät (Foundry Local)
                            · LM Studio · Ollama
  Bearbeiten (aufklappbar): Name · Adresse · Modell [Auswählen …] · Bildmodell · API-Schlüssel
                            (Eingeben/Prüfen/Löschen) · Preise
Denkaufwand                    [Mittel ▾]
Bildschirm mitschicken         [Ein]
Systemprompt                   [ … ]
Websuche                       [Ein]   Dienst [Brave ▾]  Schlüssel …  (SearXNG: Adresse, Anmeldung)
Beim Anbieter
  Datensammlung erlauben       [Aus]
  Nur ohne Speicherung (ZDR)   [Ein]
Erweiterte Angaben senden      [Aus]
```

Beim Anbieter „Auf diesem Gerät (Foundry Local)“:
- Die Karte „Einrichten …“ entfällt.
- Als Modell stehen die Sprachmodelle zur Wahl, die unter „Modelle“ in {Runtime} geladen sind.
- Fehlt eines, steht dort dieselbe Zustandszeile wie bei einem Modul, mit „In {Runtime} laden ›“ (7.5).

LM Studio und Ollama verwalten ihre Modelle selbst und bleiben wie heute.

**Sprache**
```
Spracheingabe
  ● Spracherkennung: Bereit · ● Mikrofon: von Windows erlaubt
  Satzende nach Stille           [600 ms]        (speech.silence_ms)
  Automatisch absenden nach      [1200 ms]       (speech.send_after_ms)
Vorlesen
  Antworten vorlesen             [Ein]
  Stimme Deutsch                 [Automatisch (George) ▾]   [Probe hören]
  Stimme Englisch                [Automatisch (Windows: Aria) ▾]  [Probe hören]
  Tempo                          [100 %]
  ⓘ Für Englisch gibt es natürlichere eigene Stimmen, die offline laufen (114 MB).  [In {Runtime} laden ›]
```

Die Stimmenliste:
- ist gruppiert in „Automatisch“, „Eigene Stimmen“ (Pocket) und „Windows-Stimmen“;
- wird jedes Mal neu gelesen, wenn die Seite erscheint (behebt Befund 5);
- wird mit jeder Anfrage an `tts.speak` geschickt (8).

**Weckwort**
```
Der Assistent öffnet sich, wenn du dein Weckwort sagst. Erkannt wird auf diesem Gerät.
Weckwort                         [„Hey Jarvis“ ▾]               Neues aufnehmen in {Runtime} ›
Mit dem Weckwort öffnen          [Aus]
  ⓘ Beim Einschalten fragt dich {Runtime} in einem eigenen Fenster:
     ob der Assistent erfahren darf, wann du „Hey Jarvis“ sagst, und
     ob er hören darf, was du direkt danach sagst. Ohne das öffnet er sich nur und hört erst ab dann zu.
Nur am Netzteil                  [Ein]
Zustand   ● Hört zu
          ○ Wartet auf deine Antwort im Fenster von {Runtime} …
          ▲ Eingeschaltet, aber nicht freigegeben            [Erneut fragen]
          ▲ Mikrofon von Windows gesperrt                    [Windows-Einstellungen öffnen]
          ○ Pausiert: Bildschirm gesperrt
Freigaben Erfährt vom Weckwort ✓ · Hört danach zu ✓                     In {Runtime} ändern ›
```

Hat der Nutzer noch kein Weckwort, ersetzt ein Leerzustand Auswahl und Schalter: „Noch kein Weckwort. [In {Runtime}
aufnehmen ›]“ (öffnet `--page weckwort --record`). Kehrt der Nutzer zu {App} zurück, liest die App
`wakeword.phrases` neu und wählt das neue Weckwort vor.

#### 4.3.2 Bildschirmsuche
```
Bildschirmsuche
Markiere etwas auf dem Bildschirm, um seinen Text zu übernehmen oder danach zu suchen.
Öffnen mit: Copilot-Taste (gedrückt halten)                                         Ändern ›
Benötigte Module:  ● Texterkennung  Bereit                                              ›
Texterkennung                    [Eigenes Modell (PaddleOCR) ▾ | Windows-Texterkennung]
                                 Gilt auch, wenn der Assistent den Bildschirm liest.     (ocr.engine)
Übergabe an Google Lens          [Lokale Datei im Browser ▾]                              (circle.lens_handoff)
```
Der Zeichenvorrat (`ocr.charset`) zieht auf die Modulseite Texterkennung, weil auch die Laufzeit ihn für
`ocr.recognize` nimmt.

#### 4.3.3 Schnellsuche
```
Schnellsuche
Findet Apps, Dateien, Notizen und Fotos von überall.
Öffnen mit: Alt+Leertaste                                                           Ändern ›
  ▲ Tastenkürzel belegt: … (nur bei Konflikt)
Im Explorer: Rechtsklick auf einen Ordner → „Mit {App} durchsuchen“
Benötigte Module: ● Einbettungen Bereit › · ● Notizsuche 3 Ordner › · ● Fotosuche Gleicht ab: 1.200 von 4.211 ›
Was gefunden wird
  Apps [Ein] · Dateien [Ein] · Notizen [Ein] · Fotos [Ein] · „Assistent fragen“ [Ein] · „Im Web suchen“ [Ein]
Notizordner
  ⓘ Beim Hinzufügen fragt {Runtime}, ob {App} den Ordner lesen darf. Gelesen wird nur, nie verändert;
     neue Notizen werden am Netzteil eingelesen.
  ┌ C:\…\Tresor ─ Auf dem neuesten Stand · 2.031 Notizen ─ [Abgleichen] [Öffnen] [Entfernen] ┐
  [Ordner hinzufügen …]   [Alle abgleichen]   [Neu laden]
Fotoordner
  (genauso, Hinweis zu Fotos)
```
Die Ordnerkarten zeigen nur die Ordner von {App}; „Entfernen“ gibt die eigene Freigabe zurück (`index.remove`). Das
ist kein Duplikat: Die Modulseite Notizsuche in {Runtime} zeigt alle Ordner aller Programme und kann jede Freigabe
widerrufen.

#### 4.3.4 Assistent › Verlauf
Wie heute, dazu oben ein zugeklappter Abschnitt „Einstellungen“ mit „Unterhaltungen speichern“, „Bildschirmfotos
mitspeichern“ und „Aufbewahren“ (`history.*`), mit SaveBar.

#### 4.3.5 Allgemein
```
Allgemein
Hintergrund
  {App} im Hintergrund           ● Läuft · 2,9 MB
                                 ▲ Läuft nicht. Tastenkürzel, Copilot-Taste und Weckwort reagieren nicht.  [Starten]
  Beim Anmelden starten          [Ein]                                   (general.autostart)
Tastenkürzel
  Copilot-Taste                  [Übernehmen ▾]                          (hotkeys.copilot_key)
  Kurz drücken                   [Assistent ▾]                           (hotkeys.tap_action)
  Gedrückt halten                [Bildschirmsuche ▾]                     (hotkeys.hold_action)
  Ersatz, falls die Taste nicht ankommt  [Aus]                           (hotkeys.hook_fallback)
  Zusätzliches Tastenkürzel      [Strg+Umschalt+…] → [Bildschirmsuche ▾] (hotkeys.extra_hotkey, …_action)
  Schnellsuche                   [Ein]  [Alt+Leertaste]                  (launcher.enabled, launcher.hotkey)
Darstellung
  Design [System ▾] · Sprache [Automatisch ▾]                            (ui.theme, general.language)
{Runtime}
  Die lokale KI, die {App} nutzt, ist ein eigenes Programm. Dort lädst du Modelle, schaltest Module ein und aus
  und siehst, welche Programme was dürfen.                                                   [Öffnen ↗]
Info          Version 0.1.1 · [Details kopieren]
Ordner        Protokolle · Daten · Einstellungen                                              [Öffnen]
[Alle Einstellungen zurücksetzen]
```

#### 4.3.6 Meldungen
- Speichern, während der Hintergrundprozess fehlt: „Gespeichert. {App} läuft gerade nicht im Hintergrund, deshalb
  reagieren Tastenkürzel und Weckwort nicht.“ mit dem Knopf „Starten“. Englisch: „Saved. {App} isn't running in the
  background, so shortcuts and the wake word don't respond.“ / „Start“.
- Den Hintergrundprozess automatisch neu zu starten, ist nicht vorgesehen: Ein „Beenden“ aus dem Tray (Exit-Code 0)
  soll gelten. Endet er mit einem anderen Code, solange {App} offen ist, zeigt Allgemein den Zustand oben an.

### 4.4 Seiten von {Runtime}

#### 4.4.1 Übersicht
```
{Runtime}
Lokale KI für deine Programme. Alles läuft auf diesem Gerät.
┌───────────────────────────────────────────────────────────────────────────────┐
│ ● Läuft · 2 Programme verbunden · 640 MB im Arbeitsspeicher                    │
│   (sonst: ○ Ruht · startet, sobald ein Programm sie braucht)                   │
└───────────────────────────────────────────────────────────────────────────────┘
Hinweise                                   (nur wenn es welche gibt)
  ▲ Sprachausgabe: Für Englisch fehlen eigene Stimmen.               [Modelle ›]
  ▲ Weckwort: Windows erlaubt das Mikrofon nicht.                    [Windows-Einstellungen öffnen]
Module
  Texterkennung      ● Bereit                         Alle Programme                 ›
  Spracherkennung    ● Aktiv · 610 MB                 Alle Programme                 ›
  Sprachausgabe      ● Bereit                         Alle Programme                 ›
  Weckwort           ● Hört zu                        Nur mit Freigabe · 1 Programm  ›
  Einbettungen       ▲ Nicht installiert   [Installieren … (217 MB)]   Alle Programme
  Notizsuche         ● Gleicht ab: 120 von 2.000      Nur mit Freigabe · 2 Programme ›
  Fotosuche          ○ Ausgeschaltet                  Nur mit Freigabe · 1 Programm  ›
Speicherplatz: Modelle 1,9 GB · frei 23 GB                                      [Modelle ›]
```
Die Übersicht hat absichtlich keine Schalter, nur Zustände. Eingeschaltet und ausgeschaltet wird auf der Modulseite,
damit es dafür genau einen Ort gibt. „Installieren …“ öffnet die Seite Modelle an der Gruppe des Moduls, mitsamt der
Bestätigung (7.6).

#### 4.4.2 Modulseite (Vorlage für alle Module)
```
‹ Übersicht
Spracherkennung                                                Modul eingeschaltet  [Ein]
Wandelt Sprache in Text um (Parakeet TDT 0.6B v3). Versteht 25 Sprachen, darunter Deutsch und Englisch.

Zustand       ● Aktiv · 610 MB im Arbeitsspeicher
Modell        Parakeet TDT 0.6B v3 · installiert · 662 MB                              Modelle ›
Zugriff       Alle Programme  ⓘ
Genutzt von   {App} (verbunden)
Mikrofon      (nur Weckwort; siehe 6.2)

Einstellungen
  Aus dem Arbeitsspeicher nehmen nach    [120 s]   Hilfe mit RAM-Angabe wie heute
  … modulspezifische Einstellungen …

… modulspezifischer Bereich …

Deinstallieren
  Löscht die Modelle und Daten des Moduls. {Text je Modul wie heute, window.rs:1582-1616}   [Deinstallieren …]
```

Was jedes Modul zusätzlich bekommt:
| Modul | Einstellungen | Eigener Bereich |
|---|---|---|
| Texterkennung | Zeichenvorrat (`ocr.charset`) | – |
| Spracherkennung | „Sprache“ nur mit Whisper (`speech.language`, sonst ausgeblendet) | Sprachen, die das Modell versteht, mit den eigenen Sprachen abgeglichen (heute `languages_note`) |
| Sprachausgabe | – | Installierte Stimmen je Sprache, eigene und Windows-Stimmen, mit „Probe hören“. Hinweis: „Welche Stimme ein Programm nimmt, legt das Programm fest. Ohne Angabe nimmt {Runtime} die erste eigene Stimme der Sprache, sonst die Standardstimme von Windows.“ |
| Weckwort | – | Siehe 4.4.3 |
| Einbettungen | – | Hinweis „Programme bekommen Vektoren des gewählten Modells“; die Modellwahl steht unter Modelle |
| Notizsuche | Abgleich-Tempo (`runtime.index.speed`, „gilt auch für die Fotosuche“) | Ordner aller Programme: Stand, Programme mit Freigabe, „Jetzt abgleichen“, „Alle abgleichen“ (bisher Seite Index) |
| Fotosuche | – (Tempo verweist auf Notizsuche) | Fotoordner aller Programme wie oben |

#### 4.4.3 Modulseite Weckwort
```
Weckwort                                                       Modul eingeschaltet  [Ein]
Hört auf deine Weckwörter und meldet sie den Programmen, denen du sie freigibst. Speichert keine Aufnahmen.
Zustand     ● Hört zu für 1 Programm        (○ Pausiert: Bildschirm gesperrt …)
Mikrofon    ● Von Windows erlaubt           (▲ Gesperrt  [Windows-Einstellungen öffnen])
Zugriff     Nur mit Freigabe · 1 Programm
Modelle     Merkmale (openWakeWord) und Sprachpausen (Silero VAD, aus der Spracherkennung) · installiert   Modelle ›

Deine Weckwörter                                                    [Neues Weckwort aufnehmen]
┌ „Hey Jarvis“ ── 3 Aufnahmen · Normal · letzte 7 Tage: 12 Auslösungen, 1 versehentlich ───────────┐
│ Empfindlichkeit    [Normal ▾]                                                                  │
│ Testen             [Test starten]   Ähnlichkeit ▮▮▮▯   Pegel ▮▮▯                                │
│                    Kein Programm reagiert, solange der Test läuft.                             │
│ Aufnahmen          [Neu aufnehmen]                                                             │
│ Programme          {App}  Erfährt vom Weckwort · Hört danach zu · hört gerade zu               │
│                           [Ton entziehen] [Widerrufen]                                        │
│ [Weckwort löschen]                                                                             │
└────────────────────────────────────────────────────────────────────────────────────────────────┘
Neues Weckwort aufnehmen (klappt auf): Phrase mit Längenhinweis · drei Aufnahmen (Aufnehmen/Stopp/Anhören)
  · Warnung bei ähnlichem Weckwort · [Abbrechen] [Aufnahmen übernehmen]
  Danach: „Gespeichert. Programme fragen dich, bevor sie es nutzen. Im Assistenten wählst du es unter
  ‚Weckwort‘ aus.“
Einstellungen: Aus dem Arbeitsspeicher nehmen nach [30 s]
```
Die Aufnahme und der Test ziehen aus `apps/emberwick-app/src/wakeword_page.rs` hierher. {Runtime} braucht dafür
`emberwick_speech::capture` (F4). Weil {Runtime} keine Zustimmung braucht (`is_manager_app`), erscheint beim Testen
kein Dialog mehr.

#### 4.4.4 Modelle
Aufbau und Zustände in Abschnitt 7.

#### 4.4.5 Programme
```
Programme
Wer die Laufzeit nutzt und was du ihm erlaubt hast. Texterkennung, Spracherkennung, Sprachausgabe und
Einbettungen kann jedes Programm deines Kontos nutzen; Ordner und Weckwörter nur mit deiner Freigabe.
┌ {App} ─────────────── C:\…\Programs\Emberwick ─────────────── ● verbunden ┐
│ Ordner      C:\…\Tresor (Notizen)                            [Widerrufen] │
│             C:\…\Bilder (Fotos)                              [Widerrufen] │
│ Weckwort    „Hey Jarvis“: erfährt davon · hört danach zu                  │
│                                         [Ton entziehen] [Widerrufen]      │
│ Zuletzt genutzt: Weckwort, Notizsuche, Sprachausgabe          (mit B7)    │
└───────────────────────────────────────────────────────────────────────────┘
┌ Obsidian-Plugin (Name aus runtime.hello) ── C:\…\Obsidian ───────────────┐
│ Ordner      C:\…\Tresor (Notizen)                            [Widerrufen] │
└───────────────────────────────────────────────────────────────────────────┘
```
Die Seite fasst „Freigaben“ (Ordner) und die Programmliste von „Weckwort“ zusammen. Die Daten liefern
`runtime.approvals.list` und `runtime.wakeword.list`, beide gibt es schon.

#### 4.4.6 Info
Enthält Version, Schnittstelle (Pipe-Name, Verweis auf `docs/runtime-api.md`), Ordner für Protokolle und Daten sowie
„Modelle und Lizenzen“. Letzteres stand bisher in Allgemein der App.

#### 4.4.7 Zustimmungsdialog
Er bleibt, wie er ist. Zwei Änderungen:
- Die Verweise lauten „… in {Runtime} unter ‚Programme‘“ (bisher „Freigaben“ und „Weckwort“).
- Optional (B8): Beide Weckwort-Fragen kommen in einen Dialog.
```
Weckwort freigeben?
„{App}“ möchte erfahren, wann du „Hey Jarvis“ sagst.
  · Erkannt wird auf diesem Gerät; solange ein Programm zuhört, zeigt Windows das Mikrofon-Symbol.
  [x] Auch hören lassen, was du direkt danach sagst (höchstens 10 Sekunden)
      Was das Programm damit macht, entscheidet es selbst. Erlaube das nur Programmen, denen du vertraust.
Widerrufen lässt sich beides jederzeit in {Runtime} unter „Programme“.
                                                          [Ablehnen]  [Erlauben]
```

---

## 5. Einheitliches Modulmuster

### 5.1 Dimensionen und woher sie kommen
| Dimension | Quelle (gibt es schon) | Neu nötig |
|---|---|---|
| Installation | `Module::missing`, Paketscan, laufende Aufträge in {Runtime} | – |
| Schalter | `runtime.<id>.enabled` | – |
| Laufzustand | `runtime.status`: `state`, `listening`, Speicher; Notiz- und Fotosuche: `index.status` | – |
| Zugriff | fest je Modul | Feld `access` im Manifest (B2) |
| Freigaben (Anzahl) | `runtime.approvals.list`, `runtime.wakeword.list` | – |
| Windows-Mikrofon | – | Abfrage (B5) |
| Genutzt von | Freigaben; heute hart codiert | optional zuletzt genutzt je Programm (B7) |

Ist die Laufzeit nicht gestartet, gilt für ein installiertes, eingeschaltetes Modul „Bereit“. {App} verbindet sich
für ihre Modulzeilen nur mit `Client::connect()`, nie mit `connect_or_start`. Sie startet die Laufzeit also nicht, nur
um einen Zustand anzuzeigen.

### 5.2 Hauptzustand
Jede Modulzeile zeigt genau einen Hauptzustand. Treffen mehrere zu, gilt der erste in dieser Reihenfolge.

| Reihenfolge | Zustand | Deutsch | Englisch | Ton |
|---|---|---|---|---|
| 1 | Lädt herunter | Wird heruntergeladen … {n} % | Downloading… {n}% | Info |
| 2 | Prüft | Wird geprüft … | Verifying… | Info |
| 3 | Fehlgeschlagen | Download fehlgeschlagen | Download failed | Fehler |
| 4 | Fehlt | Nicht installiert | Not installed | Achtung |
| 5 | Unvollständig | Unvollständig | Incomplete | Achtung |
| 6 | Aus | Ausgeschaltet | Turned off | neutral |
| 7 | Windows sperrt | Mikrofon von Windows gesperrt | Microphone blocked by Windows | Achtung |
| 8 | Nicht verfügbar | Nicht verfügbar: {Grund} | Unavailable: {reason} | Achtung |
| 9 | Lädt | Wird geladen … | Loading… | Info |
| 10 | Hört zu (Weckwort) | Hört zu | Listening | Erfolg |
| 11 | Pausiert (Weckwort) | Pausiert: {Grund} | Paused: {reason} | neutral |
| 12 | Gleicht ab (Notiz- und Fotosuche) | Gleicht ab: {n} von {m} | Syncing: {n} of {m} | Info |
| 13 | Geladen | Aktiv · {Größe} im Arbeitsspeicher | Active · {size} in memory | Erfolg |
| 14 | Bereit | Bereit | Ready | Erfolg |

- Hilfe zu „Bereit“: „Wird geladen, sobald ein Programm es braucht.“ / „Loads as soon as a program needs it.“
- Gründe für „Pausiert“ (aus `wakeword.state`, `docs/runtime-api.md:807-809`):

  | Grund | Deutsch | Englisch |
  |---|---|---|
  | `locked` | Bildschirm gesperrt | Screen locked |
  | `screen_off` | Bildschirm aus | Screen off |
  | `microphone_busy` | Mikrofon wird von einem anderen Programm genutzt | Microphone in use by another program |
  | `battery` | Akkubetrieb | On battery |
  | `paused` | Von einem Programm angehalten | Paused by a program |

- Zustand der Laufzeit selbst:
  - „Läuft · {n} Programme verbunden“ / „Running · {n} programs connected“
  - „Ruht · startet, sobald ein Programm sie braucht“ / „Idle · starts when a program needs it“

### 5.3 Schalter und Zugriff
| Element | Deutsch | Englisch |
|---|---|---|
| Schalter-Beschriftung (alle Module gleich) | Modul eingeschaltet (Ein/Aus) | Module on (On/Off) |
| Hilfe zum Schalter | „Aus: Kein Programm kann {Modul} nutzen, auch {App} nicht. Modelle und Daten bleiben.“ | „Off: no program can use {module}, {App} included. Models and data stay.“ |
| Zugriff, offen (Texterkennung, Spracherkennung, Sprachausgabe, Einbettungen) | Alle Programme | All programs |
| Hilfe dazu | „Jedes Programm deines Windows-Kontos kann es nutzen, solange es eingeschaltet ist. Es verarbeitet nur, was das Programm selbst mitschickt; deshalb fragt {Runtime} nicht nach.“ | „Any program in your Windows account can use it while it's on. It only processes what the program sends, so {Runtime} doesn't ask.“ |
| Zugriff mit Freigabe (Weckwort, Notizsuche, Fotosuche) | Nur mit Freigabe · {n} Programme | Approved programs only · {n} |
| Hilfe dazu | „Ein Programm fragt dich, bevor es einen Ordner oder ein Weckwort bekommt. Ändern unter ‚Programme‘.“ | „A program asks you before it gets a folder or a wake word. Change this under ‚Programs‘.“ |

Der Ausnahmetext für Texterkennung und Spracherkennung („Aus: Andere Programme können {Modul} nicht nutzen.
{Bildschirmsuche} und {Assistent} nutzen die Modelle direkt und sind nicht betroffen.“) ist mit B9 entfallen: Die
eigenen Apps beachten den Schalter jetzt auch im eigenen Prozess, also gilt die Hilfe oben für alle Module (Q4). Nur
die Sprachausgabe ergänzt wie bisher, dass der {Assistent} dann mit den Stimmen von Windows vorliest.

### 5.4 Aktionen
| Aktion | Deutsch | Englisch | Wirkung |
|---|---|---|---|
| Modul installieren | Installieren … ({Größe}) | Install… ({size}) | Modelle-Seite an der Gruppe, Bestätigung mit Bedingungen und Abhängigkeiten |
| Paket laden | Herunterladen ({Größe}) | Download ({size}) | – |
| Paket ergänzen | Ergänzen | Complete | – |
| Prüfen | Prüfen | Verify | – |
| Paket entfernen | Entfernen | Remove | nur wenn nicht gebraucht oder auf Nachfrage |
| Modul deinstallieren | Deinstallieren … | Uninstall… | Bestätigung je Modul |
| Laufenden Auftrag stoppen | Abbrechen | Cancel | – |
| Von {App} nach {Runtime} | In {Runtime} öffnen ↗ / In {Runtime} laden ↗ | Open in {Runtime} ↗ / Get in {Runtime} ↗ | Tiefenlink |
| Windows | Windows-Einstellungen öffnen | Open Windows Settings | `ms-settings:privacy-microphone` |
| Freigaben | Widerrufen · Ton entziehen · Erneut fragen | Revoke · Revoke audio · Ask again | – |
| Hintergrundprozess | Starten | Start | – |

### 5.5 Darstellung
- **In {Runtime}** gibt es zwei Formen. Auf der Übersicht ist ein Modul eine Zeile mit Name, Hauptzustand (Badge mit
  Ton), Zugriff und „›“. Auf der Modulseite steht oben ein Kopf mit den Zeilen Zustand, Modell, Zugriff, Genutzt von
  und Mikrofon, rechts der Schalter.
- **In {App}** heißt der Block „Benötigte Module“: je Modul eine Zeile `● {Modul}  {Hauptzustand}  [Aktion]  ›`.
  - Bei Achtung- oder Fehlerzuständen gibt es genau eine Aktion: „Installieren …“ → `--install <id>`,
    „Einschalten …“ → `--page <id>`, „Windows-Einstellungen öffnen“.
  - Die ganze Zeile öffnet die Modulseite in {Runtime}.
  - Die App ändert nie selbst den Zustand eines Moduls; das passiert an genau einem Ort.
- **Ton und Symbol**:
  - ● grün: Erfolg
  - ○ grau: neutral
  - ▲ gelb: Achtung
  - ✕ rot: Fehler
  - Info: blauer Kreis

  Das entspricht den Tönen von `InfoBar`/`Badge` in `crates/fluent/ui/widgets.slint`.

---

## 6. Berechtigungen

### 6.1 Zustimmungen der Laufzeit (Ordner, Weckwort)
- **Wann gefragt wird:**
  - beim Hinzufügen eines Ordners (Schnellsuche);
  - beim Einschalten von „Mit dem Weckwort öffnen“ (Assistent → Weckwort). Der Schalter ruft sofort
    `wakeword.request {id, audio:true}`.
  - Nie beim Testen: Das Testen geschieht in {Runtime}, die keine Zustimmung braucht.
- **Was vorher erklärt wird:** Der Hinweis steht direkt am Schalter oder Knopf, bevor der Nutzer klickt (Texte in
  4.3.1 und 4.3.3). Er sagt, dass ein Fenster von {Runtime} kommt, was gefragt wird und was ohne die Freigabe
  passiert.
- **Während gefragt wird:** Die App zeigt „Wartet auf deine Antwort im Fenster von {Runtime} …“; der Schalter steht so
  lange auf „Ein“ und ist gesperrt.
- **Nach einem „Ablehnen“:** Der Schalter geht auf „Aus“ zurück, mit „▲ Nicht freigegeben. [Erneut fragen]“. Das
  ersetzt den heutigen Fall „Aus, obwohl eingeschaltet“ mit Warnung (`wakeword_page.rs:144-175`).
- **Widerruf:** Er geschieht nur in {Runtime} (Programme oder Modulseite). Die App zeigt den Zustand und „In {Runtime}
  ändern ›“.
- **Zwei Weckwort-Fragen:** Sie bleiben in der Laufzeit getrennt (notify, audio), weil sie getrennt widerrufen werden.
  Ein gemeinsamer Dialog (4.4.7, B8) ist eine Verbesserung, keine Voraussetzung.

### 6.2 Windows-Mikrofon
- **Wer braucht es:** Diktat des Assistenten (`emberwick.exe --assist`), Weckwort (die Laufzeit läuft als
  `emberwick.exe --runtime`, siehe `app.log`: „Laufzeit lief nicht, gestartet: …\emberwick.exe“) und künftig das
  Aufnehmen in {Runtime}.
- **Was Windows tut:** Desktop-Apps fragt Windows nicht. Der Zugriff ist erlaubt, solange die Schalter in Datenschutz
  → Mikrofon an sind. Deshalb muss die App den Zustand selbst zeigen.
- **Erkennung (B5):** `emberwick_core::privacy::microphone()` (dieser Prozess) bzw.
  `microphone_for(&Subject::emberwick())` (für `emberwick.exe`, aus jedem unserer Programme) ergibt `Allowed`, `Ask`
  oder `Blocked(Blocker)`; `Blocker::message()` nennt den Schalter auf Deutsch oder Englisch,
  `privacy::MICROPHONE_SETTINGS` öffnet die Seite. Gelesen wird nur, nie geschrieben, unter
  `…\CapabilityAccessManager\ConsentStore\microphone`, jeweils Wert `Value` (`Allow`/`Deny`/`Prompt`):
  - HKLM: „Zugriff auf das Mikrofon“ für das Gerät (`device`),
  - HKCU: „Apps den Zugriff auf das Mikrofon erlauben“ (`apps`),
  - HKCU `\<Paketfamilie>`: der Schalter einer App mit Paketidentität in der Liste (`app`),
  - HKCU `\NonPackaged`: „Desktop-Apps den Zugriff erlauben“ (`desktop_apps`), darunter je Programm ein Schlüssel
    (Pfad mit `#` statt `\`), in dem Windows die Nutzung festhält und neuere Builds einen eigenen Schalter führen,
  - die Gruppenrichtlinie `HKLM\SOFTWARE\Policies\Microsoft\Windows\AppPrivacy` `LetAppsAccessMicrophone`
    (mit den Listen `…_ForceAllowTheseApps`, `…_ForceDenyTheseApps`, `…_UserInControlOfTheseApps`; `policy`).

  **Welcher Schlüssel für `emberwick.exe` gilt (geprüft am 25.12.2026, nur lesend, Build 26300):** Der Schlüssel der
  Paketfamilie. Belegt: Unter HKCU gibt es `microphone\Emberwick.App_ka8g0gt6d0c2y` mit `Value=Allow`, angelegt am
  24.12.2026 um 23:00 UTC, also beim ersten Öffnen des Mikrofons durch `emberwick.exe` mit der Identität des
  Sparse-Pakets; unter `NonPackaged` steht kein Emberwick-Programm, wohl aber andere Desktop-Programme (OBS, Discord).
  `PackageFamilyNameFromId` ergibt aus Name und Herausgeber dieselbe Familie (Test), `Get-AppxPackage` zeigt das Paket
  als registriert. Microsoft schreibt dazu, Medium-IL-Apps bekämen über ihre Identität einen eigenen Schalter, und
  empfiehlt, `microphone` zu deklarieren, damit die App gleich nach der Installation in der Liste steht statt erst nach
  dem ersten Zugriff (learn.microsoft.com, „App capability declarations“). Angenommen, nicht geprüft (die Schalter
  dürfen nicht umgestellt werden): dass für `emberwick.exe` der Schalter „Desktop-Apps“ nicht gilt und „Apps den
  Zugriff erlauben“ schon; dass „Apps den Zugriff erlauben“ Programme ohne Identität nicht sperrt; welcher
  Beschriftung HKLM und HKCU in Windows 11 genau entsprechen. Die Erkennung meldet deshalb eine Sperre nur, wo sie
  sicher ist; für den Rest bleibt die Erkennung im Fehlerfall (`SpeechError::MicrophoneAccessDenied`). Der Versuch aus
  dem ersten Entwurf (Schalter aus, dann `IAudioClient::Initialize`) steht noch aus und gehört auf einen Testrechner.
  `emberwick-app.exe` und `emberwick-runtime-manager.exe` haben keine Identität; für sie gelten Gerät, „Desktop-Apps“
  und ihr Schlüssel unter `NonPackaged`. Seit 27.12. läuft die Laufzeit als `emberwick-runtime.exe`, mit derselben
  Anwendung `App` desselben Pakets wie `emberwick.exe` (geprüft: `runtime.status` meldet `…!App`). Für das Weckwort gilt
  also weiter derselbe Schalter wie für den Assistenten (`Subject::emberwick()`). Eine eigene Anwendung ging nicht:
  Windows startet eine exe, deren `<msix>` eine Anwendung nennt, die das registrierte Paket nicht kennt, gar nicht
  („Datei nicht gefunden“), auch außerhalb des Programmordners, also bei jedem Entwickler mit älterem Paket und im
  Update zwischen dem Kopieren der Dateien und dem neuen Paket.

  Die Laufzeit prüft vor dem Öffnen und meldet beim Weckwort `wakeword.state` `error` mit
  `reason: "microphone_denied"` und `blocker`; `runtime.status` meldet unter `modules.wakeword.listening.microphone`
  denselben Zustand auch ohne Abo (`docs/runtime-api.md`, „Windows-Mikrofon“).
- **Wo es steht:**
  - Assistent → Sprache (Zeile Spracheingabe) und → Weckwort (Zustand);
  - Modulseite Weckwort (Zeile Mikrofon);
  - Hinweis auf der Übersicht.

  Immer mit „Windows-Einstellungen öffnen“ (`ms-settings:privacy-microphone`, wie `pill.rs:2480`).
- **Wann geprüft wird:** beim Anzeigen dieser Seiten und unmittelbar vor dem Einschalten des Weckworts. Ist das
  Mikrofon gesperrt, sagt der Schalter das vorher, statt eine Zustimmung einzuholen, die nichts nützt.

### 6.3 Was keine Zustimmung braucht, und warum
Texterkennung, Spracherkennung, Sprachausgabe und Einbettungen verarbeiten nur, was das aufrufende Programm selbst
mitschickt (ein Bild, Audio, einen Text). Sie öffnen weder Dateien noch das Mikrofon für das Programm. Darum steht bei
ihnen „Alle Programme“. Den Unterschied erklärt die Seite Programme in einem Satz.

---

## 7. Modelle an genau einem Ort

### 7.1 Aufbau der Seite (nur in {Runtime})
```
Modelle
Alle Modelle laufen auf diesem Gerät und werden vor der Verwendung mit SHA-256 geprüft.
Deine Sprachen      [x] Deutsch   [x] Englisch        Bestimmt, welche Sprachpakete gebraucht werden.
Modellordner        C:\…\Emberwick\models     [Öffnen] [Neu einlesen]     Belegt 1,9 GB · frei 23 GB

Texterkennung                                                            ● Installiert
  PP-OCRv5 mobile (lateinisch) · 13 MB · Apache-2.0         ● In Verwendung        [Prüfen] [⋯]
Spracherkennung                                                          ● Installiert
  Parakeet TDT 0.6B v3 · 660 MB                             ● In Verwendung        [Prüfen] [⋯]
  Sprachpausen (Silero VAD) · 2,2 MB · auch fürs Weckwort   ● In Verwendung        [Prüfen] [⋯]
Sprachausgabe                                                            ▲ Englisch fehlt
  Eigene Stimmen Deutsch · 4 Stimmen · 155 MB inkl. Audio-Decoder   ● In Verwendung  [Prüfen] [Entfernen] [⋯]
  Eigene Stimmen Englisch · 114 MB                ▲ Gebraucht für Englisch   [Herunterladen (114 MB)]
  Ohne eigene Stimmen liest Windows mit seinen Stimmen vor.
Weckwort                                                                 ○ Nicht installiert
  Merkmale (openWakeWord) · 2,4 MB                ○ Nicht installiert        [Herunterladen (2,4 MB)]
Einbettungen                                                             ● Installiert
  Modell  (•) EmbeddingGemma 300M · 217 MB · genauer                ● In Verwendung
          ( ) multilingual-e5-small · 135 MB · 5- bis 7-mal schneller  ○ Nicht installiert  [Herunterladen]
          Wechsel mit Bestätigung wie heute (window.rs:1177ff.)
Fotosuche                                                                ● Installiert
  SigLIP 2 B/16 · 350 MB                                    ● In Verwendung        [Prüfen] [⋯]
Lokales Sprachmodell                                                     ○ Nicht installiert
  Phi-4-mini · ca. 3,8 GB · über Foundry Local                           [Herunterladen …]
  Für Programme mit OpenAI-kompatibler Schnittstelle, etwa den {Assistent}: http://127.0.0.1:5273.
Weitere Dateien im Modellordner (…)
```
- Die Gruppen folgen den Modulen. Die Paketzuordnung gibt es schon im Manifest, und kein Paket gehört zwei Modulen.
- Varianten (Einbettungen, später Spracherkennung) und Sprachen stehen in der Gruppe, weil sie entscheiden, welche
  Pakete gebraucht werden.
- Die Modulseiten zeigen davon nur eine Zeile „Modell: … · Modelle ›“.
- „⋯“ klappt die Details auf: Quelle, Lizenz, Bedingungen, Ort, „Ordner öffnen“, „Quelle im Browser öffnen“.
  Inhalt wie die heutige Paketkarte, `models.slint:63-239`.
- Whisper wird ausgeblendet, solange `EngineKind::Whisper.is_available()` falsch ist (Q2).

### 7.2 Paketzustand: Bedarf × Vorhandensein
`in_use(cfg)` wird nicht mehr allein angezeigt, sondern mit dem Scan verknüpft:

| Gebraucht? | Auf der Platte | Anzeige (de / en) | Ton | Aktion |
|---|---|---|---|---|
| ja | vollständig | In Verwendung / In use | Erfolg | Prüfen |
| ja | fehlt | Gebraucht für {Zweck} / Needed for {purpose} | Achtung | Herunterladen ({Größe}) |
| ja | unvollständig | Unvollständig / Incomplete | Achtung | Ergänzen |
| nein | vollständig | Installiert, nicht in Verwendung / Installed, not in use | neutral | Entfernen |
| nein | fehlt | Nicht installiert / Not installed | neutral | Herunterladen ({Größe}) |
| – | lädt / prüft / Fehler | wie 5.2 Zeilen 1-3 | – | Abbrechen |

Ist ein Modul ausgeschaltet, gelten seine Pakete als „nicht gebraucht“. Ein ausgeschaltetes Modul fordert also nicht
zum Download auf.

### 7.3 Abhängigkeiten (Audio-Decoder, Silero VAD)
- **B1:** `Package` bekommt `requires: &[&str]`.
  - `tts-pocket-de` und `tts-pocket-en` → `tts-pocket-mimi`
  - `wakeword` → `vad` (bisher nur im Modul: `uses: &["vad"]`, `modules.rs:186-220`)
- **Ein Download** nimmt fehlende Abhängigkeiten mit. Die Größe nennt sie: „155 MB inkl. Audio-Decoder“.
- **Entfernen** lässt eine Abhängigkeit stehen, solange ein anderes installiertes Paket sie braucht.
- **Der Decoder ist keine eigene Karte mehr.** Er steht in den Details der Sprachpakete: „Gemeinsamer Audio-Decoder
  (41 MB): wird mit der ersten Sprache geladen und mit der letzten entfernt.“ Damit ist die Frage des Nutzers
  beantwortet: Ja, beide Sprachpakete brauchen ihn.
- **Silero VAD** gehört zur Spracherkennung und steht dort. Beim Weckwort steht nur „nutzt Sprachpausen (Silero VAD)
  aus der Spracherkennung“, nicht eine zweite Karte (heute doppelt in `models_page.rs` GROUPS wakeword[wakeword,
  vad]).

### 7.4 Varianten und Sprachen
- **Einbettungsmodell**: Die Auswahl steht in der Gruppe Einbettungen. Die Bestätigung mit Hinweis auf das
  Neu-Einbetten bleibt (`window.rs:1177ff.`). Der zweite Ort in der App (Suche, `runtime.embed.model`) entfällt.
- **Sprachen** (`runtime.languages`) bleiben oben auf der Seite, weil sie für mehrere Module gelten (Sprachpakete der
  Sprachausgabe, Abdeckung der Spracherkennung). Wählt man eine Sprache ab, wird nichts gelöscht; das Paket wechselt
  auf „Installiert, nicht in Verwendung“ und bietet „Entfernen“ an.
- **Erkennungsmodell** (`speech.engine`) erscheint erst als Auswahl in der Gruppe Spracherkennung, wenn mehr als eine
  Engine verfügbar ist.

### 7.5 Lokales Sprachmodell (Foundry Local)
- **Wo:** Gruppe „Lokales Sprachmodell“ auf der Seite Modelle. Der Nutzer sieht ein Modell mit Größe und einen Knopf.
  Dass es über Foundry Local läuft, steht in einer Zeile und in der Bestätigung.
- **Bestätigung „Phi-4-mini herunterladen?“**:
  - Beim ersten Mal wird Foundry Local von Microsoft installiert (winget, Link „Lizenz lesen“, `LICENSE_URL`).
  - Danach wird das Modell geladen (ca. 3,8 GB; Platzprüfung wie `MODEL_SPACE`).
  - Foundry ist danach unter 127.0.0.1:5273 erreichbar und beendet sich nach der eingestellten Leerlaufzeit
    (`[runtime.llm] idle_s`, Standard 10 Minuten; 7.7).
- **Fortschritt:** Die Schritte aus `SetupStep` (`emberwick_models::foundry`) erscheinen als Zustandszeile.
  Wenn möglich kommen Prozente aus der Ausgabe von `foundry model download` dazu.
- **Zustände:**
  - Nicht installiert
  - Foundry wird installiert …
  - Wird heruntergeladen …
  - Installiert
  - Foundry fehlt (das Modell liegt im Cache, aber Foundry wurde deinstalliert)
- **Code (B6):** Die CLI-Teile von `crates/net/src/foundry.rs` (Trait `Cli`, `setup`, `download`, Cache-Abfrage) ziehen
  nach `emberwick-models` (dort sitzen schon Downloads und Platzprüfung). `ensure` (Starten und Laden beim Fragen)
  bleibt, wo der Assistent es braucht.
- **Im Assistenten:** Der Anbieter „Auf diesem Gerät“ zeigt beim Modell die Zustandszeile aus 5.5 („▲ Nicht
  installiert [In {Runtime} laden ↗]“). Die SetupCard und `foundry_setup.rs` entfallen.
- **Umgesetzt (Q3, 27.12.):** das Laufzeit-Modul `llm` („Sprachmodell“) mit `llm.endpoint`: Die Laufzeit startet
  Foundry und lädt das Modell für jedes Programm, auch für den Assistenten; `ensure` sitzt jetzt in
  `emberwick-models` und wird nur noch von der Laufzeit gerufen.

### 7.7 Seite „Sprachmodell“ in {Runtime} (Nachtrag 26.12.)
Nach dem e2e-Test: Man konnte nicht einstellen, wann Foundry Local entladen wird, und nicht von Hand entladen. Beim
Wechsel auf einen anderen Anbieter blieb das Modell bis zum Leerlauf im Speicher.
- **Wo:** eine eigene Seite „Sprachmodell“, in der Seitenleiste unter den Modulen, und eine Zeile am Ende der
  Modulliste auf der Übersicht. Es ist noch kein Laufzeit-Modul (Foundry bedient es, der Assistent startet es), soll
  aber eines werden (Q3); die Seite muss dann nicht umziehen. Herunterladen und Entfernen bleiben unter Modelle (7.5),
  die Seite verlinkt dorthin.
- **Aufbau wie eine Modulseite**, ohne Schalter (Foundry fragt nicht nach Freigaben, jedes Programm erreicht es):
  Zustand mit „Jetzt entladen“, Modell, Zugriff „Alle Programme“, Genutzt von (der Assistent, wenn er darüber
  antwortet), Einstellung „Aus dem Arbeitsspeicher nehmen nach … min“, Deinstallieren.
- **Wörter wie bei den Modulen:** „Bereit“ (läuft nicht, lädt mit der nächsten Frage, rund 8 s), „Aktiv · im
  Arbeitsspeicher“ (Foundry läuft und hält Phi-4-mini, rund 4 GB), „Wird entladen …“; solange es fehlt, die Zustände
  aus 7.5 mit „Herunterladen …“.
- **Erkennen:** eine Verbindung zum Port 5273 alle 4 s, solange die Seite oder die Übersicht offen ist; nur ein
  laufender Server wird nach seinen Modellen gefragt (`foundry model list --loaded`), höchstens alle 10 s, mit Modell
  alle 60 s. Nichts davon startet Foundry.
- **Entladen** heißt `foundry server stop`: `foundry model unload` gibt den Speicher nicht frei (gemessen, siehe
  `PLAN.md`, „Foundry Local“). Ohne Rückfrage, die nächste Frage lädt es wieder.
- **Leerlaufzeit** `[runtime.llm] idle_s` (Standard 600). Foundry rechnet in ganzen Minuten (aufgerundet, mindestens
  1), deshalb zeigt die Seite Minuten. Sie gilt ab dem nächsten Start (`foundry server start --idle-timeout`); das
  Einrichten schreibt sie auch in Foundrys eigene Einstellungen.
- **Sofort entladen beim Wechsel:** Speichert {App} einen Wechsel des aktiven Anbieters weg von Foundry Local (auch
  durch Löschen), beendet sie Foundry, wenn es läuft (`local_model::config_saved`). Entwicklungsläufe rufen Foundry
  nie auf.
- **In {App}:** Die Zeile „Lokales Sprachmodell“ unter Antworten öffnet diese Seite (`--page sprachmodell`) und nennt
  die eingestellte Zeit.
- **Modul (Q3, umgesetzt 27.12.):** Die Laufzeit bedient das Modell (`llm.endpoint`), die Seite hat jetzt den
  Modulschalter wie die anderen und den Zustand „Aus“; „Genutzt von“ nennt die Programme, die es über die Laufzeit
  gestartet haben, dazu den Assistenten. Die Leerlaufzeit bleibt Foundrys eigene in ganzen Minuten: Würde die Laufzeit
  Foundry selbst beenden, müsste sie dafür wach bleiben, und der Ruhezustand kostete wieder Arbeitsspeicher.
  Zugriff bleibt offen, ohne Zustimmung, weil Foundry jedes Programm auf dem Gerät ohnehin bedient.

### 7.6 Aus {App} heraus installieren
- „Installieren …“ in einer Modulzeile der App startet {Runtime} mit `--install <modul>`. Ein offenes Fenster bekommt
  die Anfrage weitergereicht (F2).
- {Runtime} öffnet die Seite Modelle an der Gruppe und zeigt die Bestätigung mit Größe, Abhängigkeiten und
  Bedingungen.
- Download und Fortschritt laufen nur dort. Die App sieht den neuen Zustand beim nächsten Scan, wenn ihr Fenster
  wieder aktiv wird.
- Damit gibt es eine einzige Download-Warteschlange; die zweite in der App (`models_page.rs:438-577`) entfällt.

---

## 8. App-Einstellungen je Anfrage

| Einstellung | Heute | Ziel | Weg |
|---|---|---|---|
| Stimme Deutsch / Englisch | `[tts] voice_de/voice_en`, Seite Sprachausgabe, Vorgabe der Laufzeit für alle | `[assistant] voice_de/voice_en`, Assistent → Sprache | Der Assistent schickt `voices: {"de": …, "en": …}` mit `tts.speak` und `tts.append` (B3). Der Windows-Weg im eigenen Prozess liest dieselben Schlüssel. |
| Tempo | `[tts] rate` | `[assistant] speech_rate` | `rate` je Anfrage (gibt es schon) |
| Antworten vorlesen | `assistant.read_aloud`, Seite Sprachausgabe | gleicher Schlüssel, Assistent → Sprache | nur UI (`layout.rs`) |
| Satzende / Absenden nach Stille | `speech.silence_ms/send_after_ms`, Seite Spracherkennung | gleiche Schlüssel, Assistent → Sprache | nur UI; Q5 zum Umbenennen |
| Nur am Netzteil (Weckwort) | `wakeword.only_on_ac` | bleibt, Assistent → Weckwort | `only_on_ac` je Abo (gibt es schon) |
| Weckwort-Auswahl | `wakeword.phrase_id` | bleibt, Assistent → Weckwort | `wakeword.subscribe id` (gibt es schon) |
| Verfahren der Texterkennung | `ocr.engine` | bleibt, Bildschirmsuche | im eigenen Prozess |
| Zeichenvorrat | `ocr.charset` | Modulseite Texterkennung | Vorgabe des Moduls; je Anfrage nicht nötig |
| Erkennungsmodell, Sprache (Whisper) | `speech.engine/language` | Modelle bzw. Modulseite Spracherkennung, ausgeblendet ohne Whisper | Vorgabe des Moduls |
| Einbettungsmodell, Abgleich-Tempo | `runtime.embed.model`, `runtime.index.speed` | Modelle bzw. Modulseite Notizsuche | Vorgabe des Moduls (Vektoren müssen zum Index passen) |

**Vorgabe der Laufzeit für Programme ohne Stimme (Q1):**
- automatisch: die erste eigene Stimme der Sprache, sonst die Standardstimme von Windows;
- es gibt keine Einstellung dafür.

**Migration** (Schema 3, `config.rs:1409` `migrate()`):
- `[tts] voice_de/voice_en/rate` werden zu `[assistant] voice_de/voice_en/speech_rate`, weil bisher nur der
  Assistent sie in der Oberfläche hatte.
- Danach liest die Laufzeit `[tts]` nicht mehr. Ist der Abschnitt noch da, wird er ignoriert und beim nächsten
  Speichern entfernt.

---

## 9. Programme und Fremdprogramme

- **Was als Programm gilt:** jeder Client der Laufzeit, erkannt an Name (`runtime.hello`) und Programmordner. {App}
  ist ein Programm, auch wenn App, Hintergrundprozess und Schnellsuche verschiedene Prozesse sind
  (`docs/runtime-api.md:1094-1100`).
- **Das Obsidian-Plugin** erscheint wie jedes Programm:
  - auf der Seite Programme mit seinen Ordnern (Zustimmung beim ersten `index.add_folder`);
  - auf den Modulseiten Notizsuche und Fotosuche in der Zeile „Programme“ des Ordners;
  - bei „Genutzt von“, sobald B7 umgesetzt ist.

  Eine Sonderbehandlung braucht es nicht; die Seite muss nur ohne {App} genauso verständlich sein. Darauf achten die
  Texte: Sie nennen {App} nie als Voraussetzung.
- **{App} von außen gesehen:**
  - Die Karte „{Runtime}“ in Allgemein erklärt in einem Satz, warum es zwei Programme gibt.
  - Die Seite Info in {Runtime} nennt die Schnittstelle für Entwickler.
- **Tray:** bleibt wie heute. Optional kommt ein Eintrag „{Runtime}“ dazu (Q10).

---

## 10. Zuordnung alt → neu

Legende: **{A}** = {App}, **{R}** = {Runtime}. „Entfällt“ steht nur mit Begründung.

### 10.1 Client-App
| Heute | Element | Ziel | Bemerkung |
|---|---|---|---|
| A Verlauf | Liste, Suche, leeren, exportieren, löschen, Anhänge | A Assistent › Verlauf | unverändert, nur der Ort in der Navigation |
| A Assistent | `history.enabled`, `store_screenshots`, `retention_days` | A Assistent › Verlauf, Abschnitt „Einstellungen“ | neben den Daten |
| A Assistent | Anbieterliste, Hinzufügen, Name, Adresse, Modell, Bildmodell, Preise, API-Schlüssel | A Assistent → Antworten | – |
| A Assistent | `local_server` und Karte „Foundry Local einrichten“ | Download: R Modelle → Lokales Sprachmodell; Anbieter: A Assistent → Antworten mit Zustandszeile | Die Karte entfällt, weil Downloads nur unter Modelle stattfinden. |
| A Assistent | `extended_metadata`, Websuche samt Schlüsseln und SearXNG, Denkaufwand, Systemprompt, Bildschirmkontext, Datensammlung, ZDR | A Assistent → Antworten | – |
| A Assistent | „Weckwort verwenden“, Auswahl, „Nur am Netzteil“ | A Assistent → Weckwort | Erklärung vor dem Schalter, Zustand mit Gründen |
| A Assistent | „Weckwort aufnehmen“ | A Assistent → Weckwort: „Neues aufnehmen in {Runtime} ›“ | Aufnahme in R |
| A Assistent | Hinweis plus „Freigaben in der Verwaltung“ | A Assistent → Weckwort, Zeile „Freigaben … In {Runtime} ändern ›“ | – |
| A Bildschirmsuche | `ocr.engine` | A Bildschirmsuche | – |
| A Bildschirmsuche | `ocr.charset` | R Texterkennung | gilt auch für die Laufzeit |
| A Bildschirmsuche | `circle.lens_handoff` | A Bildschirmsuche | – |
| A Bildschirmsuche | Modellgruppe [ocr] | R Modelle; in A die Zeile „Benötigte Module“ | – |
| A Bildschirmsuche | `runtime.ocr.enabled`, `idle_s` | R Texterkennung | einheitlicher Schalter |
| A Spracherkennung | `speech.engine` | R Modelle → Spracherkennung (nur bei mehreren Engines) | bis dahin ausgeblendet (Q2) |
| A Spracherkennung | `speech.language` | R Spracherkennung (nur mit Whisper) | bis dahin ausgeblendet (Q2) |
| A Spracherkennung | `silence_ms`, `send_after_ms` | A Assistent → Sprache | nur das Diktat nutzt sie |
| A Spracherkennung | Modellgruppe [vad, parakeet, whisper] | R Modelle → Spracherkennung | – |
| A Spracherkennung | `runtime.stt.enabled`, `idle_s` | R Spracherkennung | – |
| A Spracherkennung | Seite selbst | entfällt | Modul, keine App |
| A Sprachausgabe | `assistant.read_aloud` | A Assistent → Sprache | – |
| A Sprachausgabe | `tts.voice_de/en` mit „Probe hören“, `tts.rate` | A Assistent → Sprache (neue Schlüssel, 8) | Probe hören auch auf R Sprachausgabe |
| A Sprachausgabe | Gruppe „Stimmen“ [mimi, de, en] | R Modelle → Sprachausgabe (Decoder in den Sprachpaketen) | – |
| A Sprachausgabe | `runtime.tts.enabled`, `idle_s` | R Sprachausgabe | – |
| A Sprachausgabe | Seite selbst | entfällt | Modul, keine App |
| A Weckwort | Liste, Empfindlichkeit, Testen, Auslösungen, Neu aufnehmen, Löschen, neues Weckwort | R Weckwort | Testen ohne Zustimmungsdialog |
| A Weckwort | „Programme: Verwaltung öffnen“ | R Weckwort (Programme je Weckwort) und R Programme | – |
| A Weckwort | Modellgruppe [wakeword, vad] | R Modelle → Weckwort (VAD nur als Verweis) | – |
| A Weckwort | `runtime.wakeword.enabled`, `idle_s` | R Weckwort | – |
| A Weckwort | Seite selbst | entfällt | Modul, keine App |
| A Suche | Seite | A Schnellsuche | Name nach Q8 |
| A Suche | Warnung „Tastenkürzel belegt“ | A Schnellsuche (oben) und A Allgemein → Tastenkürzel | eine Warnung an zwei Stellen, die Einstellung an einer |
| A Suche | Notizordner mit Karten, Hinzufügen, Alle abgleichen, Neu laden, Zustimmung abwarten | A Schnellsuche → Notizordner | Ordner von {App} |
| A Suche | Modell- und Status-InfoBars | A Schnellsuche → „Benötigte Module“ und Ordnerkarten | Text „unten unter Modelle ergänzen“ wird ein Tiefenlink |
| A Suche | Modellgruppe [embed-gemma, embed-e5] mit „Verwenden“ | R Modelle → Einbettungen | – |
| A Suche | `runtime.embed.model` | R Modelle → Einbettungen | zweiter Ort entfällt |
| A Suche | `runtime.index.speed` | R Notizsuche | – |
| A Suche | `launcher.enabled`, `launcher.hotkey` | A Allgemein → Tastenkürzel | in A Schnellsuche „Öffnen mit … Ändern ›“ |
| A Suche | `launcher.apps/files/notes/photos/ask_assistant/web_search` | A Schnellsuche → „Was gefunden wird“ | – |
| A Suche | `runtime.embed.enabled/idle_s`, `runtime.index.enabled/idle_s` | R Einbettungen, R Notizsuche | – |
| A Fotos | Fotoordner, Hinzufügen, Zustimmung abwarten, Foto-Modell-InfoBar | A Schnellsuche → Fotoordner | – |
| A Fotos | Modellgruppe [photos] | R Modelle → Fotosuche | – |
| A Fotos | `runtime.index.speed` (zweites Mal) | entfällt hier | stand doppelt; einmal in R Notizsuche |
| A Fotos | `runtime.photos.enabled/idle_s` | R Fotosuche | – |
| A Fotos | Seite selbst | in A Schnellsuche aufgegangen | dieselbe App |
| A Modelle | ganze Seite: Ordner, Neu einlesen, Gruppen, Paketkarten, weitere Dateien, freier Speicher | R Modelle | einziger Ort; die eigenen Download-Aufträge der App entfallen |
| A Modelle | Knopf „Verwenden“ | R Modelle (Auswahl in der Gruppe) | – |
| A Allgemein | `hotkeys.*` | A Allgemein → Tastenkürzel | – |
| A Allgemein | `ui.theme`, `general.language` | A Allgemein → Darstellung | – |
| A Allgemein | `general.autostart` | A Allgemein → Hintergrund | dazu Zustand und „Starten“ |
| A Allgemein | „Alle Einstellungen zurücksetzen“, Info | A Allgemein | – |
| A Allgemein | Karte {Runtime} | A Allgemein → {Runtime} und Navigationseintrag „{Runtime} ↗“ | – |
| A Allgemein | „Modelle und Lizenzen“ | R Info | gehört zu den Modellen |
| A Allgemein | Ordner Protokolle, Daten, Einstellungen | A Allgemein → Ordner | – |
| A Allgemein | Ordner Modelle | R Modelle (Modellordner) | – |
| A Meldung | „Gespeichert. Der Hintergrunddienst läuft nicht …“ | neuer Text mit „Starten“ (4.3.6) | – |
| A Meldung | „Foundry Local ist eingerichtet …“ | entfällt | Einrichtung in R |
| A Meldung | Stimmenhinweis „Stimmen kommen mit dem Sprachpaket …“ | A Assistent → Sprache, wenn nur eine Stimme da ist | dazu „Eigene Stimmen in {Runtime} laden ›“ |
| A `--page` | spracherkennung, sprachausgabe, weckwort, fotos, modelle | Alias: assistent (Sprache bzw. Weckwort), schnellsuche, sonst `{Runtime}` | alte Namen bleiben gültig; die Pille nutzt `--page` (`pill.rs:65`) |

### 10.2 {Runtime}
| Heute | Element | Ziel | Bemerkung |
|---|---|---|---|
| R Module | Kartenliste | R Übersicht (Zustand) und R Module → je Modul eine Seite | Schalter nur auf der Modulseite |
| R Module | Schalter Ein/Aus | R Modulseite, Kopf | einheitliche Beschriftung |
| R Module | „Installieren ({size})“, Abbrechen, Fortschritt | R Übersicht/Modulseite → R Modelle (Gruppe, Bestätigung, Fortschritt) | ein Download-Ort |
| R Module | „Deinstallieren“ | R Modulseite, unten | Texte bleiben |
| R Module | Details: Belegt, Ordner, Stimmen, VAD, Hört zu, Genutzt von | R Modulseite, Kopfzeilen | „Genutzt von“ aus Freigaben, mit B7 auch zuletzt genutzt |
| R Modelle | Sprachen samt Hinweis | R Modelle oben; Abdeckung auch auf R Spracherkennung | – |
| R Modelle | Modell der semantischen Suche | R Modelle → Einbettungen | – |
| R Modelle | Modellpakete | R Modelle, nach Modulen gruppiert, Zustände nach 7.2 | „verwendet“ entfällt zugunsten von Bedarf × Vorhandensein |
| R Freigaben | Programme mit Ordnern, Widerrufen | R Programme | – |
| R Weckwort | Weckwörter, Statistik, Empfindlichkeit, Löschen | R Weckwort (Modulseite) | dazu Aufnehmen und Testen aus A |
| R Weckwort | Programme mit Zustimmungen, Ton entziehen, Widerrufen | R Weckwort (je Weckwort) und R Programme (je Programm) | dieselben Daten aus zwei Blickwinkeln, dieselben Aktionen |
| R Weckwort | Leer-Text „Das geht in Programmen, die Weckwörter anbieten“ | „Noch keine Weckwörter. [Neues Weckwort aufnehmen]“ | Aufnahme jetzt hier |
| R Index | Ordner mit Stand, Programme, Jetzt abgleichen | R Notizsuche und R Fotosuche | nach Art getrennt |
| R `notice` | Verbindungsprobleme | R Übersicht als Hinweis, Kurzform auf jeder Seite | – |
| R `--page` | module, modelle, freigaben, index, weckwort | übersicht, \<modul-id\>, modelle, programme, info; alte Namen als Alias (freigaben → programme, index → notizsuche); neu `--install <id>`, `--record` | wird an ein laufendes Fenster weitergereicht |
| R Dialog | Verweise „Freigaben“ und „Weckwort“ | „in {Runtime} unter ‚Programme‘“ | optional ein gemeinsamer Weckwort-Dialog (B8) |

### 10.3 Übrige
| Heute | Element | Ziel |
|---|---|---|
| Setup Willkommen | „Modelle später in der App …“ | „Modelle lädst du später in {Runtime} unter ‚Modelle‘; die App zeigt bei jeder Funktion, was fehlt.“ |
| Setup fertig (`ui.rs:487`) | „… alle zusammen auf der Seite ‚Modelle‘“ | „Die Modelle lädst du in {Runtime} unter ‚Modelle‘.“ |
| Laufzeit (`modules.rs:17`, `stt.rs:67`) | „… in der App unter ‚Modelle‘ herunterladen“ | „… in {Runtime} unter ‚Modelle‘ herunterladen“ |
| Verwaltung (`window.rs:876`) | „eigene Stimmen je Sprache unter ‚Modelle‘“ | bleibt sinngemäß, jetzt korrekt |
| Tray | „Verlauf und Einstellungen“ | bleibt (Q10: optional „{Runtime}“) |
| Explorer-Eintrag | nur im Setup erwähnt | Info-Zeile in A Schnellsuche |
| Pille | Mikrofon verweigert → Windows-Einstellungen | bleibt; derselbe Text wie 5.4 |

---

## 11. Backend-Änderungen

„Backend“ meint hier Laufzeit, Bibliotheken und Konfiguration. Alles Übrige ist Arbeit an Oberfläche oder Manager und
steht darunter.

| Nr. | Änderung | Umfang | Phase |
|---|---|---|---|
| B1 | `emberwick-models`: `Package.requires`. Download-Plan mit Abhängigkeiten; beim Entfernen bleiben Abhängigkeiten stehen, die noch gebraucht werden. Tests dazu. | klein | 2 |
| B2 | `emberwick-models`: `Module.access` (`Open` oder `Consent`), fest im Manifest | sehr klein | 1 |
| B3 | Laufzeit `tts.speak`/`tts.append`: optional `voices: {"de": id, "en": id}`. Das ist eine Stimme je Sprache, die Sprache wird weiter Satz für Satz erkannt (`parse_speak`, `tts.rs:247ff.`). Dazu die Doku in `docs/runtime-api.md`. | klein | 5 |
| B4 | Konfiguration: `[assistant] voice_de`, `voice_en`, `speech_rate`; Migration aus `[tts]` (Schema 3). Ohne Angabe wählt die Laufzeit automatisch. | klein | 5 |
| B5 | `emberwick-core`: `privacy::microphone()` liest den ConsentStore (6.2). Die Laufzeit meldet Zugriff verweigert beim Weckwort als `error` mit `reason: "microphone_denied"`. | klein | 3 |
| B6 | Foundry-CLI-Code (`crates/net/src/foundry.rs`: `Cli`, `setup`, `download`, Cache) nach `emberwick-models` verschieben; `ensure` bleibt beim Assistenten | mittel (Verschieben, kein neues Verhalten) | 6 |
| B7 | optional: Die Laufzeit merkt sich je Programm die zuletzt genutzten Module, nur im Speicher. `runtime.status` bekommt `programs: [{name, exe, dir, modules, last_ms, connected}]` (`clients` bleibt die Zahl der Verbindungen). Ersetzt `users()` (`window.rs:784-804`). | klein | 7 |
| B8 | optional: gemeinsamer Weckwort-Dialog. `wakeword.request` mit `audio:true` legt eine Anfrage mit beiden Fragen an; `runtime.consent.answer` nimmt `audio: bool`. | klein bis mittel | 3 oder später |
| B9 | **Erledigt (25.12.).** Die eigenen Apps beachten `runtime.ocr.enabled` und `runtime.stt.enabled` auch im eigenen Prozess und zeigen sonst „{Modul} ist in {Runtime} ausgeschaltet [Öffnen]“ (`Module::off_hint`); „Öffnen“ startet {Runtime} mit `--page ocr` bzw. `--page stt` (`emberwick_runtime_client::spawn_manager`). Bildschirmsuche: Overlay ohne Texterkennung, Hinweis oben statt „Kreise etwas ein …“, Einkreisen geht weiter. Assistent: Diktat und „Als Text“ zeigen den Hinweis als Banner. Ausgeschaltete Module gelten auch für die eigenen Apps als „nicht gebraucht“ (7.2). | klein | 7 |
| B10 | Texte der Laufzeit (`modules.rs:17`, `stt.rs:67`) verweisen auf {Runtime} | sehr klein | 2 |

Oberfläche und Manager, ohne Backend:
- **F1**: „verwendet“ wird zu Bedarf × Vorhandensein (App und Manager).
- **F2**: {Runtime} reicht `--page`, `--install` und `--record` an das laufende Fenster weiter, etwa wie
  `apps/emberwick-app/src/instance.rs`.
- **F3**: neue Seiten in {Runtime}.
- **F4**: {Runtime} bekommt die Weckwort-Aufnahme. Abhängigkeit von `emberwick-speech`: `ort` lädt die DLL erst bei
  Bedarf (`load-dynamic`), also kein zusätzlicher Arbeitsspeicher.
- **F5**: {App} bekommt die neue Navigation, die Zuordnung in `layout.rs`, die Modulzeilen und `Client::connect()`
  ohne Start.
- **F6**: Die Stimmenliste wird neu gelesen, sobald die Seite erscheint (`Voices::installed()` nicht nur in `init`).
- **F7**: Zustand des Hintergrundprozesses in Allgemein, dazu der neue Toast.
- **F8**: Whisper und `speech.language` werden ausgeblendet, solange Whisper nicht einkompiliert ist.

Am Hintergrundprozess ändert sich nichts. Die Grenze von 5 MB im Leerlauf ist nicht berührt.

---

## 12. Offene Fragen mit Empfehlung

| Nr. | Frage | Empfehlung |
|---|---|---|
| Q1 | Soll es für Programme ohne Stimmwahl eine Standardstimme als Einstellung geben? | **Nein.** Automatisch die erste eigene Stimme je Sprache, sonst Windows. Eine zweite Stimmauswahl neben der des Assistenten würde genau die Frage „welche gilt?“ wieder aufwerfen. |
| Q2 | Whisper ausblenden oder ganz entfernen? | **Ausblenden**, solange nicht einkompiliert: Paket, `speech.engine` und `speech.language`. Ob es ganz entfällt, ist eine eigene Entscheidung (`PLAN.md`, offener Punkt). |
| Q3 | Lokales Sprachmodell als echtes Laufzeit-Modul (`llm.endpoint`)? | **Ja, umgesetzt 27.12.** Zuerst nur der Download unter Modelle (Phase 6), dann das Modul `llm`: offen wie Foundry selbst, ohne Zustimmung; der Schalter gilt auch für den Assistenten (wie B9). |
| Q4 | Soll der Modulschalter bei Texterkennung und Spracherkennung auch die eigenen Apps abschalten? | **Ja (B9)**, dann bedeutet „Aus“ überall dasselbe. Werte bleiben bei der Migration; wer sie unter dem alten Text „Für andere Programme freigeben“ ausgeschaltet hat, sieht in der App einen klaren Hinweis mit „Öffnen“. Umgesetzt mit B9, der Ausnahmetext (5.3) ist entfallen. |
| Q5 | `speech.silence_ms`/`send_after_ms` nach `[assistant]` umbenennen? | **Nein, vorerst nicht.** Nur die Oberfläche verschieben. Die Stimmen dagegen schon (B4), weil sie das Verhalten der Laufzeit ändern. |
| Q6 | Darf die App selbst herunterladen, oder nur verweisen? | **Nur verweisen**, über `--install <modul>`. Ein Klick in der App, Bestätigung und Fortschritt an einem Ort, eine Warteschlange. |
| Q7 | Weckwörter nur in {Runtime} aufnehmen? | **Ja.** Sie gehören dem Nutzer und nicht dem Assistenten; dort braucht der Test keine Zustimmung. Der Assistent verweist mit `--record`. |
| Q8 | Name des Launchers? | **„Schnellsuche“ / „Quick search“** als Konstante `app::LAUNCHER`, analog zu `app::ASSISTANT`. „Launcher“ ist auf Deutsch Fachjargon, und „Suche“ verwechselt man mit der Windows-Suche. Der Config-Abschnitt `[launcher]` bleibt. |
| Q9 | Modul „Semantische Suche“ umbenennen? | **„Notizsuche“ / „Note search“**: Der Nutzer sucht Notizen, nicht „Semantik“; passt zu „Fotosuche“. Nur die Namen im Manifest ändern sich. |
| Q10 | {Runtime} im Tray-Menü? | **Optional, eher nein.** Startmenü und der Eintrag in {App} reichen. Der Tray gehört zu {App}. |
| Q11 | Explorer-Eintrag abschaltbar machen? | **Vorerst nein**, nur eine Info-Zeile in der Schnellsuche. Ein Schalter bräuchte Registrierung zur Laufzeit; das ist eigene Arbeit (`packaging/README.md`). |
| Q12 | Gemeinsamer Weckwort-Dialog (B8)? | **Ja, aber nach Phase 3.** Die Erklärung vor dem Schalter löst das Hauptproblem schon. |
| Q13 | Assistent als lange Seite oder mit Abschnitten? | **Vier Unterseiten in der Seitenleiste** (Verlauf, Antworten, Sprache, Weckwort), entschieden am 25.12. mit dem Verlauf als Unterseite. Die Seite hätte sonst über 30 Zeilen, und Weckwort sowie Stimme gingen unter. |
| Q14 | Soll die Übersicht in {Runtime} Schalter haben? | **Nein**, nur Zustände. Ein Ort je Schalter; versehentliches Abschalten in einer Liste wird vermieden. |

---

## 13. Umsetzungsphasen

Jede Phase lässt sich für sich bauen und prüfen. Die Reihenfolge ergibt sich daraus, dass die App ihre Modell- und
Weckwort-Seiten erst abgibt, wenn {Runtime} sie hat.

| Phase | Inhalt | Prüfung |
|---|---|---|
| 0: Sofortkorrekturen | F1 (Paketzustand), F6 (Stimmenliste), F7 (Hintergrundprozess und Toast), F8 (Whisper ausblenden), einheitliche Schalter-Beschriftung und Hilfe in App und Manager (5.3, mit Ausnahmetext) | Unit-Tests für die Zustandsabbildung; Schnappschüsse der betroffenen Seiten mit `--lang de/en`; Übersetzungstest (.po) |
| 1: {Runtime} neu gliedern | F2, F3, B2: Seitenleiste mit Übersicht, Modulen, Modelle (vorerst wie heute), Programme, Info; Modulseiten nach Vorlage; Index nach Notiz- und Fotosuche; Freigaben und Weckwort-Programme nach Programme; `--page <modul>` mit Aliasen; ein Name | `--demo --snapshot` je Seite, hell und dunkel, de und en; `--bench` für das erste Bild; Test, dass alte `--page`-Namen funktionieren |
| 2: Modelle an einem Ort | B1, B10, Modelle-Seite nach Modulen mit Bedarf × Vorhandensein, Decoder in den Sprachpaketen, Entfernen, `--install <modul>`; in der App entfallen Modellseite und Modellgruppen, dafür kommen Modulzeilen mit Tiefenlink (`Client::connect()`); Setup-Texte | Tests für `requires` (Download-Plan, Entfernen); Schnappschüsse; Probe-Download eines kleinen Pakets (VAD 2,2 MB) über `--install` in einem Test-Datenordner |
| 3: Weckwort in {Runtime} | F4, B5: Aufnehmen, Testen, Empfindlichkeit, Statistik auf der Modulseite; App-Seite Weckwort entfällt; Assistent → Weckwort mit Erklärung, Zuständen und Mikrofonzeile; optional B8 | Aufnehmen und Testen in {Runtime} ohne Zustimmungsdialog (Demo und echte Laufzeit mit Test-Datenordner); Ablauf Einschalten → Dialog → „Hört zu“; Schnappschüsse |
| 4: {App} neu gliedern | F5: Navigation (Assistent mit den Unterseiten Verlauf, Antworten, Sprache, Weckwort; Bildschirmsuche, Schnellsuche, Allgemein, {Runtime} ↗), `layout.rs`, Verlaufs-Einstellungen, Tastenkürzel zentral, „Öffnen mit“-Zeilen, `--page`-Aliase; `app::LAUNCHER` | Schnappschuss jeder Seite und jedes Abschnitts in de und en; Test, dass jede Einstellung aus `config.rs` genau einer Seite zugeordnet ist (Erweiterung des bestehenden Schema-Tests); `--page`-Test |
| 5: Stimme je Anfrage | B3, B4 mit Migration; der Assistent schickt `voices` und `rate`; der Windows-Weg liest `[assistant]` | Unit-Tests `parse_speak` (Stimme je Sprache, gemischte Sprache), Migrationstest Schema 2 → 3, kurzer Hörtest |
| 6: Lokales Sprachmodell unter Modelle | B6; Gruppe „Lokales Sprachmodell“ mit Bestätigung, Schritten, Zuständen; Anbieter „Auf diesem Gerät“ mit Zustandszeile; SetupCard und `foundry_setup.rs` entfallen | Tests über den vorhandenen `Cli`-Trait (ohne Foundry und winget); Schnappschuss |
| 7: optional | B7 (zuletzt genutzt), B9 (eigene Apps beachten den Schalter, erledigt), Laufzeit-Modul `llm` (Q3) | je nach Teil |

Abhängigkeiten zwischen den Phasen:
- Phase 2 setzt Phase 1 voraus, Phase 3 setzt Phase 1 voraus.
- Phase 4 setzt Phase 2 und 3 voraus, weil die App ihre Modelle und den Weckwort-Teil erst abgibt, wenn {Runtime} sie
  hat.
- Phase 5 und 6 sind unabhängig von 4.

---

## 14. Nachtrag 27.12.: Apps ein- und ausschalten, Tastenkürzel je App, Verlauf fortsetzen

Anlass, Wünsche des Nutzers nach dem Test von 0.1.3:
- Jede App bekommt ganz oben einen Schalter, mit dem sie ein- und ausgeschaltet wird.
- Der Abschnitt „Tastenkürzel“ in Allgemein löst sich auf. Jede App bekommt dasselbe Feld für ihr Tastenkürzel. Dort
  ist auch die Copilot-Taste wählbar, und für jede Taste und Kombination gilt „kurz drücken“ oder „gedrückt halten“.
- Im Verlauf lässt sich eine Unterhaltung mit einem normalen Eingabefeld fortsetzen, und der Verlauf folgt neuen
  Unterhaltungen sofort, nicht erst nach einem Neustart der App.
- Websuche: „Verbindung testen“. Nach jeder Antwort mit Websuche eine Quellenliste.
- Ohne Internet antwortet der Assistent auf Wunsch mit dem lokalen Sprachmodell.

Diese Entscheidung ersetzt 4.2 („Die Tastenkürzel bleiben zentral in Allgemein“) und die Zeile „Tastenkürzel“ in
4.3.5. Der Grund von damals, dass Copilot-Taste und zusätzliches Kürzel Aktionen auf mehrere Apps verteilen und
Konflikte nur im Ganzen sichtbar sind, entfällt: Jedes Kürzel gehört genau einer App, und ein Konflikt wird an dem Feld
gezeigt, das ihn verursacht.

### 14.1 Inventar (betroffen)

| Element | Ort heute | Backend |
|---|---|---|
| Copilot-Taste an/aus, Kurz drücken, Gedrückt halten, Ersatz-Hook, zusätzliches Kürzel samt Aktion | Allgemein › Tastenkürzel (`overrides.rs` `hotkeys.*`) | `[hotkeys]`; Hintergrundprozess `daemon/mod.rs`: Fast Path, Hook, `press.rs` (Tippen/Halten für das zusätzliche Kürzel) |
| Schnellsuche an/aus und ihr Kürzel, Warnung „Tastenkürzel belegt“ | Allgemein › Tastenkürzel | `launcher.enabled`, `launcher.hotkey`; `QueryLauncherHotkey` |
| „Öffnen mit: …  Ändern ›“ | Antworten, Bildschirmsuche, Schnellsuche (`open_with.rs`) | – |
| Tray-Einträge Assistent, Bildschirmsuche | `daemon/tray.rs` | – |
| „Assistent fragen“ in der Schnellsuche | `launcher/view.rs` | `launcher.ask_assistant` |
| Explorer-Eintrag „Mit {App} durchsuchen“ | `emberwick-shell` | liest die Einstellungen schon (Sprache) |
| Weckwort öffnet den Assistenten | Hintergrundprozess `daemon/wake.rs` | `wakeword.enabled` |
| Setup: ohne Copilot-Taste ein freies Kürzel „wie die Copilot-Taste“; Abschlusstext | `emberwick-setup` `install.rs`, `ui.rs` | `hotkeys.*` |
| Verlauf: Liste, Unterhaltung; liest nur beim Start und bei einer Suche | `history.slint`, `src/history.rs` | Verlaufsdatenbank |
| Websuche: Dienst, SearXNG-Felder, Schlüsselkarten | Antworten | `assistant.web.*`, Anmeldeinformationsverwaltung |
| Quellen unter der Antwort, nur wenn die Antwort selbst keinen Link enthält | Pille (`sources_block`) | `ChatEvent::Source` |

### 14.2 Begriffe

- **Tastenkürzel**: eine Taste oder Kombination, die eine App öffnet; die Copilot-Taste ist eine davon.
- **Kurz drücken / Gedrückt halten**: die Art des Drückens, als Auswahl direkt neben der Taste (ohne eigene
  Beschriftung). Bei Kombinationen gilt ab 0,3 s ein Druck als Halten; bei der Copilot-Taste entscheidet Windows
  (Fast Path) bzw. der Hook (0,4 s).
- **Ein/Aus** einer App: Aus heißt, nichts öffnet sie mehr und nichts lauscht für sie (Kürzel, Weckwort samt
  Mikrofon, Tray, „Assistent fragen“ in der Schnellsuche, „Fragen“ in der Bildschirmsuche, Explorer-Eintrag, Eingabefeld
  im Verlauf). Ihre Einstellungen bleiben; ihre Kürzel zählen weiter für Konflikte, damit das Einschalten nie
  kollidiert. Die Ordner der Notizsuche gehören dem Modul und werden weiter abgeglichen.

### 14.3 Zielstruktur

```
Assistent › Antworten   ┌ ⏻ Assistent                                         [Ein] ┐   (assistant.enabled)
                        │ Tastenkürzel                                               │   (assistant.shortcuts)
                        │   [Copilot-Taste    ] [Gedrückt halten ▾] [Aufnehmen] [🗑] │
                        │   + Weiteres Tastenkürzel                                  │
                        │   ⓘ nur wenn eine andere App dieselbe Taste fürs Halten hat:│
                        │     „Gedrückt halten öffnet die Bildschirmsuche; Zuhören,  │
                        │     solange du hältst, gibt es so nicht.“                  │
                        └ Außerdem öffnet ihn das Weckwort „Hey Jarvis“.    Ändern › ┘   (→ Assistent › Weckwort)
                        Benötigte Module … (wie bisher), dann die Antwort-Einstellungen
Bildschirmsuche         ⏻ Bildschirmsuche [Ein] · Tastenkürzel [Copilot-Taste] · Auslösen [Kurz drücken]
Schnellsuche            ⏻ Schnellsuche [Ein] · Tastenkürzel [Alt+Leertaste] · Auslösen [Kurz drücken]
                        ▲ Tastenkürzel belegt (nur wenn ein anderes Programm es hat)
Allgemein › Hintergrund {App} im Hintergrund · Beim Anmelden starten · Copilot-Taste direkt abfangen (bisher Ersatz-Hook)
Allgemein › Tastenkürzel  entfällt
```

Das Feld „Tastenkürzel“ ist für jede App dasselbe:
- „Aufnehmen“ nimmt eine Kombination auf; die Art des Drückens bleibt, wie sie war (aus der Dauer geraten würde ein
  schneller Druck das Zuhören beim Halten unbemerkt abschalten). Während der Aufnahme pausiert der Hintergrundprozess
  seine Kürzel, sonst öffnete Alt+Leertaste die Schnellsuche statt aufgenommen zu werden; nach 30 s ohne Ende nimmt er
  sie von selbst wieder auf.
- Während der Aufnahme bietet das Feld „Copilot-Taste“ an: Windows reicht diese Taste nicht an ein Fenster weiter,
  sondern an die App, die in den Windows-Einstellungen für sie gewählt ist.
- Gespeichert wird eine Liste je App (`shortcuts`), meist mit einem Eintrag; so geht bei der Migration kein Kürzel
  verloren. Die Copilot-Taste heißt in der Datei `copilot`, Kombinationen stehen wie bisher deutsch.
- Mit der Copilot-Taste zeigt das Feld: „{App} muss in den Windows-Einstellungen als App für die Copilot-Taste gewählt
  sein.“
- Hat eine andere App dieselbe Taste mit derselben Art des Drückens, ist das ein Fehler an beiden Feldern („Schon
  für die Bildschirmsuche vergeben“), Speichern ist gesperrt, und die Leiste zum Speichern nennt den Konflikt mit
  der Seite, weil er auf einer anderen Seite stehen kann. Dieselbe Taste mit kurz und halten für zwei Apps ist erlaubt
  (Standard); jedes der beiden Felder nennt dann die andere App.

Ab Werk wie bisher: Assistent mit Copilot-Taste gedrückt halten (Zuhören, solange gehalten), Bildschirmsuche mit
Copilot-Taste kurz drücken, Schnellsuche mit Alt+Leertaste kurz drücken.

Zustände eines Kürzels:

| Zustand | Was der Nutzer sieht | Weiter mit |
|---|---|---|
| Kein Kürzel | „Kein Kürzel“ | Aufnehmen |
| Doppelt vergeben | Fehler am Feld, Speichern gesperrt | anderes Kürzel oder andere Art des Auslösens |
| Von einem anderen Programm belegt | Warnung über dem Feld (wie heute bei der Schnellsuche, jetzt für jede App) | anderes Kürzel |
| App aus | Schalter „Aus“; Kürzel bleibt sichtbar und änderbar | einschalten |
| Hintergrundprozess läuft nicht | Zustand in Allgemein › Hintergrund, Toast beim Speichern (4.3.6) | Starten |

### 14.4 Verhalten des Hintergrundprozesses

Die Art des Drückens entscheidet nur, welche App den Druck bekommt, wenn zwei Apps dieselbe Taste haben. Je Taste
gibt es höchstens ein Ziel für „kurz“ und eines für „halten“ (nur eingeschaltete Apps):
- Ein einziges Ziel bekommt den echten Druck: Bildschirmsuche und Schnellsuche öffnen sofort, der Assistent öffnet beim
  Tippen und hört beim Halten zu, bis losgelassen wird, gleich ob „kurz“ oder „halten“ eingestellt ist.
- Zwei Ziele: Der Prozess wartet bis zum Loslassen oder bis zur Schwelle; Tippen startet das Ziel für „kurz“, Halten
  das Ziel für „halten“ (der Assistent hört dann zu).
- Der Hinweis zum Zuhören erscheint deshalb nur, wenn der Assistent „kurz“ hat und eine andere eingeschaltete App
  dieselbe Taste fürs Halten.

Bei der Copilot-Taste unterscheidet Windows selbst zwischen Tippen und Halten (Fast Path), sonst der Hook.

### 14.5 Verlauf

- Unter einer geöffneten Unterhaltung steht ein Eingabefeld „Unterhaltung fortsetzen …“ mit „Senden“. Die Antwort
  erscheint in der Unterhaltung, während sie entsteht, mit „Stopp“. Es antwortet der aktive Anbieter (ohne Internet der
  lokale, wenn eingestellt) mit Websuche wie in der Pille; den Bildschirm gibt es hier nicht, Diktat und Vorlesen wie
  in der Pille schon (14.12). Bei Unterhaltungen der Bildschirmsuche geht nur der Text mit.
- Zustände: kein Schlüssel oder Anbieterfehler (Meldung unter der Antwort, wie in der Pille), Assistent aus (Feld
  gesperrt, Hinweis mit Link zu Antworten), Verlauf aus (Feld gesperrt, der bekannte Hinweis), Fenster wird während
  einer Antwort geschlossen (die Antwort wird als abgebrochen gespeichert). Die Pille schreibt nie in alte
  Unterhaltungen, also schreiben nie zwei Programme in dieselbe.
- Die Quellen stehen als Teil der Antwort in der Datenbank; Verlauf und Export zeigen sie also auch.
- Liste und offene Unterhaltung folgen Änderungen aus Pille und Bildschirmsuche innerhalb einer Sekunde, ohne die
  Scrollposition zu verlieren.

Dafür ziehen Anbieterwahl, Schlüssel, Websuche, Anfrage und Verlaufsschreiber aus `apps/emberwick/src/assist/` in die
Bibliothek `crates/assist` (`emberwick-assist`); Pille und App nutzen sie beide.

### 14.6 Websuche und lokales Modell

- Antworten › Websuche bekommt nach den Feldern des Dienstes die Zeile „Verbindung testen“ mit Ergebnis darunter
  („Verbunden mit SearXNG: 5 Treffer in 0,8 s“ oder der genaue Fehler: Adresse, Anmeldung, JSON-Format von SearXNG,
  Kontingent). Sie nimmt die Werte des Formulars, auch ungespeicherte, und die gespeicherten Schlüssel; bei Brave und
  Tavily kostet der Test eine Suchanfrage, das steht in der Hilfe. Die Schlüsselkarten dieser Dienste haben keine
  eigene Prüfung (sie wäre ebenso eine bezahlte Suche), es bleibt also eine Handlung.
- Neue Einstellung „Ohne Internet“ (`assistant.offline_provider`, ab Werk leer = aus, wie vom Nutzer gewünscht) bei
  den Anbietern: eine Auswahl aus „Nicht wechseln“ und den Anbietern der Liste, die auf diesem Gerät laufen. Ohne
  Internet antwortet der gewählte, und Pille bzw. Verlauf sagen das. Ob Internet da ist, sagt Windows
  (`GetNetworkConnectivityHint`, ohne Anfrage; ein Captive Portal zählt als offline). Gibt es keinen lokalen Anbieter,
  sagt die Zeile, wie man einen hinzufügt. Ist Foundry Local in {Runtime} ausgeschaltet, gilt es nicht als
  verfügbar. Offline gibt es keine Websuche und kein Bildschirmbild, nur den erkannten Text.
- Quellen: Nach jeder Antwort, für die gesucht wurde, steht die Liste der gelesenen Seiten, sonst der Suchtreffer, auch
  wenn die Antwort selbst Links enthält.

### 14.7 Vorausschau

- Eine weitere App (etwa ein Diktat) bekommt denselben Kopf: Schalter, Tastenkürzel, Auslösen.
- Ein zweites Kürzel je App passt als Liste in denselben Kopf (gebaut, siehe 14.11).
- Weitere Arten des Auslösens (Doppeltippen) wären weitere Werte von „Auslösen“.

### 14.8 Zuordnung alt → neu

| Alt | Neu | Warum |
|---|---|---|
| `hotkeys.copilot_key`, `tap_action`, `hold_action` | Einträge in `assistant.shortcuts`, `circle.shortcuts` mit `keys = "copilot"` und `press` | Kürzel gehören der App |
| `hotkeys.extra_hotkey`, `extra_hotkey_action` | Kürzel der Apps, die es auslöste | ebenso |
| `hotkeys.hook_fallback` | bleibt, Allgemein › Hintergrund | gilt für die Taste, nicht für eine App |
| `launcher.hotkey` | Eintrag in `launcher.shortcuts` (`press = "tap"`) | einheitlich |
| `launcher.enabled` | bleibt, Kopf der Schnellsuche | – |
| – | `assistant.enabled`, `circle.enabled` | neue Schalter |
| – | `assistant.offline_provider` | neu |
| „Öffnen mit“ | Kopf jeder App; beim Assistenten bleibt eine Zeile für das Weckwort | – |
| Allgemein › Tastenkürzel | entfällt | – |

Migration Schema 3 → 4, ohne Verlust: Mit `copilot_key = true` bekommt eine App die Copilot-Taste mit der Art, für
die sie eingetragen war (halten vor tippen, wenn beides); mit `false` keine. Das zusätzliche Kürzel kommt dazu, für
jede App, die es auslöste: „Wie die Copilot-Taste“ übernimmt deren Verteilung, „Assistent“ wird „gedrückt halten“,
„Bildschirmsuche“ „kurz drücken“. `launcher.hotkey` wird ein Eintrag mit „kurz“. Installierte Version und
Entwicklerstand teilen die Datei; eine ältere Version liest die neuen Schlüssel nicht und nimmt ihre Standardwerte.
Das Setup setzt auf Rechnern ohne Copilot-Taste statt der Copilot-Taste ein freies Kürzel ein, für Assistent (halten)
und Bildschirmsuche (kurz) dasselbe.

### 14.10 Nach dem Review (27.12.) entschieden

- Kopf je App als eigener Block (`Block::Head(App)`), damit der Test „jede Einstellung hat genau einen Ort“ auch
  künftige Apps abdeckt; `hotkeys.hook_fallback` zieht nach Allgemein › Hintergrund, `Block::Shortcuts` entfällt.
- Der Kopf des Assistenten bleibt auf Antworten. Verlauf, Sprache und Weckwort zeigen, solange er aus ist, oben
  „Der Assistent ist ausgeschaltet.“ mit „Einschalten ›“ (führt zu Antworten); die Weckwort-Seite zusätzlich den
  Zustand „aus, weil der Assistent aus ist“.
- Der Hintergrundprozess meldet je App, ob ihre Kombinationen registriert sind; „belegt“ steht dann an jedem
  betroffenen Feld, nicht nur bei der Schnellsuche. Die Zeile „Copilot-Taste direkt abfangen“ gilt nur, wenn eine
  eingeschaltete App die Copilot-Taste hat; das Feld mit der Copilot-Taste verweist darauf und auf die
  Windows-Einstellungen.

### 14.9 Phasen

1. Einstellungen, Migration, Hintergrundprozess, Setup (ohne neue Oberfläche bleibt die App bedienbar, weil die
   alten Zeilen bis Schritt 2 durch die neuen ersetzt werden).
2. Köpfe der drei Apps, Allgemein ohne Tastenkürzel, Tray, „Assistent fragen“, Explorer-Eintrag.
3. `crates/assist`, Verlauf fortsetzen, Verlauf live.
4. Verbindung testen, Quellen, lokales Modell ohne Internet.

### 14.11 Gebaut (28.12.)

Alle vier Phasen sind gebaut; Schnappschüsse in de/en von Antworten, Bildschirmsuche, Schnellsuche, Allgemein, einem
Konflikt, der Aufnahme und dem Verlauf mit ausgeschaltetem Assistenten.

- Abweichend von 14.7 ist jedes Kürzel gleich eine Liste (`shortcuts`): die erste Zeile heißt „Tastenkürzel“, jede
  weitere „Weiteres Tastenkürzel“, darunter „Hinzufügen“. Leere Einträge werden nicht gespeichert; ohne Eintrag
  bleibt eine leere Zeile zum Aufnehmen.
- Die Copilot-Taste wählt man während der Aufnahme mit dem Knopf „Copilot-Taste“ (Windows gibt sie keinem Fenster).
  Solange aufgenommen wird, lässt der Hintergrundprozess die Kürzel durch (`PauseShortcuts`, nach 30 s von selbst
  wieder an), sonst öffnete Alt+Leertaste die Schnellsuche, statt aufgenommen zu werden.
- Konflikte (gleiche Tasten und gleiche Art, auch bei ausgeschalteten Apps) stehen rot an beiden Feldern und
  sperren das Speichern; die Speicherleiste nennt die Seiten. Hinweise am Feld: was die andere Art öffnet, beim
  Assistenten mit „kurz drücken“ und einer haltenden App, dass Zuhören beim Halten so nicht geht; bei der
  Copilot-Taste der Weg in die Windows-Einstellungen.
- „Belegt“ fragt die App nach dem Start, beim Öffnen einer App-Seite und nach dem Speichern je App ab
  (`QueryShortcuts`); es gilt für die gespeicherten Kürzel.
- Offen: Doppeltippen (14.7) und eine eigene Seite je weiterer App.

### 14.12 Nachtrag 30.12.: Sprechen im Verlauf

Platzprüfung: Mikrofon und „Vorlesen beenden“ gehören in die Zeile des Eingabefelds unter der offenen Unterhaltung
(14.5), denn sie füllen dieses Feld bzw. betreffen die Antwort darauf. Eigene Einstellungen gibt es nicht: Es gelten
die der Seite Sprache (Diktat-Zeiten, Vorlesen, Stimmen, Tempo), die deren einziger Ort bleibt.

- Zeile: Feld · Mikrofon · „Vorlesen beenden“ (Symbol mit Tooltip wie in der Pille, nur, solange vorgelesen wird) ·
  Senden bzw. Stopp.
- Mikrofon wie in der Pille: Ein Klick hört zu (Knopf in der Akzentfarbe mit einem Rand, der dem Pegel folgt,
  Platzhalter „Ich höre zu …“). Die erkannten Wörter erscheinen im Feld hinter dem, was schon getippt war; nach der
  Pause (`speech.send_after_ms`) wird gesendet. Ein zweiter Klick beendet das Zuhören und sendet das Gehörte. Tippen,
  Enter oder eine andere Unterhaltung beenden das Zuhören; das Gehörte bleibt im Feld.
- Vorlesen nach `assistant.read_aloud` (ab Werk „Wenn die Frage gesprochen wurde“): beginnt mit dem ersten fertigen
  Satz, über die Laufzeit mit ihren Stimmen oder mit den Windows-Stimmen, wie in der Pille. Wie dort beenden eine neue
  Frage, eine abgebrochene oder fehlgeschlagene Antwort, ein neues Diktat und Tippen das Vorlesen.
- Das Weckwort pausiert, solange das Feld zuhört oder vorliest, wie bei offener Pille.
- Zustände, als schließbarer Hinweis über dem Feld: Spracherkennung in {Runtime} ausgeschaltet → „Öffnen“ (Modulseite,
  wie in den anderen Programmen, B9); Modelle fehlen → „Installieren ›“; Mikrofon von Windows verweigert → „Windows-Einstellungen öffnen“;
  kein Mikrofon oder belegt → Hinweis, Tippen geht weiter; Vorlesen fehlgeschlagen → Hinweis. Assistent aus, Verlauf
  aus oder eine laufende Antwort sperren das Mikrofon wie das Feld.
- Technik: `voice` und `read_aloud` ziehen aus der Pille in `crates/assist`, beide Programme nutzen denselben Code. Die
  App erkennt die Sprache im eigenen Prozess (die Rolle App liest dafür `onnxruntime.dll`). Entwicklungsläufe lesen
  stumm vor und fragen die Laufzeit nicht; `--dictate-wav <datei>` diktiert eine Testdatei statt des Mikrofons.
- Vorausschau: „Vorlesen“ an jeder Antwort einer Unterhaltung (wie der Knopf der Pille) passt zu den Aktionen der
  Nachricht neben „Kopieren“.

---

## Anhang A: Antworten auf Nebenfragen des Nutzers

### A.1 Sind die Ergebnisse der Fotoverschlagwortung in der Schnellsuche enthalten?
Ja, Fotos erscheinen in der Schnellsuche (`launcher.photos`, ab Werk an), aber nicht über die Schlagwörter:
- Die Schnellsuche fragt standardmäßig „nach Bedeutung“ (`mode = "semantic"`, `apps/emberwick/src/launcher/photos.rs:158`).
  Dafür vergleicht SigLIP 2, dasselbe Modell, das auch die Schlagwörter vergibt, die Anfrage mit jedem Foto. „Katze“
  findet also Katzenfotos, auch wenn das Wort nicht unter den Schlagwörtern steht.
- Die Schlagwörter selbst werden nur durchsucht, wenn das Fotomodell fehlt oder aus ist (`mode = "keyword"`,
  `photos.rs:170-176`).
- Jedes Ergebnis bringt seine Schlagwörter mit (`docs/runtime-api.md:1071-1074`).

### A.2 Warum kam „Der Hintergrunddienst läuft nicht“, und ist das schlimm?
- **Was passiert ist:** Laut `%LOCALAPPDATA%\Emberwick\logs\app.log` endete der Hintergrundprozess (PID 30460) am
  25.12. um 00:37:42 mit Exit-Code 1. In `daemon.log` steht dazu keine eigene Zeile.
- **Was das bedeutet:** Exit-Code 1 ohne Protokoll heißt: Der Prozess wurde von außen beendet (`TerminateProcess`
  bzw. Task-Manager oder `taskkill`). Ein Absturz hätte einen NTSTATUS-Code und einen Panic-Eintrag, ein „Beenden“ aus
  dem Tray oder dem Setup den Code 0 (`apps/emberwick-app/src/daemon.rs:1-7`; das Setup beendet über
  `ipc::send_to_daemon(Quit)`, `uninstall.rs:35-37`).
- **Warum der Toast kam:** Die App startet den Hintergrundprozess nur beim eigenen Start (`main.rs:183-186`). Danach
  meldete jedes Speichern (00:41:46 und 00:41:59) den Toast.
- **Ist das schlimm?** Für die Daten nicht: Gespeichert war alles. Bis zum nächsten Start reagierten aber
  Tastenkürzel, Copilot-Taste und Weckwort nicht.
- **Folge im Plan:** Zustand und „Starten“ in Allgemein, ein verständlicher Toast (4.3.5, 4.3.6).

### A.3 Lädt Foundry Local jetzt das Modell herunter?
Nein. Das Hinzufügen der Vorlage „Foundry Local“ legt nur einen Anbieter an (127.0.0.1:5273, `phi-4-mini`).
Installation und Download startet erst „Einrichten …“. Im Protokoll steht keine Zeile „Foundry Local wird
eingerichtet“ (`foundry_setup.rs:121`); eingerichtet ist also nichts. Beim ersten Fragen versucht der Assistent,
Foundry zu starten und das Modell zu laden (`crates/net/src/foundry.rs:204-206`, `assist/chat.rs:153`); ohne
installiertes Foundry schlägt das fehl. Im Zielbild steht das Modell unter „Modelle“ mit Größe, Knopf und Fortschritt
(7.5).

### A.4 Ist der Audio-Decoder eine Abhängigkeit von „Deutsch“ und „Englisch“?
Ja. Beide Pocket-Sprachpakete brauchen `tts-pocket-mimi` (41 MB), der aus der Ausgabe des Sprachmodells Ton macht. Er
wird einmal geladen und von beiden geteilt. Heute steht das nur im Hilfetext; künftig steckt er in der Größe des
ersten Sprachpakets (7.3).

### A.5 Wie wählt man heute eine Pocket-Stimme?
In der App unter „Sprachausgabe“, bei „Stimme Deutsch“ bzw. „Stimme Englisch“. Nach einem Pocket-Download erscheinen
die Stimmen dort erst, wenn die App neu gestartet wird (Befund 5). Außerdem muss das Modul Sprachausgabe eingeschaltet
sein. Künftig steht die Auswahl im Assistenten unter „Sprache“ und ist sofort aktuell.
