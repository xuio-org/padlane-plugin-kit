#!/bin/bash
# Builds the plugin and puts it into target/bundle/<NAME>.vst3.
#   ./build.sh              for this Mac
#   ./build.sh --universal  for Apple and Intel Macs
#   ./build.sh --install    also copies it to where Live looks for plugins; an older one goes to the Trash
set -euo pipefail

# The same as in src/lib.rs. A test compares them.
NAME="My Gain"
ID="com.example.my-gain"

HERE="$(cd "$(dirname "$0")" && pwd)"
UNIVERSAL=0
INSTALL=0
CARGO_ARGS=()
for arg in "$@"; do
  case "$arg" in
    --universal) UNIVERSAL=1 ;;
    --install) INSTALL=1 ;;
    --offline) CARGO_ARGS+=(--offline) ;;
    *) echo "Unknown option $arg. There are --universal, --install and --offline." >&2; exit 2 ;;
  esac
done
# Stops if what is installed under this name is another plugin.
check_same_plugin() {
  local id
  id="$(plutil -extract CFBundleIdentifier raw -o - "$1/Contents/Info.plist" 2>/dev/null)" || id="without an id"
  if [ "$id" != "$ID" ]; then
    echo "Not installed: $1 is another plugin ($id). Change NAME, or move that one away yourself." >&2
    exit 1
  fi
}
command -v cargo >/dev/null || { echo "Rust is missing. Get it from https://rustup.rs, then run this again." >&2; exit 1; }

VERSION="$(sed -n 's/^version = "\(.*\)"/\1/p' "$HERE/Cargo.toml" | head -1)"
OUT_DIR="${CARGO_TARGET_DIR:-$HERE/target}"
build() { cargo build --release --manifest-path "$HERE/Cargo.toml" --target-dir "$OUT_DIR" ${CARGO_ARGS[@]+"${CARGO_ARGS[@]}"} "$@"; }

if [ "$UNIVERSAL" = 1 ]; then
  LIBS=()
  for target in aarch64-apple-darwin x86_64-apple-darwin; do
    build --target "$target" || { echo "If the target is missing: rustup target add $target" >&2; exit 1; }
    LIBS+=("$OUT_DIR/$target/release/libplugin.dylib")
  done
else
  build
  LIBS=("$OUT_DIR/release/libplugin.dylib")
fi

BUNDLE="$OUT_DIR/bundle/$NAME.vst3"
mkdir -p "$BUNDLE/Contents/MacOS"
# A new file instead of new content in the old one: macOS remembers the signature of a file it has already loaded.
lipo -create "${LIBS[@]}" -output "$OUT_DIR/bundle/new.dylib"
mv -f "$OUT_DIR/bundle/new.dylib" "$BUNDLE/Contents/MacOS/$NAME"
cat > "$BUNDLE/Contents/Info.plist" <<PLIST
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>CFBundleDevelopmentRegion</key><string>en</string>
  <key>CFBundleExecutable</key><string>$NAME</string>
  <key>CFBundleIdentifier</key><string>$ID</string>
  <key>CFBundleInfoDictionaryVersion</key><string>6.0</string>
  <key>CFBundleName</key><string>$NAME</string>
  <key>CFBundlePackageType</key><string>BNDL</string>
  <key>CFBundleShortVersionString</key><string>$VERSION</string>
  <key>CFBundleSignature</key><string>????</string>
  <key>CFBundleVersion</key><string>$VERSION</string>
  <key>LSMinimumSystemVersion</key><string>11.0</string>
</dict>
</plist>
PLIST
printf 'BNDL????' > "$BUNDLE/Contents/PkgInfo"
# "-" is a signature without a name. It is enough for your own Mac, not for giving the plugin to others.
codesign --force --sign - "$BUNDLE"
codesign --verify --strict "$BUNDLE"
echo "Built: $BUNDLE ($(lipo -archs "$BUNDLE/Contents/MacOS/$NAME"))"

if [ "$INSTALL" = 1 ]; then
  PLUGINS="$HOME/Library/Audio/Plug-Ins/VST3"
  mkdir -p "$PLUGINS"
  if [ -e "$PLUGINS/$NAME.vst3" ]; then
    check_same_plugin "$PLUGINS/$NAME.vst3"
    mv "$PLUGINS/$NAME.vst3" "$HOME/.Trash/$NAME $(date +%Y-%m-%d-%H%M%S).vst3"
  fi
  ditto "$BUNDLE" "$PLUGINS/$NAME.vst3"
  echo "Installed: $PLUGINS/$NAME.vst3. Quit and reopen Live to load it."
fi
