# N3e: One-command cross-platform release preparation, isolated candidate mirror build,
# and confirmation-gated upload orchestrator.
#
# By default this script ONLY prepares an isolated candidate mirror locally and STOPS before
# touching -SourceMirror or any server. Pass -Upload -Server <path> to upload after review.
# Production server paths are NEVER used as defaults.
param(
    [ValidateSet('windows-x64', 'linux-x64', 'macos-arm64')]
    [string[]]$Platforms = @('windows-x64', 'linux-x64', 'macos-arm64'),
    [string]$SourceMirror = '',
    [string]$WorkDir = '',
    [string]$Branch = '',
    [string]$ExpectedSha = '',
    [long]$RunId = 0,
    [hashtable]$LocalPackages = @{},
    [switch]$SkipGameRuntime,
    [switch]$AllowDirty,
    [switch]$Upload,
    [string]$Server = '',
    [string]$UpdaterSource = '',
    [string]$UpdaterServer = '',
    [switch]$ConfirmUpload,
    [switch]$CancelAfterPrepare
)
$ErrorActionPreference = 'Stop'
Set-StrictMode -Version Latest

$project = Split-Path -Parent $PSScriptRoot
$client = Split-Path -Parent $project
$repo = Split-Path -Parent $client
$ship = Join-Path $project 'target\ship'

function Sha256([string]$Path) {
    (Get-FileHash -LiteralPath $Path -Algorithm SHA256).Hash.ToLower()
}

function Sha1([string]$Path) {
    (Get-FileHash -LiteralPath $Path -Algorithm SHA1).Hash.ToLower()
}

function Get-LauncherVersion([string]$CargoToml) {
    $text = Get-Content -LiteralPath $CargoToml -Raw
    if ($text -match '(?m)^version\s*=\s*"([0-9]+(?:\.[0-9]+)*)"') {
        return $Matches[1]
    }
    throw "Could not read [package] version from $CargoToml"
}

function Copy-DirectoryContent([string]$From, [string]$To) {
    New-Item -ItemType Directory -Force -Path $To | Out-Null
    if (-not $From -or -not (Test-Path -LiteralPath $From -PathType Container)) { return }
    $resolvedFrom = (Resolve-Path -LiteralPath $From).Path
    foreach ($item in @(Get-ChildItem -LiteralPath $resolvedFrom -Recurse -File)) {
        $rel = [System.IO.Path]::GetRelativePath($resolvedFrom, $item.FullName)
        $dst = Join-Path $To $rel
        New-Item -ItemType Directory -Force -Path (Split-Path -Parent $dst) | Out-Null
        Copy-Item -LiteralPath $item.FullName -Destination $dst -Force
    }
}

function Invoke-RdiRelease([string[]]$ReleaseArgs) {
    Push-Location $project
    try {
        & cargo run --release --locked -p rdi-release --target-dir $ship -- @ReleaseArgs
        if ($LASTEXITCODE -ne 0) { throw "rdi-release $($ReleaseArgs[0]) failed with exit code $LASTEXITCODE" }
    } finally {
        Pop-Location
    }
}

function Resolve-GhTool() {
    $native = Get-Command gh -ErrorAction SilentlyContinue
    if ($native) { return @{ Mode = 'native'; Path = $native.Source } }
    $wsl = Get-Command wsl.exe -ErrorAction SilentlyContinue
    if ($wsl) {
        $null = & wsl.exe -- command -v gh 2>$null
        if ($LASTEXITCODE -eq 0) { return @{ Mode = 'wsl'; Path = $wsl.Source } }
    }
    throw 'GitHub CLI (gh) not found on Windows PATH or in WSL. Install gh or run `gh auth login`.'
}

