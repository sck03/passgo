$ErrorActionPreference = 'Stop'
Set-StrictMode -Version Latest
Push-Location (Split-Path -Parent $PSScriptRoot)
try {
    $version = python scripts/build_version.py | ConvertFrom-Json
    if ($LASTEXITCODE -ne 0) { throw 'Source identification failed' }
    foreach ($entry in $version.PSObject.Properties) {
        [Environment]::SetEnvironmentVariable($entry.Name, $entry.Value, 'Process')
    }
    $env:CARGO_TARGET_DIR = Join-Path (Get-Location) 'target'
    New-Item -ItemType Directory -Force -Path 'dist/windows' | Out-Null
    # Avoid two simultaneous ThinLTO links on memory-constrained build hosts.
    $jobs = if ($env:CARGO_BUILD_JOBS) { $env:CARGO_BUILD_JOBS } else { '1' }
    cargo build --locked --release --jobs $jobs -p passgo -p passgo-desktop
    if ($LASTEXITCODE -ne 0) { throw 'Windows compilation failed' }
    Copy-Item -LiteralPath 'target/release/passgo.exe', 'target/release/passgo-desktop.exe', 'scripts/network_supervisor.py' -Destination 'dist/windows'
    python scripts/package-notices.py dist/windows
    if ($LASTEXITCODE -ne 0) { throw 'License packaging failed' }
    python scripts/build_version.py --write-manifest dist/windows/BUILD.json
    if ($LASTEXITCODE -ne 0) { throw 'Build identification failed' }
    python scripts/package-checksums.py dist/windows
    if ($LASTEXITCODE -ne 0) { throw 'Checksum generation failed' }
} finally { Pop-Location }
