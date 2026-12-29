# Builds the Windows release files into target\release-files. Runs on a developer machine
# and in the release workflow.
#
#   build.ps1 -Version <x.y.z> [-Channel stable|nightly] [-CommitSha <sha>]
#       [-BuildDate <yyyy-mm-dd>] [-SkipInstaller] [-PackageOnly] [-SumsOnly]
#       [-VerifyOnly] [-DefenderScan] [-SkipSignatureUpdate] [-AllowSignatureUpdateWarning]
#
# -PackageOnly makes the installer and the hashes again for the program that is already
# there, -SumsOnly only writes the hashes, and -VerifyOnly validates the existing binary
# and SHA256SUMS without rebuilding.

param(
    [Parameter(Mandatory = $true)][string]$Version,
    [ValidateSet('stable', 'nightly')][string]$Channel = 'stable',
    [string]$CommitSha = '',
    [string]$BuildDate = '',
    [switch]$SkipInstaller,
    [switch]$PackageOnly,
    [switch]$SumsOnly,
    [switch]$VerifyOnly,
    [switch]$DefenderScan,
    [switch]$SkipSignatureUpdate,
    [switch]$AllowSignatureUpdateWarning
)

$ErrorActionPreference = 'Stop'

function Stop-Build([string]$Message) {
    [Console]::Error.WriteLine("build.ps1: $Message")
    exit 1
}

# Native programs report failures by their exit code. Their progress goes to stderr, which
# Windows PowerShell would otherwise treat as an error.
function Invoke-Native([string]$Program, [string[]]$Arguments) {
    $prev = $ErrorActionPreference
    $ErrorActionPreference = 'Continue'
    try {
        & $Program @Arguments
        if ($LASTEXITCODE -ne 0) { Stop-Build "$Program failed with exit code $LASTEXITCODE" }
    } finally {
        $ErrorActionPreference = $prev
    }
}

function Assert-ReportedVersion([string]$ProgramPath, [string]$ExpectedVersion, [string]$BuildChannel) {
    $reported = (Invoke-Native $ProgramPath @('--version') | Out-String).Trim()
    if ($BuildChannel -eq 'nightly') {
        $pattern = "^zeal $([regex]::Escape($ExpectedVersion)) \(nightly [A-Za-z0-9._-]+ \d{4}-\d{2}-\d{2}\)$"
        if ($reported -notmatch $pattern) {
            Stop-Build "the nightly program reports '$reported' (expected pattern: $pattern)"
        }
    } else {
        if ($reported -cne "zeal $ExpectedVersion") {
            Stop-Build "the program reports '$reported' (expected 'zeal $ExpectedVersion')"
        }
    }
}