function ConvertTo-WslPath([string]$WinPath) {
    $full = [System.IO.Path]::GetFullPath($WinPath)
    if ($full -match '^([A-Za-z]):\\(.*)$') {
        $drive = $Matches[1].ToLower()
        $rest = $Matches[2].Replace('\', '/')
        return "/mnt/$drive/$rest"
    }
    throw "Cannot convert path to WSL path: $WinPath"
}

function Invoke-Gh([hashtable]$GhTool, [string[]]$GhArgs) {
    if ($GhTool.Mode -eq 'native') {
        & $GhTool.Path @GhArgs
    } else {
        & $GhTool.Path -- gh @GhArgs
    }
    if ($LASTEXITCODE -ne 0) { throw "gh $($GhArgs -join ' ') failed with exit code $LASTEXITCODE" }
}

function Get-GitHubRepoSlug([string]$RepoDir) {
    Push-Location $RepoDir
    try {
        $url = (& git remote get-url origin).Trim()
        if ($url -match 'github\.com[:/]([^/]+/[^/.]+?)(?:\.git)?$') {
            return $Matches[1]
        }
        return ''
    } finally {
        Pop-Location
    }
}

$Platforms = @($Platforms | Select-Object -Unique)
if ($UpdaterServer -and ('windows-x64' -notin $Platforms)) {
    throw '-UpdaterServer is only allowed when windows-x64 is included in -Platforms'
}
if ($Upload -and -not $Server) {
    throw '-Upload requires explicit -Server <destination path> (no default production path)'
}

$version = Get-LauncherVersion (Join-Path $project 'Cargo.toml')
Push-Location $repo
try {
    if (-not $ExpectedSha) {
        $ExpectedSha = (& git rev-parse HEAD).Trim()
        if ($LASTEXITCODE -ne 0 -or -not $ExpectedSha) { throw 'git rev-parse HEAD failed' }
    }
    if (-not $Branch) {
        $Branch = (& git rev-parse --abbrev-ref HEAD).Trim()
    }
    if (-not $AllowDirty) {
        $dirty = @(& git status --porcelain -- client/launcher server/master .github)
        if ($dirty.Count -gt 0) {
            throw "Working tree has uncommitted launcher/master/workflow changes; commit first or pass -AllowDirty:`n$($dirty -join "`n")"
        }
    }
} finally {
    Pop-Location
}

if (-not $WorkDir) {
    $stamp = Get-Date -Format 'yyyyMMdd-HHmmss'
    $WorkDir = Join-Path $project "target\release-stage\$stamp"
}
New-Item -ItemType Directory -Force -Path $WorkDir | Out-Null
$WorkDir = (Resolve-Path $WorkDir).Path
$candidateMirror = Join-Path $WorkDir 'candidate-mirror'
$candidateUpdaters = Join-Path $WorkDir 'candidate-updaters'
$pkgsDir = Join-Path $WorkDir 'pkgs'
New-Item -ItemType Directory -Force -Path $pkgsDir | Out-Null

Write-Host "=== RDI Launcher Release Prepare ==="
Write-Host "Version     : $version"
Write-Host "Git Commit  : $ExpectedSha ($Branch)"
Write-Host "Platforms   : $($Platforms -join ', ')"
Write-Host "SourceMirror: $(if ($SourceMirror) { $SourceMirror } else { '<empty>' })"
Write-Host "WorkDir     : $WorkDir"
Write-Host "TargetServer: $(if ($Server) { $Server } else { '<local prepare only>' })"

# Copy mirror history into isolated candidate directory so cancel/retry never pollutes SourceMirror.
Copy-DirectoryContent -From $SourceMirror -To $candidateMirror
if ($UpdaterSource) {
    Copy-DirectoryContent -From $UpdaterSource -To $candidateUpdaters
}

# Build or download per-platform packages. Failure of one platform never blocks the others.
$readyPackages = [ordered]@{}
$failures = [ordered]@{}

$unixNeeded = @($Platforms | Where-Object { $_ -ne 'windows-x64' -and -not $LocalPackages.ContainsKey($_) })
$resolvedRunId = $RunId
$ghTool = $null
$repoSlug = Get-GitHubRepoSlug $repo
$repoArgs = if ($repoSlug) { @('-R', $repoSlug) } else { @() }

if ($unixNeeded.Count -gt 0) {
    try {
        $ghTool = Resolve-GhTool
        Push-Location $repo
        try {
            $remoteLine = (& git ls-remote origin "refs/heads/$Branch").Trim()
            if (-not $remoteLine) { throw "Remote branch origin/$Branch not found" }
            $remoteSha = ($remoteLine -split '\s+')[0]
            if ($remoteSha -ne $ExpectedSha) {
                throw "Remote origin/$Branch is at $remoteSha, expected local commit $ExpectedSha. Push first so GitHub builds the exact commit."
            }
        } finally {
            Pop-Location
        }

        if ($resolvedRunId -eq 0) {
            $pick = if ($unixNeeded.Count -eq 1) { $unixNeeded[0] } else { 'all' }
            $dispatchTime = (Get-Date).ToUniversalTime().AddSeconds(-5)
            Write-Host "== Dispatching launcher-release.yml (branch=$Branch, platforms=$pick, sha=$ExpectedSha)"
            Invoke-Gh $ghTool (@('workflow', 'run', 'launcher-release.yml', '--ref', $Branch, '-f', "platforms=$pick") + $repoArgs)

            $deadline = (Get-Date).AddMinutes(3)
            while ((Get-Date) -lt $deadline) {
                Start-Sleep -Seconds 5
                try {
                    $runsJson = Invoke-Gh $ghTool (@('run', 'list', '--workflow', 'launcher-release.yml', '--branch', $Branch, '--event', 'workflow_dispatch', '--limit', '10', '--json', 'databaseId,headSha,createdAt,status') + $repoArgs)
                } catch { continue }
                $runs = ($runsJson -join "`n") | ConvertFrom-Json
                $match = $runs | Where-Object {
                    $_.headSha -eq $ExpectedSha -and ([DateTime]::Parse($_.createdAt).ToUniversalTime() -ge $dispatchTime)
                } | Select-Object -First 1
                if ($match) {
                    $resolvedRunId = [long]$match.databaseId
                    break
                }
            }
            if ($resolvedRunId -eq 0) {
                throw "Could not locate dispatched launcher-release.yml run for commit $ExpectedSha"
            }
            Write-Host "Located workflow run: $resolvedRunId"
        }

        # Confirm the run's headSha matches ExpectedSha before waiting/downloading.
        $runMetaRaw = Invoke-Gh $ghTool (@('run', 'view', "$resolvedRunId", '--json', 'databaseId,headSha,status,conclusion,url') + $repoArgs)
        $runMeta = ($runMetaRaw -join "`n") | ConvertFrom-Json
        if ($runMeta.headSha -ne $ExpectedSha) {
            throw "Workflow run $resolvedRunId headSha ($($runMeta.headSha)) does not match expected commit $ExpectedSha"
        }
        if ($runMeta.status -ne 'completed') {
            Write-Host "== Waiting for workflow run $resolvedRunId ($($runMeta.url))"
            try {
                Invoke-Gh $ghTool (@('run', 'watch', "$resolvedRunId", '--exit-status') + $repoArgs)
            } catch {
                Write-Warning "Workflow run $resolvedRunId had failing jobs; inspecting per-platform artifacts independently."
            }
        } else {
            Write-Host "== Reusing completed workflow run $resolvedRunId ($($runMeta.url), conclusion=$($runMeta.conclusion))"
        }
    } catch {
        foreach ($p in $unixNeeded) {
            $failures[$p] = "GitHub workflow failed: $($_.Exception.Message)"
        }
    }
}

