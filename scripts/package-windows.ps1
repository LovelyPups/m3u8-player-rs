#Requires -Version 5.1
<#
.SYNOPSIS
  打包 Windows x64 portable 分发。
.DESCRIPTION
  产物：dist\m3u8-player-win64-portable\（exe + FFmpeg DLL + 说明）与 dist\*.zip。
.EXAMPLE
  powershell -ExecutionPolicy Bypass -File .\scripts\package-windows.ps1
  powershell -ExecutionPolicy Bypass -File .\scripts\package-windows.ps1 -SkipBuild
#>
param(
    [switch]$SkipBuild
)

$ErrorActionPreference = "Stop"
$Root = Split-Path -Parent $PSScriptRoot
Set-Location $Root

$App = "m3u8-player"
$Pkg = "m3u8-player-win64-portable"
$Dist = Join-Path $Root "dist"
$Out = Join-Path $Dist $Pkg

if ($env:PROCESSOR_ARCHITECTURE -ne "AMD64") {
    throw "仅支持 Windows x64（AMD64）打包，当前 $($env:PROCESSOR_ARCHITECTURE)"
}

if (-not $SkipBuild) {
    Write-Host "[1/5] cargo build --release ..." -ForegroundColor Cyan
    cargo build --release
    if ($LASTEXITCODE -ne 0) { throw "release 构建失败" }
}

$Exe = Join-Path $Root "target\release\$App.exe"
if (-not (Test-Path $Exe)) { throw "未找到 release exe: $Exe" }

$FfmpegName = "ffmpeg-n9.1-34-g0cad0744d7-win64-lgpl-shared-9.1"
$Ffmpeg = if ($env:FFMPEG_DIR) { $env:FFMPEG_DIR } else { Join-Path $Root "vendor\ffmpeg\$FfmpegName" }
$FfmpegBin = Join-Path $Ffmpeg "bin"
$FfmpegLic = Join-Path $Ffmpeg "LICENSE.txt"
if (-not (Test-Path $FfmpegBin)) { throw "FFmpeg bin 不存在: $FfmpegBin（请先运行 scripts\setup-windows.ps1）" }

$NeedDlls = @(
    "avcodec-63.dll",
    "avformat-63.dll",
    "avutil-61.dll",
    "swresample-7.dll",
    "swscale-10.dll"
)

Write-Host "[2/5] 组装 $Out" -ForegroundColor Cyan
if (Test-Path $Out) { Remove-Item $Out -Recurse -Force }
New-Item -ItemType Directory -Path $Out | Out-Null
Copy-Item $Exe (Join-Path $Out "$App.exe")

$Missed = @()
foreach ($d in $NeedDlls) {
    $src = Get-ChildItem $FfmpegBin -Filter $d -ErrorAction SilentlyContinue | Select-Object -First 1
    if ($src) {
        Copy-Item $src.FullName (Join-Path $Out $d)
        continue
    }
    $alt = Get-ChildItem (Join-Path $Root "target\release") -Filter (
        [regex]::Replace($d, '-\d+\.dll$', '-*.dll')
    ) -ErrorAction SilentlyContinue | Select-Object -First 1
    if ($alt) { Copy-Item $alt.FullName $Out } else { $Missed += $d }
}
if ($Missed.Count) { throw "缺少 FFmpeg DLL: $($Missed -join ', ')" }

if (Test-Path $FfmpegLic) {
    Copy-Item $FfmpegLic (Join-Path $Out "FFmpeg-LICENSE.txt")
}
Copy-Item (Join-Path $Root "LICENSE") (Join-Path $Out "LICENSE.txt") -ErrorAction SilentlyContinue

Write-Host "[3/5] 写 README.txt" -ForegroundColor Cyan
@"
M3U8 Player (Windows 64-bit portable)
=====================================
双击 m3u8-player.exe 直接运行。

包含：主程序 + FFmpeg LGPL 动态库（avcodec/avformat/avutil/swscale/swresample）。
要求：Windows 10/11 x64。

许可：见 LICENSE.txt 与 FFmpeg-LICENSE.txt。
"@ | Set-Content -Path (Join-Path $Out "README.txt") -Encoding UTF8

Write-Host "[4/5] 压缩 zip" -ForegroundColor Cyan
New-Item -ItemType Directory -Force -Path $Dist | Out-Null
$Zip = Join-Path $Dist "$Pkg.zip"
if (Test-Path $Zip) { Remove-Item $Zip -Force }
Compress-Archive -Path (Join-Path $Out "*") -DestinationPath $Zip -CompressionLevel Optimal

Write-Host "[5/5] 完成" -ForegroundColor Green
Get-ChildItem $Out | ForEach-Object {
    "{0,-22} {1,10:N2} KB" -f $_.Name, ($_.Length / 1KB)
}
Write-Host ""
Write-Host "目录: $Out"
Write-Host "压缩: $Zip"
