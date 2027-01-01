#!/usr/bin/env bash
# Render every clickdummy scene in light and dark mode to docs/screenshots/.
# README images: docs/images (scaled to 1440 px; the first one joined with script/split-theme.swift).
# SCENES="main query" THEMES=dark LANG_UI=en script/screenshots.sh
set -euo pipefail
cd "$(dirname "$0")/.."
cargo build -q -p dbcraft
bin=target/debug/dbcraft
mkdir -p docs/screenshots
scenes=${SCENES:-"empty main edits filter readonly live query complete mssql explain design ddl connect sqlite ssh agents drop export runfile dump import palette jobs history log password sshpassword hostkey hostkeychanged prodrun settings tls opentx saved savequery newrow designix designfk designms newtable newdb rename value blob blobload erd comparestart compare compareapply datasyncstart datasync datasyncapply updateconsent update updateready updates updatefailed"}
for scene in $scenes; do
  for theme in ${THEMES:-light dark}; do
    "$bin" --scene "$scene" --theme "$theme" --lang "${LANG_UI:-de}" --size 1440x900 \
      --screenshot "docs/screenshots/${scene}-${theme}.png"
  done
done
