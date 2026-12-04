#!/bin/sh
# Builds the Rust/WASM web client into crates/ee-web-frontend/dist.
#
# Requires the wasm32-unknown-unknown target and a matching wasm-bindgen CLI.
# Produces both the four-file `dist/` layout for `--static-dir` and a
# self-contained `dist/ee_web_bundle.html` for `--static-file`.
set -eu

repo_root=$(CDPATH= cd -- "$(dirname -- "$0")/.." && pwd)
cd "$repo_root"
crate=crates/ee-web-frontend
out_dir="$crate/dist"
bundle="$out_dir/ee_web_bundle.html"
bundle_script="$out_dir/.ee_web_bundle.script.js"
bundle_tmp="$out_dir/.ee_web_bundle.html.tmp"
cleanup() { rm -f "$bundle_script" "$bundle_tmp"; }
trap cleanup EXIT HUP INT TERM

rustup target add wasm32-unknown-unknown >/dev/null 2>&1 || true
cargo build --release -p ee-web-frontend --target wasm32-unknown-unknown

wasm-bindgen \
  --target web \
  --no-typescript \
  --out-name ee_web \
  --out-dir "$out_dir" \
  target/wasm32-unknown-unknown/release/ee_web_frontend.wasm

cp "$crate/index.html" "$crate/style.css" "$out_dir/"

size=$(wc -c < "$out_dir/ee_web_bg.wasm")
cap=2097152
if [ "$size" -gt "$cap" ]; then
  echo "error: ee_web_bg.wasm is $size bytes; cap is $cap" >&2
  exit 1
fi

# Inline tags break if embedded CSS or JS closes them early.
if grep -q '</style' "$crate/style.css"; then
  echo "error: style.css contains a closing </style> tag" >&2
  exit 1
fi
if grep -q '</script' "$out_dir/ee_web.js"; then
  echo "error: ee_web.js contains a closing </script> tag" >&2
  exit 1
fi

# The inline script is a module with no imports: strip the loader's exports and
# pass the wasm bytes directly, so no second HTTP request is needed.
{
  printf '      const wasmBase64 = "'
  base64 < "$out_dir/ee_web_bg.wasm" | tr -d '\n'
  printf '";\n'
  printf '      const wasmBytes = Uint8Array.from(atob(wasmBase64), (byte) => byte.charCodeAt(0));\n'
  sed -e 's/^export function /function /' -e '/^export {/d' "$out_dir/ee_web.js"
  printf '\n      __wbg_init({ module_or_path: wasmBytes }).catch((error) => {\n'
  printf '        const app = document.getElementById("app");\n'
  printf '        if (app) app.textContent = "ee web frontend failed to start: " + error;\n'
  printf '      });\n'
} > "$bundle_script"

if grep -q '^export ' "$bundle_script"; then
  echo "error: inline bundle still contains an ES module export" >&2
  exit 1
fi

awk -v css_file="$crate/style.css" -v script_file="$bundle_script" '
function emit(path,    line) {
  while ((getline line < path) > 0) print line
  close(path)
}
skip_script {
  if (index($0, "</script>")) skip_script = 0
  next
}
index($0, "href=\"./style.css\"") {
  print "    <style>"
  emit(css_file)
  print "    </style>"
  next
}
index($0, "<script type=\"module\">") {
  print "    <script type=\"module\">"
  emit(script_file)
  print "    </script>"
  skip_script = 1
  next
}
{ print }
' "$crate/index.html" > "$bundle_tmp"

mv "$bundle_tmp" "$bundle"
bundle_size=$(wc -c < "$bundle")
echo "web frontend dist ready ($size bytes wasm); single-file bundle: $bundle ($bundle_size bytes)"
