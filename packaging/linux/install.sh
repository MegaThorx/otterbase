#!/bin/sh
# ./install.sh [remove]: puts Otterbase into ~/.local, or into PREFIX, or takes
# it away again. Connections and passwords are never touched.
set -eu
here=$(cd "$(dirname "$0")" && pwd)
prefix=${PREFIX:-$HOME/.local}
files() { (cd "$here" && find bin share -type f); }
case "${1:-}" in
"")
    files | while IFS= read -r file; do
        mkdir -p "$prefix/$(dirname "$file")"
        # A copy that runs goes on with the old file.
        cp "$here/$file" "$prefix/$file.new"
        mv -f "$prefix/$file.new" "$prefix/$file"
    done
    # The desktop may not know the folder.
    entry=$prefix/share/applications/otterbase.desktop
    path=$(printf %s "$prefix/bin/otterbase" | sed 's/[\\"`$]/\\&/g; s/[\\&|]/\\&/g')
    sed "s|^Exec=.*|Exec=\"$path\"|" "$entry" >"$entry.new"
    mv -f "$entry.new" "$entry"
    echo "Otterbase is in $prefix/bin."
    ;;
remove)
    files | while IFS= read -r file; do rm -f "$prefix/$file"; done
    echo "Otterbase is gone. Your connections are still in ~/.local/share/otterbase."
    ;;
*)
    echo "usage: ./install.sh [remove]" >&2
    exit 2
    ;;
esac
for tool in "update-desktop-database $prefix/share/applications" \
    "gtk-update-icon-cache -qtf $prefix/share/icons/hicolor"; do
    # Only makes it faster to find.
    command -v "${tool%% *}" >/dev/null && $tool >/dev/null 2>&1 || true
done
