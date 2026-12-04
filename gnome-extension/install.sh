#!/bin/sh
# SPDX-FileCopyrightText: 2026 Su Kang Yin <paradyse@gmail.com>
# SPDX-License-Identifier: GPL-2.0-or-later
# Links this directory into the GNOME Shell extensions folder, compiles its
# settings schema and enables it.
set -eu

uuid=tokensonar@cantona.github.io
src=$(cd "$(dirname "$0")" && pwd)
dest=${XDG_DATA_HOME:-$HOME/.local/share}/gnome-shell/extensions/$uuid

glib-compile-schemas --strict "$src/schemas"
echo "compiled $src/schemas"

mkdir -p "$(dirname "$dest")"
ln -sfn "$src" "$dest"
echo "linked $dest -> $src"

if gnome-extensions enable "$uuid" 2>/dev/null; then
	echo "enabled $uuid"
else
	echo "GNOME Shell has not seen the extension yet. On Wayland, log out and back in, then run:"
	echo "  gnome-extensions enable $uuid"
fi
