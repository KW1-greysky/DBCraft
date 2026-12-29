# Regeln für Agenten in DBCraft

Zuerst lesen: `docs/HANDOFF.md` (letzter Arbeitsschritt, nach jedem Zwischenschritt aktualisieren), dann
`docs/UEBERGABE.md` (aktueller Stand, Arbeitsweise), dann `docs/KONZEPT.md`.

## Arbeitsweise
- Mit dem Inhaber auf Deutsch kommunizieren. Code, Bezeichner und Kommentare auf Englisch.
- Ein Branch pro Feature. Nach `main` wird nur mit ausdrücklicher Freigabe des Inhabers gemergt.
- Nach jedem erfolgreichen Zwischenschritt: `docs/HANDOFF.md` überschreiben (Aufgabe, erledigt, nächster Schritt).
  Nach jedem abgeschlossenen Schritt: `docs/UEBERGABE.md` aktualisieren und eine Zeile an `docs/VERLAUF.md`
  **anhängen** (dort nie etwas löschen oder umschreiben).
- Nur melden, was wirklich gelaufen ist: Build, Clippy, Tests und Screenshots. Was nicht lief, auch so benennen.
- Nicht unterstützte oder Platzhalter-Funktionen nie als Erfolg darstellen, weder in der GUI noch in CLI oder MCP.

## Docs (private files in `docs/`: HANDOFF, UEBERGABE, KONZEPT, VERLAUF) – token-lean, binding for every agent
- English, telegraph style: no full sentences, no filler, minimal markdown. Not meant for humans; explain to the
  owner in German on request.
- Store only what code and git do not show: decisions + reasons, non-obvious facts, pitfalls, untested items,
  work rules, test-server access. No module/file descriptions, no commit lists (`git log`), no test counts per run
  (only the last check).
- No private abbreviations a fresh agent could not decode.
- Old long versions: `docs/archiv/` (read only when needed).

## Code
- Nur Rust. Kein Webview, kein Electron, kein Tauri, kein handgeschriebenes JS/TS.
- Kein `unsafe` (workspace-weit `forbid`). Im Produktivcode keine Panics: `unwrap`, `expect`, `panic!`, `todo!` usw. sind per Lint verboten.
- Lint-Meldungen beheben, nicht mit `allow` unterdrücken.
- Antworten von Datenbank-Servern und Ergebnismengen sind feindlich: Zeilen, Zellgröße, Rekursion und Speicher begrenzen.
- Panels ändern den Zustand nur über registrierte Commands (`App::exec` → `Session::execute`), damit CLI und MCP alles können, was die GUI kann.
- Werte nie in SQL-Text einsetzen: Bearbeiten, Import und Agenten-Aufrufe nutzen parametrisierte Anweisungen. Bezeichner nur über die Quote-Funktionen von `dbcraft-sql`.
- Texte für Nutzer: Englisch im Code (`tr("…")`, `trf("… {name}", …)`), Deutsch in `crates/i18n/src/de.rs`.
- Schichten: core/i18n (L0) → sql/driver (L1) → engine (L2) → ui-egui/mcp (L3) → apps. Unterhalb von ui-egui keine egui-Abhängigkeit.
- Updater (Inhaber, 29.12.2026): Die Update-Suche erlauben und ein Update installieren geht nur im Fenster; es
  gibt dafür weder Engine- noch UI-Befehl. Agenten signieren nie, starten `script/release.sh` und
  `docs/updater-trial*.sh` nicht und ändern die eingebauten Schlüssel nicht ohne Durchsicht des Inhabers.
- Farben, Radien und Größen kommen nur aus den Theme-Tokens (`crates/ui-egui/src/theme.rs`).
- Bedienbar per Tastatur; Kontrast für Text mindestens 4.5:1. Farbe nie als einziges Signal verwenden.
- Zeit und Datum über `jiff`, nicht `chrono`.
- Passwörter, Secrets und geschwärzte Spalten nie loggen oder an Agenten ausgeben.

## Lizenzen und Clean Room
- Projektlizenz: MIT OR Apache-2.0. Neue Abhängigkeiten nur mit freizügiger Lizenz (MIT, Apache-2.0, BSD, ISC, Zlib, Unicode, MPL-2.0 unverändert). GPL/LGPL/AGPL sind ausgeschlossen.
- **Keinen GPL-Quellcode lesen** (u. a. HeidiSQL, MySQL Workbench, phpMyAdmin). Navicat ist proprietär: nur öffentlich sichtbares Verhalten und Doku, keine Assets, keine Optik.
- Grundlage sind öffentliche Spezifikationen und Doku (MySQL-Protokoll, [MS-TDS], T-SQL).
- Icons und Grafiken entstehen selbst im Code. Fremde Assets brauchen einen Herkunftsnachweis in `ATTRIBUTION.md`.

## Prüfungen vor dem Melden
Alles auf einmal, mit kurzer Ausgabe (eine Zeile je Schritt, Details nur bei Fehlern; danach wird
`target/x86_64-pc-windows-gnu` gelöscht):
```bash
script/check.sh --mariadb                    # alles, inkl. MariaDB-Tests; Ende "ALL OK" oder "FAILED"
script/check.sh --mariadb --mssql --ssh      # dazu SQL Server und SSH-Tunnel gegen OpenSSH (Podman)
script/check.sh --quick                      # zwischendurch: ohne Windows-Clippy und audit
script/check.sh --shots "design value"       # zusätzlich Screenshots dieser Szenen (hell, deutsch)
```
Von PowerShell aus: `wsl -d Ubuntu-26.04 -- bash -c "cd ~/projects/DBCraft && script/check.sh --mariadb"`.

Screenshots: nur die Szenen rendern und ansehen, die die Änderung betrifft, und nur ein Theme (hell). Alle
Szenen bzw. beide Themes nur bei Theme- oder Layout-Änderungen, die überall wirken. Neue Ansichten bekommen eine
Szene in `bridge.rs` (`apply_scene`), in `ui_tests.rs` (`SCENES`) und in `script/screenshots.sh`.

Die Einzelbefehle, falls ein Schritt genauer untersucht werden muss:
```bash
cargo build --workspace
cargo clippy --workspace --all-targets -- -D warnings
cargo clippy --workspace --all-targets --target x86_64-pc-windows-gnu -- -D warnings
cargo test --workspace
script/test-mariadb.sh test     # MySQL/MariaDB-Tests gegen eine Wegwerf-MariaDB (ohne sudo); ohne laufen sie als "skipped"
script/test-mssql.sh test       # SQL-Server-Tests (Podman)
script/test-ssh.sh test         # SSH-Tunnel gegen echtes OpenSSH (Podman) + MariaDB
script/screenshots.sh           # bei UI-Änderungen; Bilder in docs/screenshots/ ansehen
script/i18n-keys.py --missing   # muss leer sein
script/licenses.py              # muss "all licences allowed" melden
cargo audit                     # Ausnahmen nur mit Begründung in .cargo/audit.toml
```
