#!/usr/bin/env python3
"""Build the website into _site/ (English at /, German at /de/). No dependencies.

python3 site/build.py                 local preview
VERSION=0.5.0 PUBLISH=1 python3 ...   for publishing: refuses to build while placeholders are left
"""

import html
import os
import re
import shutil
import sys
from pathlib import Path

HERE = Path(__file__).resolve().parent
ROOT = HERE.parent
OUT = ROOT / "_site"
REPO = "https://github.com/KW1-greysky/DBCraft"

VERSION = os.environ.get("VERSION", "").removeprefix("v") or re.search(
    r'^version = "([^"]+)"', (ROOT / "Cargo.toml").read_text(), re.M
).group(1)
if not re.fullmatch(r"\d+\.\d+\.\d+", VERSION):
    sys.exit(f"not a release version: {VERSION!r}")

# The operator fills these in; the site is not published while one is missing.
IMPRINT = {"name": "", "street": "", "city": "", "email": ""}


SITE = "https://dbcraft.maximilian-franz.de/"
ICONS = {
    "win": '<path d="M1 1h10.5v10.5H1zM12.5 1H23v10.5H12.5zM1 12.5h10.5V23H1zM12.5 12.5H23V23H12.5z"/>',
    "mac": '<path fill-rule="evenodd" d="M3 4h18v13H3zM5 6v9h14V6z"/><path d="M1 18.5h22V21H1z"/>',
    "linux": f'<path d="{(HERE / "linux.path").read_text().strip()}"/>',
    "source": '<path fill-rule="evenodd" d="M1 3h22v18H1zM3 5v14h18V5z"/><path d="M5.6 8.4 7 7l5 5-5 5-1.4-1.4L9.2 12zM12.5 15.5H18v2h-5.5z"/>',
}


def text(lang, en, de):
    return de if lang == "de" else en


def icon(key):
    return f'<svg class="icon" viewBox="0 0 24 24" aria-hidden="true">{ICONS[key]}</svg>'


def shot(lang, up, name, alt, lazy=True):
    base = f"{up}img/{name}-{lang}"
    return (
        f'<picture class="shot"><source media="(prefers-color-scheme: dark)" srcset="{base}-dark.jpg">'
        f'<img src="{base}-light.jpg" width="1800" height="1125"{" loading=\"lazy\"" if lazy else ""} '
        f'alt="{html.escape(alt)}"></picture>'
    )


def page(lang, up, name, title, body):
    t = lambda en, de: text(lang, en, de)
    file = "" if name == "index" else f"{name}.html"
    en_url, de_url = SITE + file, f"{SITE}de/{file}"
    other = f"../{file}" if lang == "de" else f"de/{file}"
    switch = f'<a href="{other}" hreflang="{t("de", "en")}" lang="{t("de", "en")}">{t("Deutsch", "English")}</a>'
    description = t(
        "Fast, native database client for MySQL, MariaDB, SQL Server and SQLite. It shows you the SQL before it runs. Open source.",
        "Schneller, nativer Datenbank-Client für MySQL, MariaDB, SQL Server und SQLite. Zeigt das SQL, bevor es läuft. Open Source.",
    )
    return f"""<!doctype html>
<html lang="{lang}">
<head>
<meta charset="utf-8">
<meta name="viewport" content="width=device-width, initial-scale=1">
<meta http-equiv="Content-Security-Policy" content="default-src 'none'; img-src 'self'; style-src 'self'; script-src 'self'; base-uri 'none'; form-action 'none'">
<meta name="referrer" content="strict-origin-when-cross-origin">
<title>{title}</title>
<meta name="description" content="{description}">
<link rel="canonical" href="{de_url if lang == 'de' else en_url}">
<link rel="alternate" hreflang="en" href="{en_url}">
<link rel="alternate" hreflang="de" href="{de_url}">
<link rel="alternate" hreflang="x-default" href="{en_url}">
<link rel="icon" type="image/png" href="{up}img/icon.png">
<link rel="stylesheet" href="{up}style.css">
<meta name="theme-color" content="#eef0f3" media="(prefers-color-scheme: light)">
<meta name="theme-color" content="#131519" media="(prefers-color-scheme: dark)">
<meta property="og:type" content="website">
<meta property="og:site_name" content="DBCraft">
<meta property="og:title" content="{title}">
<meta property="og:description" content="{description}">
<meta property="og:url" content="{de_url if lang == 'de' else en_url}">
<meta property="og:image" content="{SITE}img/main-{lang}-dark.jpg">
<meta name="twitter:card" content="summary_large_image">
<script src="{up}site.js" defer></script>
</head>
<body>
<a class="skip" href="#main">{t('Skip to content', 'Zum Inhalt springen')}</a>
<header class="top"><div class="wrap">
<a class="brand" href="./"><img src="{up}img/icon.png" alt="" width="32" height="32">DBCraft</a>
<nav aria-label="{t('Main menu', 'Hauptmenü')}">
<a href="./#features">{t('Features', 'Funktionen')}</a>
<a href="./#download">Download</a>
<a href="{REPO}">GitHub</a>
{switch}
</nav>
</div></header>
<main id="main">
{body}
</main>
<footer><div class="wrap">
<p>DBCraft · {t('MIT or Apache 2.0', 'MIT oder Apache 2.0')} · {t('built with Rust and egui', 'gebaut mit Rust und egui')}</p>
<nav aria-label="{t('Footer', 'Fußzeile')}">
<a href="{REPO}">GitHub</a>
<a href="{REPO}/releases">Releases</a>
<a href="{REPO}/blob/main/CHANGELOG.md">{t('Changes', 'Änderungen')}</a>
<a href="{REPO}/issues">{t('Report a problem', 'Problem melden')}</a>
<a href="imprint.html">{t('Imprint', 'Impressum')}</a>
<a href="privacy.html">{t('Privacy', 'Datenschutz')}</a>
{switch}
</nav>
</div></footer>
</body>
</html>
"""


