#!/usr/bin/env sh
# Install the release binary, app icon and desktop entry for the current user.
set -eu
root=$(CDPATH= cd -- "$(dirname -- "$0")/.." && pwd)
bin_dir="${XDG_BIN_HOME:-$HOME/.local/bin}"
data_dir="${XDG_DATA_HOME:-$HOME/.local/share}"

if [ ! -x "$root/target/release/walkingpad-dk38" ]; then
    echo "building release binary..."
    cargo build --release --manifest-path "$root/Cargo.toml"
fi

install -Dm755 "$root/target/release/walkingpad-dk38" "$bin_dir/walkingpad-dk38"
install -Dm644 "$root/assets/icon.png" \
    "$data_dir/icons/hicolor/128x128/apps/walkingpad-dk38.png"
mkdir -p "$data_dir/applications"
sed "s|^Exec=walkingpad-dk38\$|Exec=$bin_dir/walkingpad-dk38|" \
    "$root/contrib/walkingpad-dk38.desktop" \
    > "$data_dir/applications/walkingpad-dk38.desktop"
command -v update-desktop-database >/dev/null 2>&1 &&
    update-desktop-database "$data_dir/applications" >/dev/null 2>&1 || true

echo "installed $bin_dir/walkingpad-dk38"
echo "installed $data_dir/applications/walkingpad-dk38.desktop"