foreach ($platform in $Platforms) {
    if ($failures.Contains($platform)) { continue }
    try {
        if ($LocalPackages.ContainsKey($platform)) {
            $pkgPath = (Resolve-Path $LocalPackages[$platform]).Path
            Write-Host "== Verifying local package for ${platform}: $pkgPath"
            Invoke-RdiRelease @('verify', '--platform', $platform, '--package', $pkgPath)
            $readyPackages[$platform] = $pkgPath
            continue
        }

        if ($platform -eq 'windows-x64') {
            $winOut = Join-Path $pkgsDir 'windows-x64'
            $packArgs = @{ Out = $winOut }
            if ($SkipGameRuntime) { $packArgs['SkipGameRuntime'] = $true }
            Write-Host "== Building local Windows package"
            & (Join-Path $PSScriptRoot 'release-pack.ps1') @packArgs
            if ($LASTEXITCODE -ne 0) { throw "release-pack.ps1 failed with exit code $LASTEXITCODE" }
            $pkgPath = Join-Path $winOut 'client.tar.zst'
            Invoke-RdiRelease @('verify', '--platform', 'windows-x64', '--package', $pkgPath)
            $readyPackages['windows-x64'] = $pkgPath
            continue
        }

        # Download and verify Unix artifact for this exact run ID, commit, platform and version.
        $artDir = Join-Path $pkgsDir $platform
        if (Test-Path -LiteralPath $artDir) { Remove-Item -Recurse -Force $artDir }
        New-Item -ItemType Directory -Force -Path $artDir | Out-Null
        $artName = "rdi-$platform-$ExpectedSha"
        Write-Host "== Downloading artifact $artName from run $resolvedRunId"
        $dlDir = if ($ghTool.Mode -eq 'wsl') { ConvertTo-WslPath $artDir } else { $artDir }
        Invoke-Gh $ghTool (@('run', 'download', "$resolvedRunId", '--name', $artName, '--dir', $dlDir) + $repoArgs)

        $metaPath = Join-Path $artDir 'package-meta.json'
        if (-not (Test-Path -LiteralPath $metaPath -PathType Leaf)) { throw "Artifact $artName missing package-meta.json" }
        $meta = Get-Content -LiteralPath $metaPath -Raw | ConvertFrom-Json
        if ($meta.platform -ne $platform) { throw "Artifact platform mismatch: $($meta.platform) != $platform" }
        if ($meta.version -ne $version) { throw "Artifact version mismatch: $($meta.version) != $version" }
        if ($meta.gitSha -ne $ExpectedSha) { throw "Artifact gitSha mismatch: $($meta.gitSha) != $ExpectedSha" }

        foreach ($pair in @(
            @($meta.standardPackage, $meta.standardSha256),
            @($meta.portableArchive, $meta.portableSha256)
        )) {
            $file = Join-Path $artDir $pair[0]
            $shaFile = Join-Path $artDir "$($pair[0]).sha256"
            if (-not (Test-Path -LiteralPath $file -PathType Leaf)) { throw "Missing artifact file $($pair[0])" }
            if (-not (Test-Path -LiteralPath $shaFile -PathType Leaf)) { throw "Missing checksum file $($pair[0]).sha256" }
            $actual = Sha256 $file
            $recorded = ((Get-Content -LiteralPath $shaFile -Raw).Trim() -split '\s+')[0].ToLower()
            if ($actual -ne $pair[1].ToLower() -or $actual -ne $recorded) {
                throw "SHA-256 mismatch for $($pair[0]): actual=$actual meta=$($pair[1]) shaFile=$recorded"
            }
        }

        $pkgPath = Join-Path $artDir $meta.standardPackage
        Invoke-RdiRelease @('verify', '--platform', $platform, '--package', $pkgPath)
        $readyPackages[$platform] = $pkgPath
    } catch {
        $failures[$platform] = $_.Exception.Message
        Write-Warning "Platform $platform failed: $($_.Exception.Message)"
    }
}