def home(lang, up):
    t = lambda en, de: text(lang, en, de)
    files = f"{REPO}/releases/download/v{VERSION}/dbcraft-{VERSION}"
    packages = {
        "mac": ("macOS", f"{files}-macos-universal.dmg"),
        "win": ("Windows", f"{files}-windows-x86_64.zip"),
        "linux": ("Linux", f"{files}-linux-x86_64.tar.gz"),
    }
    buttons = "".join(
        f'<a class="button" data-os="{key}" href="{url}">{icon(key)}{t("Download for", "Download für")} {name}</a>'
        for key, (name, url) in packages.items()
    )

    # (id, list title, badge, list hint, screenshot, heading, paragraphs, alt)
    tour = [
        ("prod", t("Production safety", "Schutz für Produktivdaten"), "",
         t("Asks before anything is written", "Fragt, bevor etwas geschrieben wird"), "prodrun",
         t("Careful with the database that matters", "Vorsicht bei der Datenbank, auf die es ankommt"),
         [t("Production connections get a red frame and the word PRODUCTION. Before a statement that may write, DBCraft shows it and asks you to confirm.",
            "Produktivverbindungen bekommen einen roten Rahmen und das Wort PRODUKTION. Vor jeder Anweisung, die schreiben könnte, zeigt DBCraft sie an und fragt nach.")],
         t("Confirmation before writing to a production database", "Rückfrage vor dem Schreiben auf eine Produktivdatenbank")),
        ("edit", t("Edit data", "Daten bearbeiten"), f"<kbd>{t('Ctrl+S', 'Strg+S')}</kbd>",
         t("See the SQL first, then apply", "Erst das SQL sehen, dann anwenden"), "edits",
         t("Change cells, check the SQL, then apply", "Zellen ändern, SQL prüfen, dann anwenden"),
         [t("Change cells right in the grid. DBCraft lists every statement first and runs them in one transaction.",
            "Zellen direkt im Raster ändern. DBCraft listet vorher jede Anweisung auf und führt alle in einer Transaktion aus."),
          t("Editing is offered only where a row can be found again, by primary or unique key.",
            "Bearbeiten geht nur, wo eine Zeile über einen Primär- oder eindeutigen Schlüssel sicher wiedergefunden wird.")],
         t("Changed cells marked in the grid and a dialog listing the SQL statements", "Markierte Zellen im Raster und ein Dialog mit den SQL-Anweisungen")),
        ("query", t("SQL editor", "SQL-Editor"), f"<kbd>{t('Ctrl+Enter', 'Strg+Enter')}</kbd>",
         t("Several results, history, stop", "Mehrere Ergebnisse, Verlauf, Abbrechen"), "query",
         t("Write and run SQL", "SQL schreiben und ausführen"),
         [t("Highlighting and completion, several results per run, a stop button for long queries, Explain and saved queries.",
            "Hervorhebung und Vervollständigung, mehrere Ergebnisse pro Lauf, Abbrechen langer Abfragen, Explain und gespeicherte Abfragen."),
          t("The history is searchable and encrypted on disk. Statements with passwords are left out.",
            "Der Verlauf ist durchsuchbar und verschlüsselt gespeichert. Anweisungen mit Passwörtern bleiben draußen.")],
         t("SQL editor with two statements and their results", "SQL-Editor mit zwei Anweisungen und ihren Ergebnissen")),
        ("compare", t("Compare structure", "Struktur vergleichen"), "",
         t("Bring the target up to date", "Das Ziel auf Stand bringen"), "compare",
         t("See what differs between two databases", "Sehen, was zwei Datenbanken unterscheidet"),
         [t("Compare two MySQL/MariaDB or two SQL Server databases, table by table and column by column, and read the whole SQL script before applying it.",
            "Zwei MySQL/MariaDB- oder zwei SQL-Server-Datenbanken vergleichen, Tabelle für Tabelle und Spalte für Spalte, und vor dem Anwenden das ganze SQL-Skript lesen."),
          t("Anything that could lose data is not ticked for you.", "Was Daten kosten könnte, ist nie vorausgewählt.")],
         t("Differences between a staging and a production database", "Unterschiede zwischen einer Test- und einer Produktivdatenbank")),
        ("data", t("Compare data", "Daten vergleichen"), "",
         t("Insert, update, delete with preview", "Einfügen, ändern, löschen mit Vorschau"), "datasync",
         t("Bring rows from one database into another", "Zeilen von einer Datenbank in die andere bringen"),
         [t("Per table: insert new rows, update changed ones, delete rows only the target has. You see the rows before anything runs.",
            "Je Tabelle: neue Zeilen einfügen, geänderte aktualisieren, nur im Ziel vorhandene löschen. Die Zeilen sind zu sehen, bevor etwas läuft."),
          t("Deletions are never ticked for you.", "Löschungen sind nie vorausgewählt.")],
         t("Rows to insert, update and delete, per table", "Neue, geänderte und zu löschende Zeilen je Tabelle")),
        ("erd", t("ER diagram", "ER-Diagramm"), "",
         t("Tables and how they connect", "Tabellen und ihre Beziehungen"), "erd",
         t("The whole schema at a glance", "Das ganze Schema auf einen Blick"),
         [t("Every table with its keys and foreign keys. Move the boxes; DBCraft remembers where you put them and shows the diagram at once the next time.",
            "Jede Tabelle mit Schlüsseln und Fremdschlüsseln. Kästen verschieben; DBCraft merkt sich die Anordnung und zeigt das Diagramm beim nächsten Mal sofort.")],
         t("ER diagram of a shop database", "ER-Diagramm einer Shop-Datenbank")),
        ("import", t("Import, export, dump", "Import, Export, Dump"), "",
         t("CSV, JSON, SQL in the background", "CSV, JSON, SQL im Hintergrund"), "import",
         t("Get data in and out", "Daten rein und raus"),
         [t("Export tables or results to CSV, JSON or SQL, import CSV with a preview, dump a database without extra tools.",
            "Tabellen oder Ergebnisse als CSV, JSON oder SQL exportieren, CSV mit Vorschau importieren, eine Datenbank ohne Zusatzprogramme dumpen."),
          t("Long jobs show their progress, can be cancelled and do not block the app.",
            "Lange Aufgaben zeigen den Fortschritt, lassen sich abbrechen und blockieren die App nicht.")],
         t("CSV import with column mapping and preview", "CSV-Import mit Spaltenzuordnung und Vorschau")),
        ("connect", t("Connections", "Verbindungen"), "",
         t("TLS, SSH tunnel, vault", "TLS, SSH-Tunnel, Tresor"), "connect",
         t("Connect the way your server needs", "Verbinden, wie es der Server verlangt"),
         [t("MySQL, MariaDB, SQL Server and SQLite, with clear TLS modes and SSH tunnels. Passwords go to the system keychain or an encrypted vault.",
            "MySQL, MariaDB, SQL Server und SQLite, mit klaren TLS-Stufen und SSH-Tunnel. Passwörter liegen im Schlüsselbund oder in einem verschlüsselten Tresor.")],
         t("Dialog for a new connection", "Dialog für eine neue Verbindung")),
    ]
    labels = "".join(
        f'<label><input type="radio" name="tour" id="t-{key}"{" checked" if i == 0 else ""}>'
        f'<strong>{head}</strong>{badge or "<span></span>"}<small>{hint}</small></label>'
        for i, (key, head, badge, hint, *_) in enumerate(tour)
    )
    panels = "".join(
        f'<figure class="panel" id="p-{key}">{shot(lang, up, name, alt, lazy=i > 0)}<figcaption><h3>{head}</h3>'
        + "".join(f"<p>{p}</p>" for p in paragraphs)
        + "</figcaption></figure>"
        for i, (key, _, _, _, name, head, paragraphs, alt) in enumerate(tour)
    )

    glance = [
        (t("Connect", "Verbinden"), [
            t("MySQL 5.7+, MariaDB 10.4+, SQL Server 2017+ and SQLite files", "MySQL ab 5.7, MariaDB ab 10.4, SQL Server ab 2017 und SQLite-Dateien"),
            t("SSH tunnel with password, key file (OpenSSH or PuTTY <code>.ppk</code>) or SSH agent", "SSH-Tunnel mit Passwort, Schlüsseldatei (OpenSSH oder PuTTY-<code>.ppk</code>) oder SSH-Agent"),
            t("Host keys are confirmed once and pinned", "Host-Keys werden einmal bestätigt und festgehalten"),
            t("Passwords never stored or logged in plain text", "Passwörter nie im Klartext gespeichert oder geloggt"),
            t("A lost connection is opened again; an open transaction is never repeated silently", "Verlorene Verbindungen werden neu geöffnet; offene Transaktionen werden nie still wiederholt"),
        ]),
        (t("Data", "Daten"), [
            t("Pages of 1,000 rows with sorting and filters", "Seiten zu 1.000 Zeilen mit Sortieren und Filtern"),
            t("NULL and empty text are kept apart", "NULL und leerer Text bleiben unterscheidbar"),
            t("Editor for long text and JSON; load and save cells as files", "Editor für lange Texte und JSON; Zellen aus Dateien laden und speichern"),
            t("Copy rows as TSV, CSV, JSON or INSERT", "Zeilen als TSV, CSV, JSON oder INSERT kopieren"),
            t("Table designer that always previews the ALTER statement", "Tabellen-Editor, der die ALTER-Anweisung immer vorher zeigt"),
        ]),
        (t("Work", "Arbeiten"), [
            t("Command palette (Ctrl+K) and keyboard operation", "Befehlspalette (Strg+K) und Bedienung per Tastatur"),
            t("Dark and light mode, English and German", "Dunkel- und Hellmodus, Deutsch und Englisch"),
            t("A log of every statement sent, secrets redacted", "Log jeder gesendeten Anweisung, Geheimnisse geschwärzt"),
            t("Signed updates; on macOS the app installs them itself", "Signierte Updates; auf macOS installiert die App sie selbst"),
            t("Linux, macOS and Windows, no account, no telemetry", "Linux, macOS und Windows, kein Konto, keine Telemetrie"),
        ]),
    ]
    columns = "".join(f"<div><h3>{head}</h3><ul>{''.join(f'<li>{item}</li>' for item in items)}</ul></div>" for head, items in glance)

    def card(key, name, needs, url, label, note, primary=False):
        return (
            f'<article class="download {key}"><header>{icon(key)}<div><h3>{name}</h3><p>{needs}</p></div></header>'
            f'<a class="button{" primary" if primary else ""}" data-os="{key}" href="{url}">{label}</a>'
            f'<p class="note">{note}</p></article>'
        )

    downloads = (
        card("win", "Windows", t("64-bit · zip, no installation", "64 Bit · zip, ohne Installation"), packages["win"][1],
             t("Download .zip", ".zip herunterladen"),
             t("Unpack and run <code>dbcraft.exe</code>. The program is not signed yet: in the SmartScreen notice choose “More info”, then “Run anyway”.",
               "Entpacken und <code>dbcraft.exe</code> starten. Das Programm ist noch nicht signiert: im SmartScreen-Hinweis „Weitere Informationen“ und dann „Trotzdem ausführen“ wählen."))
        + card("mac", "macOS", t("Intel and Apple Silicon · dmg, macOS 11 or later", "Intel und Apple Silicon · dmg, ab macOS 11"), packages["mac"][1],
               t("Download .dmg", ".dmg herunterladen"),
               t("Drag DBCraft to Applications and start it once. The app is not notarised yet: allow it under System Settings → Privacy &amp; Security.",
                 "DBCraft in „Programme“ ziehen und einmal starten. Die App ist noch nicht notarisiert: unter Systemeinstellungen → Datenschutz &amp; Sicherheit erlauben."))
        + card("linux", "Linux", t("x86-64 · tar.gz, Wayland or X11", "x86-64 · tar.gz, Wayland oder X11"), packages["linux"][1],
               t("Download .tar.gz", ".tar.gz herunterladen"),
               t("Unpack and run <code>./dbcraft</code>. Needs a current glibc.", "Entpacken und <code>./dbcraft</code> starten. Braucht eine aktuelle glibc."))
        + card("source", t("From source", "Aus dem Quellcode"), t("With Rust installed", "Mit installiertem Rust"), f"{REPO}#build-from-source",
               t("How to build", "Anleitung zum Bauen"),
               t("<code>cargo build --release</code>. A C compiler is needed as well.", "<code>cargo build --release</code>. Ein C-Compiler wird zusätzlich gebraucht."))
    )

    alt = t("DBCraft with the connection tree on the left and the orders table on the right",
            "DBCraft mit dem Verbindungsbaum links und der Tabelle orders rechts")
    hero = f"{up}img/main-{lang}"
    body = f"""<div class="wrap hero">
<h1>{t('Fast, native database client', 'Schneller, nativer Datenbank-Client')}</h1>
<p class="lead">{t('For MySQL, MariaDB, SQL Server and SQLite, written in Rust. It shows you the SQL before it runs, takes extra care with production, and everything also works from scripts.',
                   'Für MySQL, MariaDB, SQL Server und SQLite, geschrieben in Rust. Er zeigt das SQL, bevor es läuft, geht mit Produktivdaten besonders vorsichtig um, und alles geht auch aus Skripten.')}</p>
<div class="actions">{buttons}</div>
<p class="small">{t('Free and open source (MIT or Apache 2.0)', 'Kostenlos und Open Source (MIT oder Apache 2.0)')} · Version {VERSION} · {t('English and German', 'Deutsch und Englisch')}</p>
<div class="compare">
<img src="{hero}-light.jpg" width="1800" height="1125" alt="{html.escape(alt)}">
<img class="dark" src="{hero}-dark.jpg" width="1800" height="1125" alt="">
<input type="range" min="0" max="100" value="50" aria-label="{t('Share of light mode', 'Anteil des hellen Modus')}">
</div>
<p class="small">{t('Drag to switch between light and dark.', 'Ziehen, um zwischen hell und dunkel zu wechseln.')}</p>
</div>

<section id="features"><div class="wrap">
<h2>{t('Everything you need for your databases', 'Alles, was du für deine Datenbanken brauchst')}</h2>
<p class="intro">{t('DBCraft is a native app: it starts at once and does not hang when the network is slow. Choose a feature to see it in the app.',
                    'DBCraft ist eine native App: Sie startet sofort und hängt nicht, wenn das Netz langsam ist. Wähl eine Funktion, um sie in der App zu sehen.')}</p>
<div class="tour">
<fieldset><legend>{t('Show a feature', 'Funktion zeigen')}</legend>{labels}</fieldset>
<div class="panels">{panels}</div>
</div>
</div></section>

<section class="alt"><div class="wrap">
<h2>{t('At a glance', 'Auf einen Blick')}</h2>
<p class="intro">{t('What else DBCraft does, in short.', 'Was DBCraft sonst noch kann, kurz gefasst.')}</p>
<div class="glance">{columns}</div>
</div></section>

<section><div class="wrap">
<h2>{t('Scriptable and ready for AI agents', 'Skriptbar und bereit für KI-Agenten')}</h2>
<p class="intro">{t('The app is one client of the engine; the command line is another. Agents can look, but they cannot write.',
                    'Die App ist ein Client der Engine, die Kommandozeile ein weiterer. Agenten dürfen lesen, aber nicht schreiben.')}</p>
<div class="grid">
<div class="card"><h3>{t('Command line', 'Kommandozeile')}</h3><p>{t('<code>dbcraft-cli</code> runs queries, exports, imports and dumps with your saved connections, for scripts and CI.', '<code>dbcraft-cli</code> führt Abfragen, Export, Import und Dumps mit deinen gespeicherten Verbindungen aus, für Skripte und CI.')}</p></div>
<div class="card"><h3>{t('Read-only MCP server', 'MCP-Server, nur lesend')}</h3><p>{t('<code>dbcraft-cli mcp</code> lets agents read, only on connections you share with them, with redaction and an audit log. They never see passwords.', '<code>dbcraft-cli mcp</code> lässt Agenten lesen, nur auf freigegebenen Verbindungen, mit Schwärzung und Audit-Log. Passwörter sehen sie nie.')}</p></div>
<div class="card"><h3>{t('Control port', 'Fernsteuerung')}</h3><p>{t('<code>dbcraft --control PORT</code> reaches the open window over a local port protected by a token, read only.', '<code>dbcraft --control PORT</code> erreicht das offene Fenster über einen lokalen Port mit Token-Schutz, nur lesend.')}</p></div>
</div>
</div></section>

<section id="download" class="alt"><div class="wrap">
<h2>Download</h2>
<p class="intro">{t(f'DBCraft is free and open source. The buttons give you version {VERSION} from GitHub.', f'DBCraft ist kostenlos und Open Source. Die Knöpfe laden Version {VERSION} von GitHub.')}</p>
<p class="intro">{t('DBCraft only looks for new versions if you allow it or ask for it. GitHub then sees your IP address; nothing else about you is sent. On a Mac the app can install a signed update itself.',
                    'DBCraft sucht nur dann nach neuen Versionen, wenn du es erlaubst oder selbst anstößt. GitHub sieht dabei deine IP-Adresse, sonst wird nichts über dich gesendet. Auf dem Mac kann die App ein signiertes Update selbst installieren.')}</p>
<div class="downloads">{downloads}</div>
</div></section>"""
    title = t("DBCraft – fast, native database client", "DBCraft – schneller, nativer Datenbank-Client")
    return title, body


