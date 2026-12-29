# Disposable fixtures only; no cleanup touches the real workspace artifacts.
$ErrorActionPreference = 'Stop'
$project = Split-Path -Parent $PSScriptRoot
$parent = $project
foreach ($name in @('.local', 'tests')) {
    $parent = Join-Path $parent $name
    [void][IO.Directory]::CreateDirectory($parent)
    if ((Get-Item -LiteralPath $parent -Force).Attributes -band [IO.FileAttributes]::ReparsePoint) {
        throw 'Linked fixture parent.'
    }
}
$fixture = Join-Path $parent ('cleanup-' + [guid]::NewGuid().ToString('N'))
New-Item -ItemType Directory -Path $fixture | Out-Null
New-Item -ItemType Directory -Path (Join-Path $fixture 'scripts') | Out-Null
$cleaner = Join-Path $fixture 'scripts/Clean-Workspace.ps1'
Copy-Item -LiteralPath (Join-Path $PSScriptRoot 'Clean-Workspace.ps1') -Destination $cleaner
Copy-Item -LiteralPath (Join-Path $PSScriptRoot 'verify_package_archive.py') -Destination (Join-Path $fixture 'scripts')
git -C $fixture init -q
git -C $fixture -c user.name=Fixture -c user.email=fixture@example.invalid -c core.hooksPath=empty-hooks commit --allow-empty --no-gpg-sign -qm fixture
if ($LASTEXITCODE -ne 0) { throw 'Cannot initialize cleanup fixture.' }
$head = (git -C $fixture rev-parse --short=12 HEAD).Trim()

function Put([string]$relative, [string]$text) {
    $path = Join-Path $fixture $relative
    New-Item -ItemType Directory -Path (Split-Path -Parent $path) -Force | Out-Null
    [IO.File]::WriteAllText($path, $text)
}
function Require([bool]$condition, [string]$message) {
    if (!$condition) { throw $message }
}
Add-Type -AssemblyName System.IO.Compression.FileSystem
function Archive([string]$path, [string]$name, [string]$text) {
    $stream = [IO.File]::Open($path, 'Create')
    $zip = [IO.Compression.ZipArchive]::new($stream, [IO.Compression.ZipArchiveMode]::Create)
    try {
        $entry = $zip.CreateEntry($name).Open()
        try { $bytes = [Text.Encoding]::UTF8.GetBytes($text); $entry.Write($bytes, 0, $bytes.Length) }
        finally { $entry.Dispose() }
    } finally { $zip.Dispose(); $stream.Dispose() }
}