function Assert-Checksums([string]$Directory) {
    $sumsPath = Join-Path $Directory 'SHA256SUMS'
    if (-not (Test-Path -LiteralPath $sumsPath -PathType Leaf)) {
        Stop-Build "SHA256SUMS does not exist in $Directory"
    }
    $lines = Get-Content -LiteralPath $sumsPath | Where-Object { $_.Trim().Length -gt 0 }
    if (-not $lines -or $lines.Count -eq 0) {
        Stop-Build 'SHA256SUMS is empty'
    }
    foreach ($line in $lines) {
        if ($line -notmatch '^([0-9a-fA-F]{64})  (.+)$') {
            Stop-Build "invalid SHA256SUMS line: $line"
        }
        $expectedHash = $matches[1].ToLowerInvariant()
        $fileName = $matches[2]
        if ($fileName.Contains('/') -or $fileName.Contains('\') -or $fileName.Contains('..')) {
            Stop-Build "unsafe filename in SHA256SUMS: $fileName"
        }
        $filePath = Join-Path $Directory $fileName
        if (-not (Test-Path -LiteralPath $filePath -PathType Leaf)) {
            Stop-Build "file listed in SHA256SUMS is missing: $filePath"
        }
        $actualHash = (Get-FileHash -Algorithm SHA256 -LiteralPath $filePath).Hash.ToLowerInvariant()
        if ($actualHash -ne $expectedHash) {
            Stop-Build "checksum mismatch for ${fileName}: expected $expectedHash, got $actualHash"
        }
    }
}

$target = 'x86_64-pc-windows-msvc'
$root = (Resolve-Path (Join-Path $PSScriptRoot '..\..')).Path
$targetDir = if ($env:CARGO_TARGET_DIR) { $env:CARGO_TARGET_DIR } else { Join-Path $root 'target' }
$out = Join-Path $root 'target\release-files'
$program = Join-Path $out "zeal-$Version-$target.exe"
$setup = Join-Path $out "zeal-$Version-setup.exe"

Set-Location $root
$metadata = Invoke-Native cargo @('metadata', '--format-version', '1', '--no-deps') |
    Out-String | ConvertFrom-Json
$actual = ($metadata.packages | Where-Object { $_.name -eq 'zeal-cli' }).version
if ($Version -cne $actual) { Stop-Build "the version of the workspace is $actual, not $Version" }

$effectiveCommit = $CommitSha.Trim()
$effectiveDate = $BuildDate.Trim()
if ($Channel -eq 'nightly') {
    if (-not $effectiveCommit) {
        $prevErr = $ErrorActionPreference
        $ErrorActionPreference = 'Continue'
        $gitSha = (& git rev-parse --short=7 HEAD 2>$null | Out-String).Trim()
        if ($LASTEXITCODE -eq 0 -and $gitSha) {
            $effectiveCommit = $gitSha
        } else {
            $effectiveCommit = 'unknown'
        }
        $ErrorActionPreference = $prevErr
    }
    if (-not $effectiveDate) {
        $effectiveDate = (Get-Date).ToUniversalTime().ToString('yyyy-MM-dd')
    }
    if ($effectiveDate -notmatch '^\d{4}-\d{2}-\d{2}$') {
        Stop-Build "invalid -BuildDate '$effectiveDate'; expected yyyy-MM-dd"
    }
}

if ($VerifyOnly) {
    if (-not (Test-Path -LiteralPath $program -PathType Leaf)) {
        Stop-Build "$program does not exist"
    }
    Assert-ReportedVersion -ProgramPath $program -ExpectedVersion $Version -BuildChannel $Channel
    Assert-Checksums -Directory $out
    Write-Output "Verified $program and SHA256SUMS ($Channel)"
    exit 0
}

$savedChannel = $env:ZEAL_BUILD_CHANNEL
$savedCommit = $env:ZEAL_BUILD_COMMIT
$savedDate = $env:ZEAL_BUILD_DATE
$savedRustflags = $env:RUSTFLAGS

try {
    if (-not ($PackageOnly -or $SumsOnly)) {
        if (Test-Path $out) {
            Get-ChildItem $out -File |
                Where-Object {
                    $_.Name -like 'zeal-*.exe' -or
                    $_.Name -like 'release.json*' -or
                    $_.Name -eq 'SHA256SUMS' -or
                    $_.Name -like 'defender-scan-report.*'
                } |
                Remove-Item -Force
        } else {
            New-Item -ItemType Directory -Force $out | Out-Null
        }

        if ($Channel -eq 'nightly') {
            $env:ZEAL_BUILD_CHANNEL = 'nightly'
            $env:ZEAL_BUILD_COMMIT = $effectiveCommit
            $env:ZEAL_BUILD_DATE = $effectiveDate
        } else {
            $env:ZEAL_BUILD_CHANNEL = 'stable'
            Remove-Item Env:\ZEAL_BUILD_COMMIT -ErrorAction SilentlyContinue
            Remove-Item Env:\ZEAL_BUILD_DATE -ErrorAction SilentlyContinue
        }

        # One file without further installs: the C runtime is linked in.
        $env:RUSTFLAGS = "$env:RUSTFLAGS -C target-feature=+crt-static".Trim()
        $cargo = @('build', '--release', '--locked', '-p', 'zeal-cli', '--target', $target)
        if ($env:CARGO_BUILD_JOBS) { $cargo += @('--jobs', $env:CARGO_BUILD_JOBS) }
        Invoke-Native cargo $cargo
        Copy-Item (Join-Path $targetDir "$target\release\zeal.exe") $program -Force
    }
} finally {
    if ($null -eq $savedChannel) { Remove-Item Env:\ZEAL_BUILD_CHANNEL -ErrorAction SilentlyContinue } else { $env:ZEAL_BUILD_CHANNEL = $savedChannel }
    if ($null -eq $savedCommit) { Remove-Item Env:\ZEAL_BUILD_COMMIT -ErrorAction SilentlyContinue } else { $env:ZEAL_BUILD_COMMIT = $savedCommit }
    if ($null -eq $savedDate) { Remove-Item Env:\ZEAL_BUILD_DATE -ErrorAction SilentlyContinue } else { $env:ZEAL_BUILD_DATE = $savedDate }
    if ($null -eq $savedRustflags) { Remove-Item Env:\RUSTFLAGS -ErrorAction SilentlyContinue } else { $env:RUSTFLAGS = $savedRustflags }
}

if (-not (Test-Path -LiteralPath $program -PathType Leaf)) { Stop-Build "$program does not exist" }

if (-not $SumsOnly) {
    Assert-ReportedVersion -ProgramPath $program -ExpectedVersion $Version -BuildChannel $Channel

    if (-not $SkipInstaller) {
        $iscc = (Get-Command iscc -ErrorAction SilentlyContinue).Source
        if (-not $iscc) {
            $iscc = @("${env:ProgramFiles(x86)}", "$env:ProgramFiles", "$env:LOCALAPPDATA\Programs") |
                ForEach-Object { Join-Path $_ 'Inno Setup 6\ISCC.exe' } |
                Where-Object { Test-Path $_ } |
                Select-Object -First 1
        }
        if (-not $iscc) { Stop-Build 'Inno Setup 6 (iscc) was not found; use -SkipInstaller' }
        Invoke-Native $iscc @(
            "/DAppVersion=$Version",
            "/DSourceExe=$program",
            "/O$out",
            (Join-Path $PSScriptRoot 'zeal.iss'))
    }
}

# The format of sha256sum: hash, two spaces, name, one line each.
$utf8NoBom = New-Object System.Text.UTF8Encoding($false)
$lines = @($program, $setup) | Where-Object { Test-Path -LiteralPath $_ -PathType Leaf } | ForEach-Object {
    $hash = (Get-FileHash -Algorithm SHA256 -LiteralPath $_).Hash.ToLowerInvariant()
    "$hash  $(Split-Path -Leaf $_)`n"
}
[IO.File]::WriteAllText((Join-Path $out 'SHA256SUMS'), ($lines -join ''), $utf8NoBom)

if ($DefenderScan) {
    $scanFiles = @($program, $setup) | Where-Object { Test-Path -LiteralPath $_ -PathType Leaf }
    $scanArgs = @{
        Files = $scanFiles
        ReportDir = $out
        CommitSha = $effectiveCommit
        Version = $Version
        Channel = $Channel
    }
    if ($SkipSignatureUpdate) { $scanArgs['SkipSignatureUpdate'] = $true }
    if ($AllowSignatureUpdateWarning) { $scanArgs['AllowSignatureUpdateWarning'] = $true }
    & (Join-Path $PSScriptRoot 'defender-scan.ps1') @scanArgs
    if ($LASTEXITCODE -ne 0) { Stop-Build 'Microsoft Defender scan failed' }
}

Get-ChildItem $out -File | ForEach-Object { Write-Output "$($_.Name)  $($_.Length) bytes" }
