#Requires -Version 7.0
# Windows x64 的 Rust 独立版与现有安装包分开发布，避免被原版升级器误选。
[CmdletBinding()]
param(
    [switch]$UseExistingFrontend,
    [switch]$Offline
)

$ErrorActionPreference = 'Stop'
Push-Location (Resolve-Path (Join-Path $PSScriptRoot '../..'))
try {
    if (-not $IsWindows -or (rustc -vV) -notcontains 'host: x86_64-pc-windows-msvc') {
        throw '需要 Windows x64 和 MSVC 版 Rust 工具链'
    }
    $version = go run ./scripts/release version -config ./build/config.yml
    if ($LASTEXITCODE -ne 0 -or $version -notmatch '^\d+\.\d+\.\d+$') {
        throw '读取发布版本失败'
    }
    $flags = @('--locked')
    if ($Offline) { $flags += '--offline' }
    $metadata = cargo metadata --no-deps --format-version 1 @flags | ConvertFrom-Json
    if ($LASTEXITCODE -ne 0) { throw '读取 Cargo 工作区失败' }
    $tauri = Get-Content -Raw -Encoding utf8 'crates/cursor-desktop/tauri.conf.json' | ConvertFrom-Json
    if ($tauri.version -ne $version -or $metadata.packages.Where({ $_.version -ne $version }).Count) {
        throw 'Cargo、Tauri 与发布版本不一致'
    }
    if (-not $UseExistingFrontend) {
        wails3 task common:build:frontend
        if ($LASTEXITCODE -ne 0) { throw '生成绑定或构建前端失败' }
    }
    Push-Location frontend
    try {
        node ./scripts/assert-build-output.mjs
        if ($LASTEXITCODE -ne 0) { throw '前端资源不完整' }
    } finally {
        Pop-Location
    }
    cargo build --release -p cursor-desktop --features tauri/custom-protocol @flags
    if ($LASTEXITCODE -ne 0) { throw 'Rust 桌面端构建失败' }
    $source = Get-Item -LiteralPath (Join-Path $metadata.target_directory 'release/cursor-desktop.exe')
    if ($source.VersionInfo.ProductVersion -ne $version) { throw '可执行文件的产品版本不一致' }
    $directory = New-Item -ItemType Directory -Force -Path "bin/release/$version"
    $name = "cursor-byok-$version-rust-windows-x64.exe"
    $destination = Join-Path $directory.FullName $name
    Copy-Item -LiteralPath $source.FullName -Destination $destination
    $hash = (Get-FileHash -Algorithm SHA256 -LiteralPath $destination).Hash.ToLowerInvariant()
    if ($hash -ne (Get-FileHash -Algorithm SHA256 -LiteralPath $source.FullName).Hash) {
        throw '复制后的文件校验失败'
    }
    # 发布任务在 Linux 上复核完整校验行，固定使用 LF。
    "$hash  $name`n" | Set-Content -LiteralPath "$destination.sha256" -Encoding utf8NoBOM -NoNewline
    Write-Output "$destination  SHA256 $hash"
} finally {
    Pop-Location
}