$package = "dist/ci/$head/windows-x86_64-v0.2.0-r83-2026-12-19-12345678"
$current = Join-Path $fixture "$package/passgo.exe"
$archive = Join-Path $fixture "$package/artifact.zip"
$old = 'dist/ci/000000000000/windows-x86_64'
$oldDated = 'dist/ci/000000000000/windows-x86_64-v0.2.0-r81-2026-12-18-12345678'
$evidence = 'dist/ci/000000000000/linux-release-acceptance/failure.log'
Put "$package/passgo.exe" 'current'
$hash = (Get-FileHash -LiteralPath $current -Algorithm SHA256).Hash.ToLowerInvariant()
Put "$package/SHA256SUMS" "$hash  passgo.exe`n"
Put "$old/passgo.exe" 'old'
Put "$oldDated/passgo.exe" 'old dated package'
Put 'dist/ci/000000000000/linux-x86_64/passgo' 'last working Linux build'
Put 'dist/ci/000000000000/linux-release-acceptance/target/release/passgo' 'historical binary'
Put 'target/x86_64-unknown-linux-gnu/release/passgo' 'obsolete local Linux build'
Put 'target/x86_64-unknown-linux-musl/debug/deps/fixture-cache' 'rebuildable cross test cache'
Put 'target/aarch64-unknown-linux-musl/release/deps/fixture-cache' 'rebuildable ARM release cache'
Put 'target/aarch64-unknown-linux-musl/release/passgo' 'current ARM executable'
Put $evidence 'failure evidence'
Put '.local/state/fakeip.journal' 'persistent'
Put '.local/private/client.toml' 'private'
Put 'vendor/netstack-smoltcp-0.2.5/src/lib.rs' 'retained source'
Put 'vendor/netstack-smoltcp-0.2.5/target/debug/deps/cache' 'compilation cache'
Put '.local/target/debug/deps/cache' 'local debug cache'
Put '.local/target/debug/.cargo-lock' ''
Put '.local/target/release/passgo.exe' 'local release'
Put '.local/tests/keep' 'independent test files'
Put '.local/tools/keep' 'independent compiler'
$localCache = Join-Path $fixture '.local/target/debug/deps/cache'
$lockPath = Join-Path $fixture '.local/target/debug/.cargo-lock'
& $cleaner -BuildOnly | Out-Null
Require (Test-Path -LiteralPath $localCache) 'Build preview deleted local cache.'
$lease = [IO.File]::Open($lockPath, 'Open', 'ReadWrite', 'None')
try {
    $rejected = $false
    try { & $cleaner -Apply -BuildOnly | Out-Null }
    catch { $rejected = $_.Exception.Message -like 'Workspace build lock is in use:*' }
    Require $rejected 'Cleanup ignored a live local Cargo profile.'
    Require (Test-Path -LiteralPath $localCache) 'Cleanup touched a locked cache.'
} finally { $lease.Dispose() }
& $cleaner -Apply -BuildOnly | Out-Null
Require (!(Test-Path -LiteralPath $localCache)) 'Build-only left an unlocked local cache.'
foreach ($kept in @('.local/target/debug/.cargo-lock', '.local/target/release/passgo.exe', '.local/tests/keep', '.local/tools/keep', '.local/private/client.toml')) {
    Require (Test-Path -LiteralPath (Join-Path $fixture $kept)) 'Build-only removed a protected file.'
}
# Restore this fixture for the subsequent full-cleanup assertions.
Put 'target/x86_64-unknown-linux-musl/debug/deps/fixture-cache' 'rebuildable cross test cache'
Archive $archive 'passgo.exe' 'current'
& $cleaner -KeepTools -PruneOldArtifacts -PruneDownloadedArchives | Out-Null
Require (Test-Path -LiteralPath $archive) 'Preview removed an archive.'
Require (Test-Path -LiteralPath (Join-Path $fixture $old)) 'Preview removed an old package.'
& $cleaner -Apply -KeepTools -PruneOldArtifacts -PruneDownloadedArchives | Out-Null
Require (!(Test-Path -LiteralPath $archive)) 'Identical archive was not removed.'
Require (!(Test-Path -LiteralPath (Join-Path $fixture $old))) 'Old package was not removed.'
Require (!(Test-Path -LiteralPath (Join-Path $fixture $oldDated))) 'Old dated package was not removed after current package validation.'
Require (!(Test-Path -LiteralPath (Join-Path $fixture 'vendor/netstack-smoltcp-0.2.5/target/debug/deps/cache'))) 'Vendored compilation cache was not removed.'
Require (!(Test-Path -LiteralPath (Join-Path $fixture 'target/x86_64-unknown-linux-musl/debug/deps/fixture-cache'))) 'Cross test cache was not removed.'
Require (!(Test-Path -LiteralPath (Join-Path $fixture 'target/aarch64-unknown-linux-musl/release/deps/fixture-cache'))) 'ARM release cache was not removed.'
Require (Test-Path -LiteralPath (Join-Path $fixture 'target/aarch64-unknown-linux-musl/release/passgo')) 'Current ARM executable was removed.'
Require (Test-Path -LiteralPath (Join-Path $fixture 'vendor/netstack-smoltcp-0.2.5/src/lib.rs')) 'Vendored source was removed.'
Require (Test-Path -LiteralPath (Join-Path $fixture 'dist/ci/000000000000/linux-x86_64/passgo')) 'A platform without a verified replacement was removed.'
Require (Test-Path -LiteralPath (Join-Path $fixture 'dist/ci/000000000000/linux-release-acceptance/target/release/passgo')) 'An unreplaced historical executable was removed.'
Require (Test-Path -LiteralPath (Join-Path $fixture 'target/x86_64-unknown-linux-gnu/release/passgo')) 'Unreplaced local Linux executable was removed.'
foreach ($kept in @($current, (Join-Path $fixture $evidence), (Join-Path $fixture '.local/state/fakeip.journal'), (Join-Path $fixture '.local/private/client.toml'))) {
    Require (Test-Path -LiteralPath $kept) 'Cleanup removed a protected file.'
}
Put '.local/state/fakeip.db' ''
Put '.local/private/test-vps-setup/state/fakeip.db' ''
Put '.local/state/advanced-fakeip.db' 'live mappings'
Put '.local/logs/ci-job-123.log' 'duplicate remote CI log'
Put '.local/logs/runtime/owned.log' 'product log'
Put '.local/reports/failure.log' 'original failure evidence'
Put '.local/tools/browsers/review-cache' 'rebuildable browser'
foreach ($review in @('abcd1234','abcdef12')) {
    Put "target/passgo-review-$review/CACHEDIR.TAG" 'Cargo'
    Put "target/passgo-review-$review/.rustc_info.json" '{}'
    Put "target/passgo-review-$review/debug/deps/cache" 'rebuildable'
}
Put 'target/passgo-review-abcdef12/notes' 'custom target'
& $cleaner -KeepTools -PruneTestArtifacts | Out-Null
Require (Test-Path -LiteralPath (Join-Path $fixture '.local/state/fakeip.db')) 'Test artifact preview deleted a database.'
& $cleaner -Apply -KeepTools -PruneTestArtifacts | Out-Null
Require (!(Test-Path -LiteralPath (Join-Path $fixture 'target/passgo-review-abcd1234/debug'))) 'Review profile retained.'
Require (Test-Path -LiteralPath (Join-Path $fixture 'target/passgo-review-abcdef12/debug/deps/cache')) 'Custom target removed.'
foreach ($removed in @('.local/state/fakeip.db', '.local/private/test-vps-setup/state/fakeip.db', '.local/logs/ci-job-123.log', '.local/tools/browsers/review-cache')) {
    Require (!(Test-Path -LiteralPath (Join-Path $fixture $removed))) 'Disposable test artifact was retained.'
}
foreach ($kept in @('.local/state/advanced-fakeip.db', '.local/logs/runtime/owned.log', '.local/reports/failure.log', '.local/private/client.toml', '.local/tools/keep')) {
    Require (Test-Path -LiteralPath (Join-Path $fixture $kept)) 'Test artifact cleanup removed persistent data or evidence.'
}
$fullHead = (git -C $fixture rev-parse HEAD).Trim()
Put "dist/ci/$head/vps-x86_64/passgo-vps-x86_64.tar.gz" 'verified VPS replacement'
Put "dist/ci/$head/vps-x86_64/BUILD.json" ('{"commit":"'+$fullHead+'","build":83}')
$vpsHash = (Get-FileHash -LiteralPath (Join-Path $fixture "dist/ci/$head/vps-x86_64/passgo-vps-x86_64.tar.gz") -Algorithm SHA256).Hash.ToLowerInvariant()
Put "dist/ci/$head/vps-x86_64/SHA256SUMS" "$vpsHash  passgo-vps-x86_64.tar.gz`n"
Put "dist/ci/$head/vps-x86_64/passgo-vps-x86_64.tar.gz.sha256" "$vpsHash  passgo-vps-x86_64.tar.gz`n"
$legacy = 'dist/public/vps-v0.2.0-r1-2026-12-01-00000000'
Put "$legacy/passgo-vps-x86_64.tar.gz" 'old'
Put "$legacy/passgo-vps-aarch64.tar.gz" 'only ARM build'
Put "$legacy/notes" 'retain'
Put 'dist/ci/000000000000/vps/passgo-vps-x86_64.tar.gz' 'old VPS archive'
Put 'dist/ci/000000000000/vps/release.json' '{"commit":"0000000000000000000000000000000000000000","tag":"vps-v0.2.0-r1-2026-12-01-00000000"}'
$oldVpsHash = (Get-FileHash -LiteralPath (Join-Path $fixture 'dist/ci/000000000000/vps/passgo-vps-x86_64.tar.gz') -Algorithm SHA256).Hash.ToLowerInvariant()
Put 'dist/ci/000000000000/vps/SHA256SUMS' "$oldVpsHash  passgo-vps-x86_64.tar.gz`n"
& $cleaner -KeepTools -PruneSupersededArtifacts | Out-Null
Require (Test-Path -LiteralPath (Join-Path $fixture 'dist/ci/000000000000/vps')) 'Replacement preview removed an old archive.'
Put "dist/ci/$head/vps-x86_64/passgo-vps-x86_64.tar.gz" 'corrupt replacement'
$rejected = $false
try { & $cleaner -Apply -KeepTools -PruneSupersededArtifacts | Out-Null } catch { $rejected = $true }
Require $rejected 'Superseded pruning accepted a corrupted replacement.'
Require (Test-Path -LiteralPath (Join-Path $fixture 'dist/ci/000000000000/vps')) 'Failed replacement verification removed the old package.'
Put "dist/ci/$head/vps-x86_64/passgo-vps-x86_64.tar.gz" 'verified VPS replacement'
& $cleaner -Apply -KeepTools -PruneSupersededArtifacts | Out-Null
Require (!(Test-Path -LiteralPath (Join-Path $fixture 'dist/ci/000000000000/vps'))) 'Verified newer architecture did not replace the old archive.'
Require (Test-Path -LiteralPath (Join-Path $fixture "dist/ci/$head/vps-x86_64")) 'Newest verified package was removed.'
Require (!(Test-Path -LiteralPath (Join-Path $fixture "$legacy/passgo-vps-x86_64.tar.gz"))) 'Old public archive retained.'
Require (Test-Path -LiteralPath (Join-Path $fixture "$legacy/passgo-vps-aarch64.tar.gz")) 'Unreplaced architecture removed.'
Require (Test-Path -LiteralPath (Join-Path $fixture "$legacy/notes")) 'Non-package files removed.'
Require (Test-Path -LiteralPath (Join-Path $fixture $evidence)) 'Replacement pruning removed failure evidence.'

