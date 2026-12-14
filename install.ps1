# Install the prebuilt Timbre provider plugins on Windows x64 (PowerShell 5.1 or 7).
#
#   irm https://raw.githubusercontent.com/gettimbre/timbre-providers/main/install.ps1 | iex
#
# -PrintToml            after installing, print one [providers.plugins.<id>]
#                       block per plugin to the output stream, ready to append
#                       to timbre.toml; same as $env:TIMBRE_PRINT_TOML = 1,
#                       which `irm | iex` cannot pass as a switch
# $env:TIMBRE_PROVIDERS_VERSION
#                       release tag to install (default: the latest release)
# $env:TIMBRE_PLUGINS_DIR
#                       where the plugins go (default: $env:LOCALAPPDATA\timbre\plugins)
# $env:TIMBRE_PROVIDERS_BASE_URL
#                       a directory holding the archives and SHA256SUMS.txt, used
#                       instead of the release downloads; for testing this script
#
# To pass -PrintToml to the piped script:
#
#   & ([scriptblock]::Create((irm https://raw.githubusercontent.com/gettimbre/timbre-providers/main/install.ps1))) -PrintToml
param([switch]$PrintToml)

# Under `iex` an `exit` would close the caller's shell, so failures throw.
& {
    $ErrorActionPreference = 'Stop'
    # Invoke-WebRequest's progress bar slows 5.1 downloads by an order of magnitude.
    $ProgressPreference = 'SilentlyContinue'
    $repo = 'gettimbre/timbre-providers'

    if ($PSVersionTable.PSVersion.Major -lt 6) {
        [Net.ServicePointManager]::SecurityProtocol = [Net.ServicePointManager]::SecurityProtocol -bor [Net.SecurityProtocolType]::Tls12
    }
    if (-not [Environment]::Is64BitOperatingSystem) {
        throw "timbre-providers install: no prebuilt plugins for 32-bit Windows; build from source: https://github.com/$repo"
    }
    $target = 'x86_64-pc-windows-msvc'

    # Progress goes to stderr so `-PrintToml > file` keeps only the TOML.
    function Write-Status([string]$Message) { [Console]::Error.WriteLine($Message) }

    function Get-Url([string]$Uri, [string]$OutFile) {
        try {
            Invoke-WebRequest -UseBasicParsing -Uri $Uri -OutFile $OutFile
        } catch {
            throw "timbre-providers install: could not download $Uri ($_)"
        }
    }

    $version = $env:TIMBRE_PROVIDERS_VERSION
    if ($version -and -not $version.StartsWith('v')) { $version = "v$version" }
    if (-not $version -and -not $env:TIMBRE_PROVIDERS_BASE_URL) {
        # github.com/<repo>/releases/latest redirects to the latest tag; unlike
        # the API it has no anonymous rate limit.
        $request = [Net.WebRequest]::Create("https://github.com/$repo/releases/latest")
        $request.Method = 'HEAD'
        try {
            $response = $request.GetResponse()
            $latest = $response.ResponseUri.AbsoluteUri
            $response.Close()
        } catch {
            throw "timbre-providers install: could not reach github.com ($_)"
        }
        if ($latest -notmatch '/releases/tag/([^/]+)$') { throw "timbre-providers install: $repo has no release yet" }
        $version = $Matches[1]
    }
    if (-not $version) { throw 'timbre-providers install: set $env:TIMBRE_PROVIDERS_VERSION together with $env:TIMBRE_PROVIDERS_BASE_URL' }

    $tmp = Join-Path ([IO.Path]::GetTempPath()) ('timbre-providers-' + [Guid]::NewGuid().ToString('N'))
    New-Item -ItemType Directory -Path $tmp | Out-Null
    try {
        function Get-Asset([string]$Name) {
            $out = Join-Path $tmp $Name
            if ($env:TIMBRE_PROVIDERS_BASE_URL) {
                Get-Url "$env:TIMBRE_PROVIDERS_BASE_URL/$Name" $out
            } else {
                Get-Url "https://github.com/$repo/releases/download/$version/$Name" $out
            }
            return $out
        }

        $archive = "timbre-providers-$version-$target.zip"
        Write-Status "Downloading $archive"
        $zip = Get-Asset $archive
        $sums = Get-Asset 'SHA256SUMS.txt'

        $expected = $null
        foreach ($line in Get-Content $sums) {
            $fields = $line.Trim() -split '\s+'
            if ($fields.Count -ge 2 -and $fields[1].TrimStart('*') -eq $archive) { $expected = $fields[0].ToLowerInvariant() }
        }
        if (-not $expected) { throw "timbre-providers install: $archive is not listed in SHA256SUMS.txt" }
        $actual = (Get-FileHash -Algorithm SHA256 -LiteralPath $zip).Hash.ToLowerInvariant()
        if ($actual -ne $expected) {
            throw "timbre-providers install: SHA-256 mismatch for ${archive}: expected $expected, got $actual"
        }
        Write-Status 'SHA-256 verified'

        $unpacked = Join-Path $tmp 'unpacked'
        Expand-Archive -LiteralPath $zip -DestinationPath $unpacked

        $dir = $env:TIMBRE_PLUGINS_DIR
        if (-not $dir) { $dir = Join-Path $env:LOCALAPPDATA 'timbre\plugins' }
        New-Item -ItemType Directory -Force -Path $dir | Out-Null
        $dir = (Resolve-Path -LiteralPath $dir).ProviderPath

        $installed = @()
        foreach ($exe in Get-ChildItem -LiteralPath $unpacked -Filter 'provider-*.exe' -File) {
            # The id becomes a TOML table name below.
            if (($exe.BaseName -replace '^provider-', '') -cnotmatch '^[a-z][a-z0-9_]*$') {
                throw "timbre-providers install: unexpected file in the archive: $($exe.Name)"
            }
            $dest = Join-Path $dir $exe.Name
            try {
                Copy-Item -Force -LiteralPath $exe.FullName -Destination $dest
            } catch {
                throw "timbre-providers install: could not replace $dest; stop the Timbre server that runs it and try again ($_)"
            }
            Write-Status "Installed $dest"
            $installed += $dest
        }
        if ($installed.Count -eq 0) { throw 'timbre-providers install: the archive holds no provider-*.exe' }
    } finally {
        Remove-Item -Recurse -Force -LiteralPath $tmp -ErrorAction SilentlyContinue
    }

    if ($PrintToml -or $env:TIMBRE_PRINT_TOML -in @('1', 'true', 'yes')) {
        if ($dir -match '[\x00-\x1f\x7f]') {
            throw 'timbre-providers install: the plugins directory name has a control character; it cannot go into timbre.toml'
        }
        foreach ($path in $installed) {
            $id = [IO.Path]::GetFileNameWithoutExtension($path) -replace '^provider-', ''
            # Forward slashes need no escaping in a TOML string and Windows accepts them.
            $binary = $path.Replace('\', '/').Replace('"', '\"')
            $hash = (Get-FileHash -Algorithm SHA256 -LiteralPath $path).Hash.ToLowerInvariant()
            Write-Output "[providers.plugins.$id]`nbinary = `"$binary`"`nsha256 = `"$hash`"`n"
        }
    } else {
        Write-Status 'Run again with -PrintToml (or $env:TIMBRE_PRINT_TOML = 1) for the [providers.plugins.<id>] blocks to add to timbre.toml'
    }
}
