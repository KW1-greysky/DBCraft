#!/usr/bin/env python3
"""Write the licence notices of everything built into dbcraft and dbcraft-cli.

    script/third-party-licenses.py OUTFILE

The list covers the dependencies of all platforms. Texts come from the crates themselves; for a
crate without a licence file the standard text of a licence it offers is used. Fails if a crate
has neither, so that no package goes out with a notice missing.
"""
import json, os, re, subprocess, sys

PROGRAMS = ("dbcraft", "dbcraft-cli")
NAMES = re.compile(r"(?i)^(licen[cs]e|copying|copyright|notice|unlicense|ofl|ufl)")
NOT_TEXT = (".rs", ".py", ".sh", ".toml", ".json", ".yml", ".c", ".h")
MIT = """MIT License

Copyright (c) {holders}

Permission is hereby granted, free of charge, to any person obtaining a copy of this software and
associated documentation files (the "Software"), to deal in the Software without restriction,
including without limitation the rights to use, copy, modify, merge, publish, distribute,
sublicense, and/or sell copies of the Software, and to permit persons to whom the Software is
furnished to do so, subject to the following conditions:

The above copyright notice and this permission notice shall be included in all copies or
substantial portions of the Software.

THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR IMPLIED, INCLUDING BUT
NOT LIMITED TO THE WARRANTIES OF MERCHANTABILITY, FITNESS FOR A PARTICULAR PURPOSE AND
NONINFRINGEMENT. IN NO EVENT SHALL THE AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM,
DAMAGES OR OTHER LIABILITY, WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING FROM,
OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER DEALINGS IN THE SOFTWARE."""


def read(path):
    with open(path, encoding="utf-8", errors="replace") as f:
        return f.read().replace("\r\n", "\n").strip()


def shipped(meta):
    """Packages linked into the programs: normal dependencies, not dev or build ones."""
    nodes = {n["id"]: n for n in meta["resolve"]["nodes"]}
    names = {p["id"]: p["name"] for p in meta["packages"]}
    todo = [i for i in meta["workspace_members"] if names[i] in PROGRAMS]
    seen = set()
    while todo:
        i = todo.pop()
        if i not in seen:
            seen.add(i)
            todo += [d["pkg"] for d in nodes[i]["deps"] if any(k["kind"] is None for k in d["dep_kinds"])]
    own = set(meta["workspace_members"])
    return sorted((p for p in meta["packages"] if p["id"] in seen - own), key=lambda p: (p["name"], p["version"]))


def files(crate):
    root = os.path.dirname(crate["manifest_path"])
    found = []
    for folder, dirs, names in os.walk(root):
        dirs.sort()
        for name in sorted(names):
            # The default fonts of egui name their licence files after the fonts.
            font = crate["name"] == "epaint_default_fonts" and name.endswith(".txt")
            if (NAMES.match(name) or font) and not name.lower().endswith(NOT_TEXT):
                found.append(os.path.join(folder, name))
    return found


def standard(crate, apache):
    licence = crate.get("license") or ""
    holders = ", ".join(crate.get("authors") or []) or f"the authors of {crate['name']}"
    if "Apache-2.0" in licence:
        return apache
    if "MIT" in licence:
        return MIT.format(holders=holders)
    if licence == "BSL-1.0":  # asks for no notice with compiled programs
        return "Boost Software License 1.0: https://www.boost.org/LICENSE_1_0.txt"
    return None


def main(out):
    here = os.path.dirname(os.path.abspath(__file__))
    top = os.path.join(here, "..")
    raw = subprocess.check_output(["cargo", "metadata", "--format-version", "1", "--locked"], cwd=top)
    meta = json.loads(raw.decode("utf-8"))
    apache = read(os.path.join(top, "LICENSE-APACHE"))
    texts, listing, missing = {}, [], []
    crates = shipped(meta)
    for c in crates:
        label = f"{c['name']} {c['version']}"
        licence = c.get("license") or "see licence text"
        listing.append(f"{label}: {licence} ({c.get('repository') or 'crates.io'})")
        own = [read(f) for f in files(c)]
        if not own:
            text = standard(c, apache)
            if text is None:
                missing.append(f"{label}: {licence}")
                continue
            own = [text]
        for text in own:
            texts.setdefault(text, []).append(label)
    if missing:
        sys.exit("no licence text for:\n" + "\n".join(missing))
    rule = "=" * 80
    with open(out, "w", encoding="utf-8", newline="\n") as f:
        f.write("Third-party software in DBCraft\n\nDBCraft includes the libraries and fonts below "
                "(the list covers all platforms).\nTheir licence texts follow.\n\n")
        f.write("\n".join(listing) + "\n")
        for text, users in texts.items():
            f.write(f"\n{rule}\nUsed by: {', '.join(users)}\n{rule}\n\n{text}\n")
    print(f"{out}: {len(crates)} packages, {len(texts)} licence texts")


if __name__ == "__main__":
    if len(sys.argv) != 2:
        sys.exit("usage: third-party-licenses.py OUTFILE")
    main(sys.argv[1])