$linuxPackage = "dist/ci/$head/linux-x86_64"
Put "$linuxPackage/passgo" 'current Linux build'
$linuxHash = (Get-FileHash -LiteralPath (Join-Path $fixture "$linuxPackage/passgo") -Algorithm SHA256).Hash.ToLowerInvariant()
Put "$linuxPackage/SHA256SUMS" "$linuxHash  passgo`n"
& $cleaner -Apply -KeepTools -PruneOldArtifacts | Out-Null
Require (!(Test-Path -LiteralPath (Join-Path $fixture 'dist/ci/000000000000/linux-release-acceptance/target/release/passgo'))) 'Replaced historical executable was not removed.'
Require (!(Test-Path -LiteralPath (Join-Path $fixture 'target/x86_64-unknown-linux-gnu/release/passgo'))) 'Verified replacement did not permit pruning obsolete local Linux executable.'
Require (Test-Path -LiteralPath (Join-Path $fixture $evidence)) 'Pruning a historical executable removed its evidence.'

Archive $archive 'passgo.exe' 'changed'
$armPackage = "dist/ci/$head/openwrt-aarch64-unknown-linux-musl"
Put "$armPackage/passgo.apk" 'verified ARM replacement'
Put "$armPackage/BUILD.json" ('{"commit":"'+$fullHead+'","build":83}')
$armHash = (Get-FileHash -LiteralPath (Join-Path $fixture "$armPackage/passgo.apk") -Algorithm SHA256).Hash.ToLowerInvariant()
Put "$armPackage/SHA256SUMS" "$armHash  passgo.apk`n"
foreach ($release in @('r80','r81')) {
    Put ".local/reports/$release/deploy/BUILD.json" ('{"PASSGO_COMMIT":"'+$fullHead+'","PASSGO_BUILD":"80"}')
    Put ".local/reports/$release/deploy/passgo.apk" 'old staging package'
    $stageHash = (Get-FileHash -LiteralPath (Join-Path $fixture ".local/reports/$release/deploy/passgo.apk") -Algorithm SHA256).Hash.ToLowerInvariant()
    Put ".local/reports/$release/deploy/SHA256SUMS" "$stageHash  passgo.apk`n"
}
Put '.local/reports/r80/failure.log' 'preserve evidence outside staging'
Put '.local/reports/r81/deploy/config.private.toml' 'preserve private configuration'
Put '.local/tools/pdf-python/cache' 'duplicated cleanup child'
& $cleaner -PruneTestArtifacts -PruneStagingArtifacts | Out-Null
Require (Test-Path -LiteralPath (Join-Path $fixture '.local/reports/r80/deploy')) 'Staging preview removed files.'
& $cleaner -Apply -PruneTestArtifacts -PruneStagingArtifacts | Out-Null
Require (!(Test-Path -LiteralPath (Join-Path $fixture '.local/reports/r80/deploy'))) 'Verified disposable staging remained.'
Require (Test-Path -LiteralPath (Join-Path $fixture '.local/reports/r80/failure.log')) 'Staging cleanup removed evidence.'
Require (Test-Path -LiteralPath (Join-Path $fixture '.local/reports/r81/deploy/config.private.toml')) 'Staging cleanup removed private data.'
$cleanup = Get-Content -LiteralPath (Join-Path $fixture '.local/reports/cleanup.json') -Raw | ConvertFrom-Json
Require (@($cleanup.removed | Where-Object path -like '.local/tools*').Count -eq 1) 'Overlapping cleanup targets were counted twice.'
& $cleaner -Apply -KeepTools -PruneDownloadedArchives | Out-Null
Require (Test-Path -LiteralPath $archive) 'Archive with different contents was removed.'
Archive $archive 'missing.exe' 'current'
& $cleaner -Apply -KeepTools -PruneDownloadedArchives | Out-Null
Require (Test-Path -LiteralPath $archive) 'Archive with missing extracted files was removed.'
Archive $archive '../outside.exe' 'current'
$rejected = $false
try { & $cleaner -Apply -KeepTools -PruneDownloadedArchives | Out-Null }
catch { $rejected = $true }
Require $rejected 'Archive path traversal was not rejected.'

