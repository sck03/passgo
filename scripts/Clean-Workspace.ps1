param([switch]$Apply, [switch]$KeepTools, [switch]$PruneOldArtifacts, [switch]$PruneDownloadedArchives, [switch]$PruneTestArtifacts, [switch]$PruneSupersededArtifacts, [switch]$PruneStagingArtifacts, [switch]$PruneReportPackages, [switch]$BuildOnly)
$ErrorActionPreference = 'Stop'
$project = (Resolve-Path -LiteralPath (Split-Path -Parent $PSScriptRoot)).Path
$rootPrefix = $project.TrimEnd('\','/') + [IO.Path]::DirectorySeparatorChar

function SafeTarget([string]$relative) {
    $candidate = [IO.Path]::GetFullPath((Join-Path $project $relative))
    if (!$candidate.StartsWith($rootPrefix, [StringComparison]::OrdinalIgnoreCase)) {
        throw "Cleanup path escapes workspace: $relative"
    }
    if (!(Test-Path -LiteralPath $candidate)) { return $null }
    $resolved = (Resolve-Path -LiteralPath $candidate).Path
    if (!$resolved.StartsWith($rootPrefix, [StringComparison]::OrdinalIgnoreCase)) {
        throw "Resolved cleanup path escapes workspace: $relative"
    }
    $ancestor = Get-Item -LiteralPath $resolved -Force
    while ($ancestor.FullName -ne $project) {
        if ($ancestor.Attributes -band [IO.FileAttributes]::ReparsePoint) { throw "Refusing linked cleanup path: $relative" }
        $ancestor = if ($ancestor -is [IO.FileInfo]) { $ancestor.Directory } else { $ancestor.Parent }
    }
    if ((Get-Item -LiteralPath $resolved -Force).PSIsContainer -and
        (Get-ChildItem -LiteralPath $resolved -Recurse -Force -Attributes ReparsePoint -ErrorAction Stop | Select-Object -First 1)) {
        throw "Refusing a cleanup tree containing links: $relative"
    }
    return $resolved
}

# Fixed allowlist: never remove configurations, credentials, source backups,
# persistent FakeIP journals, current rules, licenses or the data publisher repo.
$relativeTargets = @(
    'target/debug', 'target/tooling', 'target/tmp', 'target/vendor',
    'target/x86_64-unknown-linux-musl/debug', 'target/aarch64-unknown-linux-musl/debug',
    'target/x86_64-unknown-linux-gnu/debug',
    'vendor/netstack-smoltcp-0.2.5/target',
    'target/release/deps', 'target/release/build', 'target/release/incremental',
    'target/release/.fingerprint', 'target/release/examples',
    'target/x86_64-unknown-linux-gnu/release/deps',
    'target/x86_64-unknown-linux-gnu/release/build',
    'target/x86_64-unknown-linux-gnu/release/incremental',
    'target/x86_64-unknown-linux-gnu/release/.fingerprint',
    '.local/pgr-public/target', '.local/pgr-public/.cache',
    '.local/cache', '.local/research', '.local/tests', '.local/tmp',
    '.local/smoke', 'scripts/__pycache__', '.local/logs/passgo-ui.bmp',
    '.local/reports/completion-ui.bmp', '.local/reports/completion-ui.png',
    '.local/rules/pinned-verification', '.local/rules/release-verification',
    '.local/rules/cn-uncompressed.pgr', '.local/rules/cn.toml',
    # Superseded source downloads: native PGR packs and licenses remain in assets.
    '.local/rules/catalog', '.local/rules/upstream',
    'target/x86_64-unknown-linux-gnu/release/examples',
    'apps/android/app/build', 'apps/android/build', 'apps/android/.gradle',
    'apps/android/app/src/main/jniLibs', 'apps/apple/build'
)
# Cross-platform release intermediates are reproducible. Keep the executable,
# build identity and packaged SDK assets at each target's release root.
foreach ($triple in @('aarch64-unknown-linux-musl', 'aarch64-unknown-linux-gnu',
                     'x86_64-unknown-linux-musl', 'x86_64-pc-windows-gnu')) {
    foreach ($leaf in @('deps', 'build', 'incremental', '.fingerprint', 'examples')) {
        $relativeTargets += "target/$triple/release/$leaf"
    }
}
# Restrict cleanup to reproducible build outputs (plus explicitly requested
# verified package pruning). Never consume a caller-supplied target path.
if ($BuildOnly) {
    $relativeTargets = @($relativeTargets | Where-Object { $_ -like 'target/*' })
}
$emptyDatabases = @('.local/state/fakeip.db', '.local/state/advanced-fakeip.db', '.local/private/test-vps-setup/state/fakeip.db')
if ($PruneTestArtifacts -and !$BuildOnly) {
    # Disposable review tools and duplicated CI downloads; preserve raw failure
    # evidence, product logs, configurations and all nonempty persistent stores.
    $relativeTargets += '.local/tools/browsers', '.local/tools/pdf-python', '.local/tools/pdf-review'
    # The completed desktop replaces this probe. Retain the signed FXC binary,
    # its DLL and source metadata; only verified download archives are disposable.
    $relativeTargets += '.local/tools/gpui-probe',
        '.local/tools/windows-sdk-fxc/microsoft.windows.sdk.cpp.nupkg',
        '.local/tools/windows-sdk-fxc/sdk.nupkg'
    $logs = SafeTarget '.local/logs'
    if ($logs) {
        $relativeTargets += @(Get-ChildItem -LiteralPath $logs -File -Filter 'ci-job-*.log' |
            ForEach-Object { [IO.Path]::GetRelativePath($project, $_.FullName) })
    }
    foreach ($relative in $emptyDatabases) {
        $file = SafeTarget $relative
        if ($file -and (Get-Item -LiteralPath $file).Length -eq 0) { $relativeTargets += $relative }
    }
}
$relativeTargets += @($relativeTargets | Where-Object { $_ -like 'target/*' } | ForEach-Object { ".local/$_" })
if ($PruneTestArtifacts -and !$BuildOnly) {
    # Only disposable Cargo review profiles, never custom target directories.
    $target = SafeTarget 'target'
    if ($target) { foreach ($review in Get-ChildItem -LiteralPath $target -Directory -Force) {
        if ($review.Name -notmatch '^passgo-review-[0-9a-f]{8,40}$') { continue }
        $profile = SafeTarget "target/$($review.Name)"
        if (!(Test-Path -LiteralPath (Join-Path $profile 'CACHEDIR.TAG') -PathType Leaf) -or
            !(Test-Path -LiteralPath (Join-Path $profile '.rustc_info.json') -PathType Leaf)) { continue }
        $entries = @(Get-ChildItem -LiteralPath $profile -Force)
        if ($entries | Where-Object { $_.Name -notin @('CACHEDIR.TAG','.rustc_info.json','debug','tmp') }) { continue }
        foreach ($leaf in @('debug','tmp')) { $relativeTargets += "target/$($review.Name)/$leaf" }
    } }
}
function PackageGroup([string]$name) {
    if ($name -match '^(android-debug-apks|ios-unsigned|macos-(?:x86_64|aarch64)|apple-unsigned-archives-and-xcframework|linux-x86_64|windows-x86_64|vps-(x86_64|aarch64)|openwrt-(aarch64|armv7|x86_64)-unknown-linux-(musl|musleabihf))(?:-v[0-9]+\.[0-9]+\.[0-9]+-r[0-9]+-[0-9]{4}-[0-9]{2}-[0-9]{2}-[0-9a-f]{8})?$') {
        return $Matches[1]
    }
    return $null
}
function ArchiveIdentity([string]$directory) {
    $archive = SafeTarget ([IO.Path]::GetRelativePath($project, (Join-Path $directory 'artifact.zip')))
    if (!$archive) { return $null }
    $result = python (Join-Path $PSScriptRoot 'verify_package_archive.py') $archive
    if ($LASTEXITCODE -ne 0) { throw 'Replacement archive verification failed.' }
    return ($result | ConvertFrom-Json)
}
function VerifyPackage([string]$directory) {
    $manifests = @(Get-ChildItem -LiteralPath $directory -Recurse -File -Filter SHA256SUMS)
    if (!$manifests.Count) {
        if (!(ArchiveIdentity $directory)) { throw 'Replacement package has no checksums.' }
        return
    }
    foreach ($manifest in $manifests) {
        if ($manifest.Length -gt 1048576) { throw 'Replacement checksum manifest exceeds its bound.' }
        $entries = @(Get-Content -LiteralPath $manifest.FullName | Where-Object { $_.Trim() })
        if (!$entries.Count) { throw 'Replacement package has an empty checksum manifest.' }
        foreach ($entry in $entries) {
            if ($entry -notmatch '^([0-9a-fA-F]{64})\s+\*?(.+)$') { throw 'Invalid replacement checksum entry.' }
            $expected, $name = $Matches[1], $Matches[2]
            $candidate = [IO.Path]::GetFullPath((Join-Path $manifest.DirectoryName $name))
            if (!$candidate.StartsWith($manifest.DirectoryName + [IO.Path]::DirectorySeparatorChar, [StringComparison]::OrdinalIgnoreCase)) { throw 'Replacement checksum path escapes its package.' }
            $file = SafeTarget ([IO.Path]::GetRelativePath($project, $candidate))
            if (!$file -or (Get-FileHash -LiteralPath $file -Algorithm SHA256).Hash -ne $expected) { throw 'Replacement checksum mismatch.' }
        }
    }
}
if ($PruneReportPackages -and !$BuildOnly) {
    # Reports can contain repeated CI downloads. Keep their evidence and build
    # identity, plus the newest verified executable/package for each target.
    $reports = SafeTarget '.local/reports'
    $packages = @()
    if ($reports) { foreach ($report in Get-ChildItem -LiteralPath $reports -Directory) {
        $candidates = @()
        if ($report.Name -match '^release-r[0-9]+$') {
            $artifacts = SafeTarget ([IO.Path]::GetRelativePath($project, (Join-Path $report.FullName 'artifacts/openwrt')))
            if ($artifacts) { $candidates += @(Get-ChildItem -LiteralPath $artifacts -Directory | Select-Object -ExpandProperty FullName) }
        } elseif ($report.Name -match '^luci-live-[0-9]{8}$') {
            $candidates += Join-Path $report.FullName 'openwrt'
            foreach ($revision in Get-ChildItem -LiteralPath $report.FullName -Directory | Where-Object Name -Match '^r[0-9]+$') {
                $candidates += Join-Path $revision.FullName 'openwrt'
            }
        }
        foreach ($candidate in $candidates) {
            $directory = SafeTarget ([IO.Path]::GetRelativePath($project, $candidate))
            if (!$directory) { continue }
            $metadata = Join-Path $directory 'BUILD.json'
            if (!(Test-Path -LiteralPath $metadata -PathType Leaf) -or (Get-Item -LiteralPath $metadata).Length -gt 65536) { continue }
            $identity = Get-Content -LiteralPath $metadata -Raw | ConvertFrom-Json
            if ($identity.commit -notmatch '^[0-9a-f]{40}$' -or [long]$identity.build -lt 1) { continue }
            git -C $project merge-base --is-ancestor $identity.commit HEAD
            if ($LASTEXITCODE -ne 0) { continue }
            $binaries = @(Get-ChildItem -LiteralPath $directory -File | Where-Object Name -Match '^passgo-(aarch64|armv7|x86_64)-unknown-linux-(musl|musleabihf)$')
            if ($binaries.Count -ne 1) { continue }
            VerifyPackage $directory
            $packages += [pscustomobject]@{Path=$directory;Group=$binaries[0].Name;Build=[long]$identity.build}
        }
    } }
    foreach ($group in $packages | Group-Object Group) {
        $newest = ($group.Group | Measure-Object Build -Maximum).Maximum
        foreach ($old in $group.Group | Where-Object Build -LT $newest) {
            foreach ($file in Get-ChildItem -LiteralPath $old.Path -File | Where-Object { $_.Name -eq $old.Group -or $_.Name -match '^passgo-[0-9][0-9A-Za-z.+_-]*\.apk$' }) {
                $relativeTargets += [IO.Path]::GetRelativePath($project, $file.FullName)
            }
        }
    }
}
if (($PruneSupersededArtifacts -or $PruneStagingArtifacts) -and !$BuildOnly) {
    # Preserve the newest verified package of each architecture, independently
    # of whether the current source commit has already produced CI artifacts.
    $ci = SafeTarget 'dist/ci'
    $records = @()
    if ($ci) { foreach ($revision in Get-ChildItem -LiteralPath $ci -Directory -Force) {
        if ($revision.Name -notmatch '^[0-9a-f]{12}$') { continue }
        foreach ($package in Get-ChildItem -LiteralPath $revision.FullName -Directory -Force) {
            $group = PackageGroup $package.Name
            if (!$group -and $package.Name -eq 'vps') {
                foreach ($arch in @('x86_64','aarch64')) { if (Test-Path -LiteralPath (Join-Path $package.FullName "passgo-vps-$arch.tar.gz")) { $group="vps-$arch"; break } }
            }
            if (!$group -and $package.Name -eq 'openwrt' -and @(Get-ChildItem -LiteralPath $package.FullName -File -Filter '*-aarch64_generic.apk').Count -eq 1) { $group='openwrt-aarch64-unknown-linux-musl' }
            if (!$group) { continue }
            $directory = SafeTarget ([IO.Path]::GetRelativePath($project, $package.FullName))
            $metadata = @(Get-ChildItem -LiteralPath $directory -Recurse -File -Filter BUILD.json)
            if (!$metadata.Count) { $metadata = @(Get-ChildItem -LiteralPath $directory -File -Filter release.json) }
            if ($metadata.Count -eq 0) {
                if (@(Get-ChildItem -LiteralPath $directory -Recurse -File -Filter SHA256SUMS).Count) { continue }
                $archive = ArchiveIdentity $directory
                if (!$archive) { continue }
                $identity = $archive.metadata
            } else {
                if ($metadata.Count -ne 1 -or $metadata[0].Length -gt 65536) { continue }
                $identity = Get-Content -LiteralPath $metadata[0].FullName -Raw | ConvertFrom-Json
            }
            if ($identity.commit -notmatch '^[0-9a-f]{40}$' -or !$identity.commit.StartsWith($revision.Name)) { throw 'Replacement build identity mismatch.' }
            $build = if ($identity.PSObject.Properties['build']) { [long]$identity.build } elseif ($identity.tag -match '-r([0-9]+)-') { [long]$Matches[1] } else { 0 }
            if ($build -lt 1) { continue }
            $records += [pscustomobject]@{Path=$directory;Group=$group;Build=$build}
        }
    } }
    $public = if ($PruneSupersededArtifacts) { SafeTarget 'dist/public' }
    foreach ($group in $records | Group-Object Group) {
        $latest = ($group.Group | Sort-Object Build -Descending | Select-Object -First 1)
        VerifyPackage $latest.Path
        foreach ($old in $group.Group | Where-Object { $PruneSupersededArtifacts -and $_.Build -lt $latest.Build }) {
            VerifyPackage $old.Path
            $relativeTargets += [IO.Path]::GetRelativePath($project, $old.Path)
        }
        # Retire only the matching architecture's old public archive and checksum.
        if (!$public -or $group.Name -notin @('vps-aarch64','vps-x86_64')) { continue }
        $name = "passgo-$($group.Name).tar.gz"
        $archive = Join-Path $latest.Path $name
        $checksum = "$archive.sha256"
        if (!(Test-Path -LiteralPath $archive -PathType Leaf) -or !(Test-Path -LiteralPath $checksum -PathType Leaf) -or
            (Get-Item -LiteralPath $checksum).Length -gt 256) { continue }
        $expected = (Get-FileHash -LiteralPath $archive -Algorithm SHA256).Hash
        if ((Get-Content -LiteralPath $checksum -Raw).Trim() -ne "$expected  $name") { continue }
        foreach ($old in Get-ChildItem -LiteralPath $public -Directory) {
            if ($old.Name -notmatch '^vps-v\d+\.\d+\.\d+-r(\d+)-\d{4}-\d{2}-\d{2}-[0-9a-f]{8}$' -or
                [long]$Matches[1] -ge $latest.Build) { continue }
            foreach ($file in @($name,"$name.sha256")) {
                $relative = "dist/public/$($old.Name)/$file"
                $source = SafeTarget $relative
                if ($source -and (Test-Path -LiteralPath $source -PathType Leaf)) { $relativeTargets += $relative }
            }
        }
    }
    $windows = SafeTarget 'dist/windows'
    if ($windows -and (Test-Path -LiteralPath (Join-Path $windows 'BUILD.json'))) {
        if ((Get-Item -LiteralPath (Join-Path $windows 'BUILD.json')).Length -gt 65536) { throw 'Windows build identity exceeds its bound.' }
        $identity = Get-Content -LiteralPath (Join-Path $windows 'BUILD.json') -Raw | ConvertFrom-Json
        $head = (git -C $project rev-parse HEAD).Trim()
        if ($LASTEXITCODE -eq 0 -and $identity.commit -eq $head) {
            VerifyPackage $windows
            $relativeTargets += '.local/target/release/passgo.exe', '.local/target/release/passgo-desktop.exe'
        }
    }
}
if ($PruneStagingArtifacts -and !$BuildOnly) {
    # Deployment copies are disposable only after both architecture replacements
    # verify and their source belongs to the current main history. Reports stay.
    $replacements = @{}
    foreach ($group in @('openwrt-aarch64-unknown-linux-musl', 'vps-x86_64')) {
        $latest = $records | Where-Object Group -eq $group | Sort-Object Build -Descending | Select-Object -First 1
        if (!$latest) { throw "No verified staging replacement for $group" }
        VerifyPackage $latest.Path
        $replacements[$group] = $latest.Build
    }
    $reports = SafeTarget '.local/reports'
    if ($reports) { foreach ($reportDirectory in Get-ChildItem -LiteralPath $reports -Directory -Force) {
        if ($reportDirectory.Name -notmatch '^(r[0-9]+|audit-20261226)$') { continue }
        $relative = [IO.Path]::GetRelativePath($project, (Join-Path $reportDirectory.FullName 'deploy'))
        $directory = SafeTarget $relative
        if (!$directory) { continue }
        $metadata = Join-Path $directory 'BUILD.json'
        if (!(Test-Path -LiteralPath $metadata) -or (Get-Item -LiteralPath $metadata).Length -gt 65536) { continue }
        $identity = Get-Content -LiteralPath $metadata -Raw | ConvertFrom-Json
        if ($identity.PASSGO_COMMIT -notmatch '^[0-9a-f]{40}$' -or $identity.PASSGO_BUILD -notmatch '^[0-9]+$') { continue }
        git -C $project merge-base --is-ancestor $identity.PASSGO_COMMIT HEAD
        if ($LASTEXITCODE -ne 0) { continue }
        if (@($replacements.Values | Where-Object { $_ -lt [long]$identity.PASSGO_BUILD }).Count) { continue }
        $private = @(Get-ChildItem -LiteralPath $directory -Recurse -File -Force | Where-Object {
            $_.Name -like '*.private.*' -or $_.Extension -in @('.log','.db','.sqlite','.sqlite3','.pcap','.pcapng','.toml','.yaml','.yml','.env')
        })
        if ($private.Count) { continue }
        VerifyPackage $directory
        $relativeTargets += $relative
    } }
}
if ($PruneOldArtifacts -or $PruneDownloadedArchives) {
    $verifiedPackages = [Collections.Generic.HashSet[string]]::new([StringComparer]::OrdinalIgnoreCase)
    $head = (git -C $project rev-parse --short=12 HEAD).Trim()
    if ($LASTEXITCODE -ne 0 -or $head -notmatch '^[0-9a-f]{12}$') { throw 'Cannot determine the current commit.' }
    $currentArtifacts = SafeTarget "dist/ci/$head"
    if (!$currentArtifacts) { throw 'Download and verify current-commit artifacts before pruning older builds.' }
    $manifests = @(Get-ChildItem -LiteralPath $currentArtifacts -Recurse -File -Filter SHA256SUMS)
    if (!$manifests.Count) { throw 'Current artifacts have no checksum manifests.' }
    foreach ($manifest in $manifests) {
        $entries = @(Get-Content -LiteralPath $manifest.FullName | Where-Object { $_.Trim() })
        if (!$entries.Count) { throw 'Empty artifact checksum manifest.' }
        foreach ($entry in $entries) {
            if ($entry -notmatch '^([0-9a-fA-F]{64})\s+\*?(.+)$') { throw 'Invalid artifact checksum entry.' }
            $expected, $name = $Matches[1], $Matches[2]
            $file = [IO.Path]::GetFullPath((Join-Path $manifest.DirectoryName $name))
            if (!$file.StartsWith($manifest.DirectoryName + [IO.Path]::DirectorySeparatorChar, [StringComparison]::OrdinalIgnoreCase)) {
                throw 'Artifact checksum path escapes its package.'
            }
            $verified = SafeTarget ([IO.Path]::GetRelativePath($project, $file))
            if (!$verified -or (Get-FileHash -LiteralPath $verified -Algorithm SHA256).Hash -ne $expected) {
                throw 'Current artifact checksum verification failed.'
            }
        }
        $packageName = ([IO.Path]::GetRelativePath($currentArtifacts, $manifest.FullName) -split '[/\\]')[0]
        $group = PackageGroup $packageName
        if ($group) { [void]$verifiedPackages.Add($group) }
    }
}
if ($PruneOldArtifacts) {
    if ($verifiedPackages.Contains('linux-x86_64')) {
        $relativeTargets += 'target/x86_64-unknown-linux-gnu/release/passgo'
    }
    $ci = SafeTarget 'dist/ci'
    foreach ($directory in (Get-ChildItem -LiteralPath $ci -Directory -Force)) {
        if ($directory.Name -match '^[0-9a-f]{12}$' -and $directory.Name -ne $head) {
            if ($verifiedPackages.Contains('linux-x86_64')) {
                # Keep measured results and failure logs; the old duplicate executable is rebuildable.
                $relativeTargets += [IO.Path]::GetRelativePath($project, (Join-Path $directory.FullName 'linux-release-acceptance/target/release/passgo'))
            }
            # Only obsolete packages, never acceptance logs or failed-run evidence.
            foreach ($package in (Get-ChildItem -LiteralPath $directory.FullName -Directory -Force)) {
                $group = PackageGroup $package.Name
                if ($group -and $verifiedPackages.Contains($group)) {
                    $relativeTargets += [IO.Path]::GetRelativePath($project, $package.FullName)
                }
            }
        }
    }
}
if ($PruneDownloadedArchives) {
    Add-Type -AssemblyName System.IO.Compression.FileSystem
    foreach ($archive in (Get-ChildItem -LiteralPath $currentArtifacts -Recurse -File -Filter artifact.zip)) {
        $zip = [IO.Compression.ZipFile]::OpenRead($archive.FullName)
        try {
            $identical = $false
            foreach ($entry in $zip.Entries) {
                if (!$entry.Name) { continue }
                $destination = [IO.Path]::GetFullPath((Join-Path $archive.DirectoryName $entry.FullName))
                if (!$destination.StartsWith($archive.DirectoryName + [IO.Path]::DirectorySeparatorChar, [StringComparison]::OrdinalIgnoreCase) -or $destination -eq $archive.FullName) {
                    throw 'Archive entry escapes its package or refers to itself.'
                }
                $file = SafeTarget ([IO.Path]::GetRelativePath($project, $destination))
                if (!$file -or (Get-Item -LiteralPath $file).Length -ne $entry.Length) { $identical = $false; break }
                $stream = $entry.Open()
                $hasher = [Security.Cryptography.SHA256]::Create()
                try { $hash = [BitConverter]::ToString($hasher.ComputeHash($stream)).Replace('-', '') }
                finally { $stream.Dispose(); $hasher.Dispose() }
                if ((Get-FileHash -LiteralPath $file -Algorithm SHA256).Hash -ne $hash) { $identical = $false; break }
                $identical = $true
            }
            if ($identical) { $relativeTargets += [IO.Path]::GetRelativePath($project, $archive.FullName) }
        } finally { $zip.Dispose() }
    }
}
if (!$KeepTools -and !$BuildOnly) { $relativeTargets += '.local/tools' }
foreach ($directory in @('target/release','target/x86_64-unknown-linux-gnu/release',
                         '.local/target/release','.local/target/x86_64-unknown-linux-gnu/release')) {
    $absolute = SafeTarget $directory
    if ($absolute) {
        $relativeTargets += Get-ChildItem -LiteralPath $absolute -File -Force |
            Where-Object Extension -in @('.d','.rlib','.rmeta','.pdb','.exp','.lib','.a') |
            ForEach-Object { [IO.Path]::GetRelativePath($project,$_.FullName) }
    }
}
$guardFiles = [Collections.Generic.HashSet[string]]::new([StringComparer]::OrdinalIgnoreCase)
$guardParents = [Collections.Generic.HashSet[string]]::new([StringComparer]::OrdinalIgnoreCase)
foreach ($buildRoot in @('target', '.local/target', '.local/pgr-public/target', 'vendor/netstack-smoltcp-0.2.5/target')) {
    $dir = SafeTarget $buildRoot
    if (!$dir) { continue }
    foreach ($file in (Get-ChildItem -LiteralPath $dir -Recurse -Force -File -Filter '.cargo*lock' |
            Where-Object Name -in @('.cargo-lock', '.cargo-build-lock', '.cargo-artifact-lock'))) {
        [void]$guardFiles.Add($file.FullName)
        for ($parent = $file.Directory; $parent.FullName -ne $project; $parent = $parent.Parent) {
            [void]$guardParents.Add($parent.FullName)
        }
    }
}
function PlanTarget([string]$relative) {
    $absolute = SafeTarget $relative
    if (!$absolute -or $guardFiles.Contains($absolute)) { return }
    if ($guardParents.Contains($absolute)) {
        foreach ($child in (Get-ChildItem -LiteralPath $absolute -Force)) {
            PlanTarget ([IO.Path]::GetRelativePath($project, $child.FullName))
        }
        return
    }
    $files = @(Get-ChildItem -LiteralPath $absolute -Recurse -File -Force)
    [pscustomobject]@{Relative=$relative; Path=$absolute; Directory=(Get-Item -LiteralPath $absolute).PSIsContainer; Bytes=[long](($files | Measure-Object Length -Sum).Sum); Files=$files.Count}
}
$plan = [Collections.Generic.List[object]]::new()
foreach ($item in @($relativeTargets | ForEach-Object { PlanTarget $_ }) | Sort-Object { $_.Path.Length }) {
    $covered = @($plan | Where-Object { $_.Path -eq $item.Path -or
        ($_.Directory -and $item.Path.StartsWith($_.Path.TrimEnd('\','/') + [IO.Path]::DirectorySeparatorChar, [StringComparison]::OrdinalIgnoreCase)) })
    if (!$covered.Count) { $plan.Add($item) }
}
$plan | Select-Object Relative,Bytes,Files | Format-Table -AutoSize
$total = [long](($plan | Measure-Object Bytes -Sum).Sum)
Write-Output "Eligible bytes: $total"
if (!$Apply) { return }
$busy = @(Get-CimInstance Win32_Process | Where-Object {
    ($_.ExecutablePath -and $_.ExecutablePath.StartsWith($rootPrefix, [StringComparison]::OrdinalIgnoreCase)) -or
    ($_.Name -match '^(cargo|cargo-zigbuild|rustc|rustdoc)\.exe$' -and $_.CommandLine -and
        $_.CommandLine.Contains($rootPrefix, [StringComparison]::OrdinalIgnoreCase))
})
if ($busy.Count) { throw 'A workspace process is running; finish it before cleanup.' }
# Exclusive opens on the workspace profile locks also cover relative Cargo invocations.
$leases = [Collections.Generic.List[IDisposable]]::new()
try {
    foreach ($file in $guardFiles) {
        try { $leases.Add([IO.File]::Open($file, 'Open', 'ReadWrite', 'None')) }
        catch { throw "Workspace build lock is in use: $file" }
    }
$report = Join-Path $project '.local/reports/cleanup.json'
New-Item -ItemType Directory -Force -Path (Split-Path -Parent $report) | Out-Null
$beforeBytes = [long]((Get-ChildItem -LiteralPath $project -Recurse -File -Force | Measure-Object Length -Sum).Sum)
$removed = @()
$failed = @()
foreach ($item in $plan) {
    for ($attempt = 0; $attempt -lt 3; $attempt++) {
        try {
            $verified = SafeTarget $item.Relative
            if ($verified) {
                if ($item.Relative.Replace('\','/') -in $emptyDatabases -and (Get-Item -LiteralPath $verified).Length -ne 0) {
                    throw 'A formerly empty database now contains data; refusing removal.'
                }
                # Continue across transient directory-removal errors, then verify
                # the whole tree is gone before declaring this target removed.
                Remove-Item -LiteralPath $verified -Recurse -Force -ErrorAction SilentlyContinue
                if (Test-Path -LiteralPath $verified) { throw "Cleanup target still exists: $($item.Relative)" }
            }
            $removed += [pscustomobject]@{path=$item.Relative;bytes=$item.Bytes;files=$item.Files}
            break
        } catch {
            if ($attempt -lt 2) { Start-Sleep -Milliseconds 250 }
            else { $failed += [pscustomobject]@{path=$item.Relative;error=$_.Exception.Message} }
        }
    }
}
$afterBytes = [long]((Get-ChildItem -LiteralPath $project -Recurse -File -Force | Measure-Object Length -Sum).Sum)
[ordered]@{
    schema=1; timestamp=[DateTimeOffset]::Now.ToString('o');
    measurement='logical file bytes, not allocated disk blocks';
    before_bytes=$beforeBytes; after_bytes=$afterBytes;
    removed_bytes=[long](($removed | Measure-Object bytes -Sum).Sum); removed=$removed; failed=$failed
} |
    ConvertTo-Json -Depth 5 | Set-Content -LiteralPath $report -Encoding utf8
New-Item -ItemType Directory -Force -Path (Join-Path $project '.local/tmp') | Out-Null
if ($failed.Count) { throw "Some cleanup paths could not be removed; inspect $report and rerun after they are released." }
Write-Output "Cleanup complete. Evidence: $report"
} finally {
    foreach ($lease in $leases) { $lease.Dispose() }
}
