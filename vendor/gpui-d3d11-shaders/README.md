# Precompiled GPUI D3D11 shaders (`.cso`)

Used by Linux → Windows **release** cross-builds via `GPUI_SHADERS_DIR`.

Source: `gpui-pre-d3d11` crate `src/shaders.hlsl` (same version as Cargo.lock).
Compiled with [mozilla/fxc2](https://github.com/mozilla/fxc2) + Wine (`vs_4_1` / `ps_4_1`).

Regenerate (Linux, needs wine + mingw g++):

```bash
./scripts/prepare-gpui-shaders.sh
```
