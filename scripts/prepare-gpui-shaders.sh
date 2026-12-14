#!/usr/bin/env bash
# 在 Linux 上用 mozilla/fxc2 + Wine 预编译 gpui-pre-d3d11 的 HLSL → .cso
# 供 package-windows-cross.sh 通过 GPUI_SHADERS_DIR 使用。
set -euo pipefail

ROOT="$(cd "$(dirname "$0")/.." && pwd)"
OUT_DIR="${1:-$ROOT/vendor/gpui-d3d11-shaders}"
WORK="${TMPDIR:-/tmp}/gpui-shaders-build-$$"
FXC2_URL="${FXC2_URL:-https://github.com/mozilla/fxc2/archive/refs/heads/master.zip}"

need_cmd() {
  command -v "$1" >/dev/null 2>&1 || {
    echo "缺少命令: $1" >&2
    exit 1
  }
}

need_cmd curl
need_cmd unzip
need_cmd wine
need_cmd x86_64-w64-mingw32-g++
need_cmd cargo
need_cmd python3

CRATE_DIR="$(
  python3 - <<PY
import json, pathlib, subprocess, sys
meta = json.loads(subprocess.check_output(
    ["cargo", "metadata", "--format-version", "1"],
    cwd="$ROOT",
))
for pkg in meta["packages"]:
    if pkg["name"] in ("gpui-pre-d3d11", "gpui_d3d11", "gpui-d3d11"):
        p = pathlib.Path(pkg["manifest_path"]).parent / "src" / "shaders.hlsl"
        if p.is_file():
            print(p)
            sys.exit(0)
home = pathlib.Path.home() / ".cargo/registry/src"
cands = sorted(home.glob("*/gpui-pre-d3d11-*/src/shaders.hlsl"))
if not cands:
    sys.exit("找不到 gpui-pre-d3d11 shaders.hlsl，请先 cargo fetch")
print(cands[-1])
PY
)"

echo "HLSL: $CRATE_DIR"
rm -rf "$WORK"
mkdir -p "$WORK"
curl -fsSL -o "$WORK/fxc2.zip" "$FXC2_URL"
unzip -q "$WORK/fxc2.zip" -d "$WORK"
SRC="$(find "$WORK" -maxdepth 1 -type d -name 'fxc2-*' | head -1)"

# Patch fxc2 for -Fo binary .cso (upstream only writes -Fh C headers)
python3 - "$SRC/fxc2.cpp" <<'PY'
from pathlib import Path
import sys
p = Path(sys.argv[1])
text = p.read_text()
if "case 'o':" in text:
    print("fxc2 already has -Fo support")
    sys.exit(0)
old = """      case 'F':
        switch(optarg[0])
        {
          case 'h':
            outputFile = strdup(&optarg[1]);
            if(verbose) {
              printf ("option -Fh (Output File) with arg %s\\n", &optarg[1]);
            }
            break;
          default:
            print_usage_arg();
            break;
        }
        break;"""
new = """      case 'F':
        switch(optarg[0])
        {
          case 'h':
            outputFile = strdup(&optarg[1]);
            if(verbose) {
              printf ("option -Fh (Output File) with arg %s\\n", &optarg[1]);
            }
            break;
          case 'o':
            outputFile = strdup(&optarg[1]);
            if(variableName == NULL)
              variableName = strdup("__binary_cso__");
            if(verbose) {
              printf ("option -Fo (Binary Output File) with arg %s\\n", &optarg[1]);
            }
            break;
          default:
            print_usage_arg();
            break;
        }
        break;"""
if old not in text:
    sys.exit("fxc2.cpp: case F block not found (upstream changed?)")