def legal(lang, which):
    t = lambda en, de: text(lang, en, de)
    who = {k: html.escape(v) if v else f'<mark>[{k}]</mark>' for k, v in IMPRINT.items()}
    address = f"<p>{who['name']}<br>{who['street']}<br>{who['city']}<br>{who['email']}</p>"
    if which == "imprint":
        head = t("Imprint", "Impressum")
        body = f"<p>{t('Responsible for this website:', 'Verantwortlich für diese Website:')}</p>{address}"
    else:
        head = t("Privacy", "Datenschutz")
        body = f"""<p>{t('Responsible:', 'Verantwortlich:')}</p>{address}
<p>{t('This website sets no cookies, runs no analytics and loads nothing from other servers.',
      'Diese Website setzt keine Cookies, misst nichts und lädt nichts von fremden Servern.')}</p>
<p>{t('It is hosted on GitHub Pages (GitHub, Inc., USA). GitHub receives your IP address and technical request data when you open a page, to deliver it and keep the service secure (Art. 6(1)(f) GDPR). Downloads and links to GitHub are subject to GitHub’s own privacy statement:',
      'Sie liegt bei GitHub Pages (GitHub, Inc., USA). Beim Aufruf erhält GitHub deine IP-Adresse und technische Anfragedaten, um die Seite auszuliefern und den Dienst zu schützen (Art. 6 Abs. 1 lit. f DSGVO). Für Downloads und Links zu GitHub gilt die Datenschutzerklärung von GitHub:')}
<a href="https://docs.github.com/site-policy/privacy-policies/github-general-privacy-statement">GitHub Privacy Statement</a></p>
<p>{t('You may ask for access, correction or deletion of your data, object to the processing, and complain to a data protection authority.',
      'Du kannst Auskunft, Berichtigung oder Löschung verlangen, der Verarbeitung widersprechen und dich bei einer Datenschutzbehörde beschweren.')}</p>"""
    return f"{head} – DBCraft", f'<article class="legal wrap"><h1>{head}</h1>{body}</article>'


def main():
    if os.environ.get("PUBLISH") and not all(IMPRINT.values()):
        sys.exit("imprint is incomplete: not publishing")
    shutil.rmtree(OUT, ignore_errors=True)
    shutil.copytree(HERE / "img", OUT / "img")
    for name in ("style.css", "site.js", "CNAME", "404.html", "robots.txt", "sitemap.xml"):
        shutil.copy(HERE / name, OUT / name)
    for lang, folder, up in (("en", OUT, ""), ("de", OUT / "de", "../")):
        folder.mkdir(exist_ok=True)
        title, body = home(lang, up)
        (folder / "index.html").write_text(page(lang, up, "index", title, body))
        for which in ("imprint", "privacy"):
            title, body = legal(lang, which)
            (folder / f"{which}.html").write_text(page(lang, up, which, title, body))
    print(f"built {OUT} for {VERSION}")


if __name__ == "__main__":
    main()