# Publish ready packages into the isolated candidate mirror and collect diff metrics.
$summary = @()
foreach ($platform in $readyPackages.Keys) {
    $pkgPath = $readyPackages[$platform]
    $oldLatestFile = Join-Path $candidateMirror "$platform\latest.txt"
    $oldVersion = if (Test-Path -LiteralPath $oldLatestFile -PathType Leaf) {
        (Get-Content -LiteralPath $oldLatestFile -Raw).Trim()
    } else {
        '<none>'
    }
    $oldManifest = if ($oldVersion -ne '<none>') {
        Get-Content -LiteralPath (Join-Path $candidateMirror "$platform\$oldVersion.json") -Raw | ConvertFrom-Json
    } else {
        $null
    }

    $pubArgs = @('publish', '--package', $pkgPath, '--mirror', $candidateMirror)
    if ($platform -eq 'windows-x64' -and $UpdaterServer) {
        $pubArgs += @('--updater', $candidateUpdaters)
    }
    try {
        Invoke-RdiRelease $pubArgs
    } catch {
        $failures[$platform] = "Publish into candidate mirror failed: $($_.Exception.Message)"
        continue
    }

    $newVersion = (Get-Content -LiteralPath $oldLatestFile -Raw).Trim()
    $newManifest = Get-Content -LiteralPath (Join-Path $candidateMirror "$platform\$newVersion.json") -Raw | ConvertFrom-Json
    $wholeBytes = 0L
    $deltaBytes = 0L
    $patchHits = 0
    $oldBySlot = @{}
    if ($oldManifest) {
        foreach ($of in @($oldManifest.files)) { $oldBySlot[$of.slot] = $of.sha1 }
    }
    foreach ($nf in @($newManifest.files)) {
        $wholeBytes += [long]$nf.zstSize
        if ($oldBySlot.ContainsKey($nf.slot)) {
            $oldSha = $oldBySlot[$nf.slot]
            if ($oldSha -eq $nf.sha1) {
                continue
            }
            $hit = @($nf.patches) | Where-Object { $_.from -eq $oldSha } | Select-Object -First 1
            if ($hit) {
                $deltaBytes += [long]$hit.size
                $patchHits++
            } else {
                $deltaBytes += [long]$nf.zstSize
            }
        } else {
            $deltaBytes += [long]$nf.zstSize
        }
    }

    $archiveRoot = Join-Path (Split-Path -Parent $candidateMirror) "launcher-archive\$newVersion"
    $archivedCount = if (Test-Path -LiteralPath $archiveRoot -PathType Container) {
        @(Get-ChildItem -LiteralPath $archiveRoot -Recurse -File).Count
    } else {
        0
    }

    $summary += [pscustomobject]@{
        Platform      = $platform
        Transition    = "$oldVersion -> $newVersion"
        Files         = @($newManifest.files).Count
        WholeBytes    = $wholeBytes
        DeltaBytes    = $deltaBytes
        PatchHits     = $patchHits
        ArchivedFiles = $archivedCount
        PackageSha256 = (Sha256 $pkgPath)
        Status        = 'READY'
    }
}