# Report pruning retains each architecture's newest verified package and evidence.
foreach ($item in @(
    @{Revision=80;Arch='aarch64';Base='release-r80/artifacts/openwrt/arm64'},
    @{Revision=84;Arch='aarch64';Base='luci-live-20261229/r84/openwrt'},
    @{Revision=81;Arch='x86_64';Base='release-r81/artifacts/openwrt/amd64'}
)) {
    $base = ".local/reports/$($item.Base)"
    $binary = "passgo-$($item.Arch)-unknown-linux-musl"
    Put "$base/$binary" "verified build $($item.Revision)"
    Put "$base/passgo-0.2.0.apk" "package $($item.Revision)"
    Put "$base/BUILD.json" ('{"commit":"'+$fullHead+'","build":'+$item.Revision+'}')
    $sum = foreach ($name in @($binary,'passgo-0.2.0.apk')) {
        $digest = (Get-FileHash -LiteralPath (Join-Path $fixture "$base/$name") -Algorithm SHA256).Hash
        "$digest  $name"
    }
    Put "$base/SHA256SUMS" ($sum -join "`n")
    Put "$base/failure.log" 'keep diagnostic evidence'
    Put "$base/router-backup_usr_bin_passgo" 'keep recovery binary'
}
$oldReport = '.local/reports/release-r80/artifacts/openwrt/arm64'
& $cleaner -KeepTools -PruneReportPackages | Out-Null
Require (Test-Path -LiteralPath (Join-Path $fixture "$oldReport/passgo-aarch64-unknown-linux-musl")) 'Report preview removed a binary.'
& $cleaner -Apply -KeepTools -PruneReportPackages | Out-Null
Require (!(Test-Path -LiteralPath (Join-Path $fixture "$oldReport/passgo-aarch64-unknown-linux-musl"))) 'Superseded report binary retained.'
Require (!(Test-Path -LiteralPath (Join-Path $fixture "$oldReport/passgo-0.2.0.apk"))) 'Superseded report package retained.'
foreach ($name in @('BUILD.json','SHA256SUMS','failure.log','router-backup_usr_bin_passgo')) {
    Require (Test-Path -LiteralPath (Join-Path $fixture "$oldReport/$name")) 'Report cleanup removed identity, diagnostics or recovery data.'
}
foreach ($kept in @('luci-live-20261229/r84/openwrt/passgo-aarch64-unknown-linux-musl',
                    'release-r81/artifacts/openwrt/amd64/passgo-x86_64-unknown-linux-musl')) {
    Require (Test-Path -LiteralPath (Join-Path $fixture ".local/reports/$kept")) 'Latest architecture removed.'
}
& $cleaner -Apply -KeepTools -PruneReportPackages | Out-Null

