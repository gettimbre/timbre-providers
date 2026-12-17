<#
.SYNOPSIS
Prints [providers.plugins.<id>] blocks for timbre.toml with real SHA-256 pins.

.EXAMPLE
pwsh -File scripts/print-toml.ps1 -Build
pwsh -File scripts/print-toml.ps1 -Providers yandex,tidal > plugins.toml
#>
param(
    [switch]$Build,
    [string[]]$Providers = @('apple', 'soundcloud', 'yandex', 'spotify', 'ytm', 'qobuz', 'tidal', 'bandcamp'),
    [string]$TargetDir
)

$ErrorActionPreference = 'Stop'
# pwsh -File passes `a,b` as one string.
$Providers = $Providers | ForEach-Object { $_ -split ',' } | ForEach-Object { $_.Trim() } | Where-Object { $_ }
$root = Split-Path -Parent $PSScriptRoot
if (-not $TargetDir) { $TargetDir = Join-Path $root 'target/release' }

# Placeholders only; fill them in timbre.toml, never here. A leading `?`
# marks an optional key, printed commented out.
$envs = [ordered]@{
    apple      = [ordered]@{ TIMBRE_APPLE_DEV_TOKEN = '?<developer jwt>'; TIMBRE_APPLE_STOREFRONT = '?us' }
    soundcloud = [ordered]@{ TIMBRE_SC_CLIENT_ID = '?<web client id>' }
    yandex     = [ordered]@{ TIMBRE_YM_SIGN_KEY = '<get-file-info signing key>'; TIMBRE_YM_QUALITY = '?lossless' }
    spotify    = [ordered]@{ TIMBRE_SPOTIFY_CLIENT_ID = '?<dashboard client id>'; TIMBRE_SPOTIFY_CLIENT_SECRET = '?<dashboard client secret>' }
    ytm        = [ordered]@{ TIMBRE_YTDLP_BIN = '?<path to yt-dlp>' }
    qobuz      = [ordered]@{ TIMBRE_QOBUZ_APP_ID = '<app id>'; TIMBRE_QOBUZ_APP_SECRET = '<app secret>' }
    tidal      = [ordered]@{ TIMBRE_TIDAL_CLIENT_ID = '<client id>'; TIMBRE_TIDAL_CLIENT_SECRET = '?<client secret>' }
    bandcamp   = [ordered]@{}
}

$unknown = $Providers | Where-Object { -not $envs.Contains($_) }
if ($unknown) { throw "unknown provider(s): $($unknown -join ', ')" }

if ($Build) {
    $bins = $Providers | ForEach-Object { '--bin'; "provider-$_" }
    Push-Location $root
    try {
        & cargo build --release @bins
        if ($LASTEXITCODE -ne 0) { throw "cargo build failed with exit code $LASTEXITCODE" }
    } finally { Pop-Location }
}

$exe = if ($IsWindows -or $env:OS -eq 'Windows_NT') { '.exe' } else { '' }
$missing = @()
foreach ($id in $Providers) {
    $bin = Join-Path $TargetDir "provider-$id$exe"
    if (-not (Test-Path -LiteralPath $bin)) { $missing += $bin; continue }
    $full = (Resolve-Path -LiteralPath $bin).Path -replace '\\', '/'
    $sha = (Get-FileHash -LiteralPath $bin -Algorithm SHA256).Hash.ToLowerInvariant()
    "[providers.plugins.$id]"
    "binary = `"$full`""
    "sha256 = `"$sha`""
    if ($envs[$id].Count -gt 0) {
        ''
        "[providers.plugins.$id.env]"
        foreach ($k in $envs[$id].Keys) {
            $v = $envs[$id][$k]
            if ($v.StartsWith('?')) { "# $k = `"$($v.Substring(1))`"" } else { "$k = `"$v`"" }
        }
    }
    ''
}
if ($missing) {
    Write-Warning "not built (run with -Build): $($missing -join ', ')"
    exit 1
}