foreach ($platform in $failures.Keys) {
    $summary += [pscustomobject]@{
        Platform      = $platform
        Transition    = '-'
        Files         = 0
        WholeBytes    = 0
        DeltaBytes    = 0
        PatchHits     = 0
        ArchivedFiles = 0
        PackageSha256 = ''
        Status        = "FAILED: $($failures[$platform])"
    }
}

Write-Host ""
Write-Host "=== Preparation Summary ==="
$summary | Format-Table -AutoSize | Out-String | Write-Host

$report = [ordered]@{
    version         = $version
    gitSha          = $ExpectedSha
    branch          = $Branch
    workflowRunId   = $resolvedRunId
    candidateMirror = $candidateMirror
    sourceMirror    = $SourceMirror
    targetServer    = $Server
    platforms       = $summary
    uploaded        = $false
}
$reportPath = Join-Path $WorkDir 'prepare-report.json'
$report | ConvertTo-Json -Depth 6 | Set-Content -LiteralPath $reportPath -Encoding utf8
Write-Host "Report saved to: $reportPath"

if ($CancelAfterPrepare -or -not $Upload) {
    Write-Host "== Stopped before upload (local candidate only; SourceMirror and Server untouched)."
    if ($failures.Count -gt 0) { exit 1 }
    exit 0
}

if ($failures.Count -gt 0) {
    throw "Refusing to upload while some selected platforms failed ($($failures.Keys -join ', ')). Retry failed platforms or narrow -Platforms."
}

$readyPlatformNames = @($summary | Where-Object { $_.Status -eq 'READY' } | ForEach-Object { $_.Platform })
if ($readyPlatformNames.Count -eq 0) {
    throw 'No ready platforms to upload.'
}