text = text.replace(old, new, 1)
old2 = """  } else {
    char * outString = (char*)output->GetBufferPointer();
    int len = output->GetBufferSize();

    FILE* f;
    errno_t err = fopen_s(&f, outputFile, "w");

    fprintf(f, "const signed char %s[] =\\n{\\n", entryPoint);
    for (i = 0; i < len; i++) {
     fprintf(f, "%4i", outString[i]);
     if (i != len - 1)
       fprintf(f, ",");
     if (i % 6 == 5)
       fprintf(f, "\\n");
    }

    fprintf(f, "\\n};\\n");
    fclose(f);

    if(verbose) {
      printf("Wrote %i bytes of shader output to %s\\n", len, outputFile);
    }
  }"""
new2 = """  } else {
    char * outString = (char*)output->GetBufferPointer();
    int len = output->GetBufferSize();

    FILE* f;
    if (variableName && strcmp(variableName, "__binary_cso__") == 0) {
      errno_t err = fopen_s(&f, outputFile, "wb");
      if (err != 0 || !f) {
        printf("Failed to open output file %s\\n", outputFile);
        return 1;
      }
      fwrite(outString, 1, len, f);
      fclose(f);
    } else {
      errno_t err = fopen_s(&f, outputFile, "w");
      if (err != 0 || !f) {
        printf("Failed to open output file %s\\n", outputFile);
        return 1;
      }
      fprintf(f, "const signed char %s[] =\\n{\\n", entryPoint);
      for (i = 0; i < len; i++) {
       fprintf(f, "%4i", outString[i]);
       if (i != len - 1)
         fprintf(f, ",");
       if (i % 6 == 5)
         fprintf(f, "\\n");
      }
      fprintf(f, "\\n};\\n");
      fclose(f);
    }

    if(verbose) {
      printf("Wrote %i bytes of shader output to %s\\n", len, outputFile);
    }
  }"""
if old2 not in text:
    sys.exit("fxc2.cpp: output block not found")
text = text.replace(old2, new2, 1)
if "#include <string.h>" not in text:
    text = text.replace("#include <string>", "#include <string>\n#include <string.h>")
p.write_text(text)
print("patched fxc2 for -Fo")
PY

(
  cd "$SRC"
  x86_64-w64-mingw32-g++ -static fxc2.cpp -ofxc2.exe
)

BIN="$WORK/bin"
mkdir -p "$BIN"
cp -a "$SRC/fxc2.exe" "$SRC/dll/d3dcompiler_47.dll" "$BIN/"
cp -a "$CRATE_DIR" "$BIN/shaders.hlsl"

MODULES=(
  quad opaque_quad shadow path_tile underline
  monochrome_sprite subpixel_sprite polychrome_sprite
)

export WINEDEBUG=-all
mkdir -p "$OUT_DIR"
rm -f "$OUT_DIR"/*.cso

(
  cd "$BIN"
  for module in "${MODULES[@]}"; do
    for pair in vertex:vs fragment:ps; do
      ep_suffix="${pair%%:*}"
      file_suffix="${pair##*:}"
      entry="${module}_${ep_suffix}"
      out="${module}_${file_suffix}.cso"
      profile="${file_suffix}_4_1"
      echo "  $entry -> $out"
      wine ./fxc2.exe -nologo -T "$profile" -E "$entry" -Fo"$out" shaders.hlsl
      cp -a "$out" "$OUT_DIR/"
    done
  done
)

CRATE_LABEL="$(basename "$(dirname "$(dirname "$CRATE_DIR")")")"
cat >"$OUT_DIR/README.md" <<EOF
# Precompiled GPUI D3D11 shaders (\`.cso\`)

Used by Linux → Windows **release** cross-builds via \`GPUI_SHADERS_DIR\`.

Source: \`${CRATE_LABEL}\` / \`src/shaders.hlsl\`
Compiled with mozilla/fxc2 + Wine (\`vs_4_1\` / \`ps_4_1\`).

Regenerate:

\`\`\`bash
./scripts/prepare-gpui-shaders.sh
\`\`\`
EOF

rm -rf "$WORK"
echo "OK: $OUT_DIR ($(ls "$OUT_DIR"/*.cso | wc -l) .cso)"