Put '.local/cache/sentinel' 'preserve on validation failure'
Put "$package/passgo.exe" 'corrupt'
$rejected = $false
try { & $cleaner -Apply -KeepTools -PruneOldArtifacts | Out-Null }
catch { $rejected = $true }
Require $rejected 'Invalid current package was accepted.'
Require (Test-Path -LiteralPath (Join-Path $fixture '.local/cache/sentinel')) 'Cleanup mutated files before verification.'
# Preserve failed fixtures for inspection. Only an entirely successful run can
# release its own disposable Git repository, corrupt archives and mock binaries.
$resolved = (Resolve-Path -LiteralPath $fixture).ProviderPath
Require ((Split-Path -Parent $resolved) -eq (Resolve-Path -LiteralPath $parent).ProviderPath) 'Unexpected fixture parent.'
Require ((Split-Path -Leaf $resolved) -cmatch '^cleanup-[0-9a-f]{32}$') 'Unexpected fixture name.'
Require ($resolved -eq $fixture) 'Unexpected fixture path.'
Require (!((Get-Item -LiteralPath $resolved -Force).Attributes -band [IO.FileAttributes]::ReparsePoint)) 'Linked fixture.'
Require (!(Get-ChildItem -LiteralPath $resolved -Force -Recurse -Attributes ReparsePoint)) 'Linked fixture contents.'
for ($attempt = 0; $attempt -lt 3; $attempt++) {
    Remove-Item -LiteralPath $resolved -Recurse -Force -ErrorAction SilentlyContinue
    if (!(Test-Path -LiteralPath $resolved)) { break }
    Start-Sleep -Milliseconds 250
}
Require (!(Test-Path -LiteralPath $resolved)) 'Verified fixture could not be removed.'
Write-Output 'Cleanup: preview, preservation, duplicate comparison, missing files, traversal and checksum failure passed.'
