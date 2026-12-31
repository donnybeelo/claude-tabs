#!/bin/sh
set -eu

case "$(uname -s)-$(uname -m)" in
    Linux-x86_64) target=x86_64-unknown-linux-gnu ;;
    Linux-aarch64 | Linux-arm64) target=aarch64-unknown-linux-gnu ;;
    Darwin-arm64) target=aarch64-apple-darwin ;;
    *)
        echo "No prebuilt claude-tabs for $(uname -s) $(uname -m)." >&2
        echo "Build it from source with Rust 1.88 or newer (https://rustup.rs):" >&2
        echo "    cargo install --git https://github.com/donnybeelo/claude-tabs" >&2
        exit 1
        ;;
esac

dir="$HOME/.local/bin"
base="https://github.com/donnybeelo/claude-tabs/releases/latest/download"
mkdir -p "$dir"

download() {
    if command -v curl >/dev/null 2>&1; then
        curl -fsSL "$1" -o "$2"
    else
        wget -qO "$2" "$1"
    fi
}

install_binary() {
    tmp="$dir/.$1.download"
    download "$base/$1-$target" "$tmp"
    chmod +x "$tmp"
    mv "$tmp" "$dir/$1"
}

echo "Downloading claude-tabs..."
install_binary claude-tabs

case "$target" in
    x86_64-unknown-linux-gnu)
        install_binary claude-tabs-gnome
        apps="$HOME/.local/share/applications"
        icons="$HOME/.local/share/icons/hicolor/scalable/apps"
        mkdir -p "$apps" "$icons"
        download "https://raw.githubusercontent.com/donnybeelo/claude-tabs/main/src/gnome/claude.svg" "$icons/io.github.donnybeelo.ClaudeTabs.svg"
        touch "$HOME/.local/share/icons/hicolor"
        cat > "$apps/io.github.donnybeelo.ClaudeTabs.desktop" <<EOF
[Desktop Entry]
Type=Application
Name=Claude Tabs
Comment=Tabs for Claude Code
Exec=$dir/claude-tabs-gnome
Icon=io.github.donnybeelo.ClaudeTabs
Terminal=false
Categories=Development;
StartupNotify=true
EOF
        ;;
    *darwin*)
        zip="$dir/.claude-tabs-app.zip"
        download "$base/claude-tabs-app-$target.zip" "$zip"
        mkdir -p "$HOME/Applications"
        rm -rf "$HOME/Applications/Claude Tabs.app"
        ditto -x -k "$zip" "$HOME/Applications"
        rm -f "$zip"
        ;;
esac

case ":$PATH:" in
    *":$dir:"*) echo "Installed! Run claude-tabs for the terminal version, or claude-tabs --gui (or Claude Tabs in your apps) for the window." ;;
    *)
        echo "Installed to $dir/claude-tabs, but that folder isn't on your PATH."
        echo "Add this line to your shell's startup file (~/.bashrc, ~/.zshrc or ~/.profile):"
        echo "    export PATH=\"\$HOME/.local/bin:\$PATH\""
        ;;
esac