$isProdTarget = ($Server -match '(?i)\\\\rdi6\\') -or ($UpdaterServer -match '(?i)\\\\rdi6\\')
if ($isProdTarget -or -not $ConfirmUpload) {
    Write-Host ""
    Write-Host "CONFIRMATION REQUIRED:"
    Write-Host "  Target Server : $Server"
    Write-Host "  Platforms     : $($readyPlatformNames -join ', ')"
    if ($UpdaterServer) { Write-Host "  Updater Server: $UpdaterServer (Windows only)" }
    Write-Host "  Verify master already supports the target platform manifests before continuing."
    $answer = Read-Host 'Type YES to upload'
    if ($answer -cne 'YES') {
        Write-Host 'Upload cancelled by operator; SourceMirror and Server untouched.'
        exit 0
    }
}

Write-Host "== Syncing candidate mirror to $Server (platforms: $($readyPlatformNames -join ','))"
& (Join-Path $PSScriptRoot 'release-sync-launcher.ps1') `
    -Mirror $candidateMirror `
    -Server $Server `
    -Platforms $readyPlatformNames
if ($LASTEXITCODE -ne 0) { throw "release-sync-launcher.ps1 failed with exit code $LASTEXITCODE" }

# Read-back verification of selected platforms' pointers, manifests, and representative blobs/patches.
Write-Host "== Read-back verification on $Server"
foreach ($platform in $readyPlatformNames) {
    $srvLatest = (Get-Content -LiteralPath (Join-Path $Server "$platform\latest.txt") -Raw).Trim()
    $candLatest = (Get-Content -LiteralPath (Join-Path $candidateMirror "$platform\latest.txt") -Raw).Trim()
    if ($srvLatest -ne $candLatest) { throw "Read-back latest.txt mismatch for ${platform}: $srvLatest != $candLatest" }
    $srvManifestPath = Join-Path $Server "$platform\$srvLatest.json"
    $candManifestPath = Join-Path $candidateMirror "$platform\$candLatest.json"
    if ((Sha1 $srvManifestPath) -ne (Sha1 $candManifestPath)) { throw "Read-back manifest mismatch for $platform/$srvLatest.json" }
    $mf = Get-Content -LiteralPath $srvManifestPath -Raw | ConvertFrom-Json
    $entry = @($mf.files) | Where-Object { $_.slot -eq 'launcher' } | Select-Object -First 1
    if (-not $entry) { throw "Read-back manifest $platform/$srvLatest.json missing launcher slot" }
    $blob = Join-Path $Server "blobs\$($entry.sha1).zst"
    if (-not (Test-Path -LiteralPath $blob -PathType Leaf)) { throw "Read-back missing launcher blob $blob" }
    foreach ($patch in @($entry.patches) | Select-Object -First 1) {
        $pFile = Join-Path $Server "patches\$($patch.from)-$($entry.sha1).zst"
        if (-not (Test-Path -LiteralPath $pFile -PathType Leaf)) { throw "Read-back missing launcher patch $pFile" }
    }
    Write-Host "  verified $platform -> $srvLatest (launcher $($entry.sha1.Substring(0,12)))"
}

if ($SourceMirror) {
    Write-Host "== Updating local SourceMirror history at $SourceMirror"
    Copy-DirectoryContent -From $candidateMirror -To $SourceMirror
}

if ($UpdaterServer -and ('windows-x64' -in $readyPlatformNames)) {
    Write-Host "== Syncing Windows /update/updater to $UpdaterServer"
    & (Join-Path $PSScriptRoot 'release-sync-updater.ps1') -Mirror $candidateUpdaters -Server $UpdaterServer
    if ($LASTEXITCODE -ne 0) { throw "release-sync-updater.ps1 failed with exit code $LASTEXITCODE" }
    if ($UpdaterSource) {
        Copy-DirectoryContent -From $candidateUpdaters -To $UpdaterSource
    }
}

$report.uploaded = $true
$report | ConvertTo-Json -Depth 6 | Set-Content -LiteralPath $reportPath -Encoding utf8
Write-Host "=== UPLOAD AND VERIFICATION COMPLETE ==="
