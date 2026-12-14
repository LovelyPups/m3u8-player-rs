#Requires -Version 5.1
<#
.SYNOPSIS
  准备 Windows 构建依赖：FFmpeg LGPL shared、clang 内置头、生成 .cargo/config.toml。

.NOTES
  需要已安装 WinLibs（mingw64）与 Rust stable-gnu 工具链。
  示例：winget install BrechtSanders.WinLibs.POSIX.UCRT
#>
$ErrorActionPreference = "Stop"
$Root = Split-Path -Parent $PSScriptRoot
Set-Location $Root

$FfmpegName = "ffmpeg-n9.1-34-g0cad0744d7-win64-lgpl-shared-9.1"
$FfmpegUrl = "https://github.com/BtbN/FFmpeg-Builds/releases/download/latest/ffmpeg-n9.1-latest-win64-lgpl-shared-9.1.zip"
# 固定历史构建（与现有 vendor 目录名一致）；若 404 可改用上面 latest 并重命名目录。
$FfmpegUrlPinned = "https://github.com/BtbN/FFmpeg-Builds/releases/download/autobuild-2025-11-30-13-10/ffmpeg-n9.1-34-g0cad0744d7-win64-lgpl-shared-9.1.zip"

function Find-WinLibsRoot {
    $winget = Join-Path $env:LOCALAPPDATA "Microsoft\WinGet\Packages"
    if (Test-Path $winget) {
        $hit = Get-ChildItem $winget -Directory -ErrorAction SilentlyContinue |
            Where-Object { $_.Name -like "BrechtSanders.WinLibs*" } |
            Select-Object -First 1
        if ($hit) {
            $mingw = Join-Path $hit.FullName "mingw64"
            if (Test-Path $mingw) { return $mingw }
        }
    }
    foreach ($c in @(
        "C:\mingw64",
        "C:\WinLibs\mingw64",
        "$env:ProgramFiles\mingw64"
    )) {
        if (Test-Path $c) { return $c }
    }
    return $null
}

function Ensure-Ffmpeg {
    $dest = Join-Path $Root "vendor\ffmpeg\$FfmpegName"
    if (Test-Path (Join-Path $dest "bin")) {
        Write-Host "FFmpeg already present: $dest"
        return
    }
    New-Item -ItemType Directory -Force -Path (Join-Path $Root "vendor") | Out-Null
    $zip = Join-Path $Root "vendor\ffmpeg-lgpl.zip"
    if (-not (Test-Path $zip)) {
        Write-Host "Downloading FFmpeg LGPL shared..."
        try {
            Invoke-WebRequest -Uri $FfmpegUrlPinned -OutFile $zip -UseBasicParsing
        } catch {
            Write-Host "Pinned URL failed, trying latest..."
            Invoke-WebRequest -Uri $FfmpegUrl -OutFile $zip -UseBasicParsing
        }
    }
    $extract = Join-Path $Root "vendor\_ffmpeg_extract"
    if (Test-Path $extract) { Remove-Item $extract -Recurse -Force }
    Expand-Archive -Path $zip -DestinationPath $extract -Force
    $inner = Get-ChildItem $extract -Directory | Select-Object -First 1
    if (-not $inner) { throw "FFmpeg zip 内容异常" }
    New-Item -ItemType Directory -Force -Path (Split-Path $dest) | Out-Null
    if (Test-Path $dest) { Remove-Item $dest -Recurse -Force }
    Move-Item $inner.FullName $dest
    Remove-Item $extract -Recurse -Force -ErrorAction SilentlyContinue
    Write-Host "FFmpeg ready: $dest"
}

function Ensure-ClangHeaders {
    $clang23 = Join-Path $Root "vendor\clang23"
    if (Test-Path $clang23) {
        Write-Host "clang23 headers already present"
        return
    }
    # 从本机 clang/llvm 或 WinLibs 复制 resource headers（简化：提示用户）
    Write-Warning "缺少 vendor/clang23。若 bindgen 报找不到标准头，请从 LLVM/Clang lib/clang/*/include 复制到 vendor/clang23。"
}

function Write-CargoConfig([string]$WinLibs) {
    # 相对路径 + WinLibs 绝对路径；勿在 TOML 字符串内再套引号
    $mingwInc = ((Join-Path $WinLibs "x86_64-w64-mingw32\include") -replace '\\', '/')
    $inc = ((Join-Path $WinLibs "include") -replace '\\', '/')
    $bindgen = "-I vendor/clang-shim -I $mingwInc -I $inc -isystem vendor/clang23 --target=x86_64-w64-mingw32"

    $cfgDir = Join-Path $Root ".cargo"
    New-Item -ItemType Directory -Force -Path $cfgDir | Out-Null
    $cfg = @"
[env]
FFMPEG_DIR = { value = "vendor/ffmpeg/$FfmpegName", relative = true }
BINDGEN_EXTRA_CLANG_ARGS = "$bindgen"
"@
    Set-Content -Path (Join-Path $cfgDir "config.toml") -Value $cfg -Encoding UTF8
    Write-Host "Wrote .cargo/config.toml"
}

$winlibs = Find-WinLibsRoot
if (-not $winlibs) {
    Write-Error "未找到 WinLibs mingw64。请先: winget install BrechtSanders.WinLibs.POSIX.UCRT"
}
Write-Host "WinLibs: $winlibs"

Ensure-Ffmpeg
Ensure-ClangHeaders
Write-CargoConfig $winlibs

Write-Host ""
Write-Host "下一步:"
Write-Host "  rustup toolchain install stable-x86_64-pc-windows-gnu"
Write-Host "  rustup default stable-x86_64-pc-windows-gnu"
Write-Host "  cargo build --release"
Write-Host "  .\target\release\m3u8-player.exe"
Write-Host "打包:"
Write-Host "  powershell -ExecutionPolicy Bypass -File .\scripts\package-windows.ps1"
