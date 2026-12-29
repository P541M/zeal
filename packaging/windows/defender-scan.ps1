# Scans one or more Windows executables with Microsoft Defender (MpCmdRun.exe)
# and writes structured JSON + human-readable evidence reports.
#
#   defender-scan.ps1 -Files <path1>,<path2> [-ReportDir <dir>]
#       [-CommitSha <sha>] [-Version <x.y.z>] [-Channel stable|nightly]
#       [-SkipSignatureUpdate] [-AllowSignatureUpdateWarning]
#
# Fails closed (exit 1) if MpCmdRun.exe is missing, any file is missing, or
# any scan returns a non-zero exit code (error or threat detected).

param(
    [Parameter(Mandatory = $true)][string[]]$Files,
    [string]$ReportDir = '',
    [string]$CommitSha = '',
    [string]$Version = '',
    [ValidateSet('stable', 'nightly')][string]$Channel = 'stable',
    [switch]$SkipSignatureUpdate,
    [switch]$AllowSignatureUpdateWarning
)

$ErrorActionPreference = 'Stop'

function Stop-Scan([string]$Message) {
    [Console]::Error.WriteLine("defender-scan.ps1: $Message")
    exit 1
}

function Emit-Warning([string]$Message) {
    if ($env:GITHUB_ACTIONS -eq 'true') {
        Write-Output "::warning::$Message"
    } else {
        Write-Warning $Message
    }
}

function Find-MpCmdRun {
    $candidates = @()
    if ($env:ProgramFiles) {
        $candidates += (Join-Path $env:ProgramFiles 'Windows Defender\MpCmdRun.exe')
    }
    if ($env:ProgramData) {
        $platformRoot = Join-Path $env:ProgramData 'Microsoft\Windows Defender\Platform'
        if (Test-Path $platformRoot) {
            $latest = Get-ChildItem -Path $platformRoot -Directory -ErrorAction SilentlyContinue |
                ForEach-Object {
                    $parsed = $null
                    $verText = $_.Name -replace '-.*$', ''
                    if ([version]::TryParse($verText, [ref]$parsed)) {
                        [pscustomobject]@{ Version = $parsed; Path = (Join-Path $_.FullName 'MpCmdRun.exe') }
                    }
                } |
                Where-Object { $_ -and (Test-Path -LiteralPath $_.Path -PathType Leaf) } |
                Sort-Object Version -Descending |
                Select-Object -First 1 -ExpandProperty Path
            if ($latest) {
                $candidates += $latest
            }
        }
    }
    foreach ($candidate in $candidates) {
        if ($candidate -and (Test-Path -LiteralPath $candidate -PathType Leaf)) {
            return $candidate
        }
    }
    return $null
}

function Invoke-Defender([string]$ExePath, [string[]]$Arguments) {
    $prev = $ErrorActionPreference
    $ErrorActionPreference = 'Continue'
    try {
        $output = & $ExePath @Arguments 2>&1 | ForEach-Object { $_.ToString() }
        $exitCode = $LASTEXITCODE
    } finally {
        $ErrorActionPreference = $prev
    }
    return [pscustomobject]@{
        ExitCode = $exitCode
        Output = (($output -join "`n").Trim())
    }
}

if (-not $Files -or $Files.Count -eq 0) {
    Stop-Scan 'At least one file path must be provided via -Files.'
}

$resolvedFiles = @()
foreach ($file in $Files) {
    if (-not (Test-Path -LiteralPath $file -PathType Leaf)) {
        Stop-Scan "File does not exist or is not a regular file: $file"
    }
    $resolvedFiles += (Resolve-Path -LiteralPath $file).Path
}

if (-not $ReportDir) {
    $ReportDir = Split-Path -Parent $resolvedFiles[0]
}
if (-not (Test-Path -LiteralPath $ReportDir -PathType Container)) {
    New-Item -ItemType Directory -Force -Path $ReportDir | Out-Null
}
$ReportDir = (Resolve-Path -LiteralPath $ReportDir).Path

$mpCmdRun = Find-MpCmdRun
if (-not $mpCmdRun) {
    Stop-Scan 'Microsoft Defender MpCmdRun.exe was not found on this machine.'
}

$signatureUpdateStatus = 'skipped'
$signatureUpdateExitCode = $null
$signatureUpdateOutput = ''

if (-not $SkipSignatureUpdate) {
    $updateRes = Invoke-Defender -ExePath $mpCmdRun -Arguments @('-SignatureUpdate')
    $signatureUpdateExitCode = $updateRes.ExitCode
    $signatureUpdateOutput = $updateRes.Output
    if ($updateRes.ExitCode -eq 0) {
        $signatureUpdateStatus = 'updated'
    } elseif ($AllowSignatureUpdateWarning) {
        $signatureUpdateStatus = "warning_exit_$($updateRes.ExitCode)"
        Emit-Warning "Defender signature update exited with code $($updateRes.ExitCode); continuing with installed definitions and recording exact version."
    } else {
        Stop-Scan "Defender signature update failed with exit code $($updateRes.ExitCode): $($updateRes.Output)"
    }
}

$engineVersion = 'unavailable'
$signatureVersion = 'unavailable'
$signatureLastUpdated = 'unavailable'
$amServiceEnabled = 'unavailable'

try {
    $status = Get-MpComputerStatus -ErrorAction Stop
    if ($null -ne $status.AMEngineVersion) { $engineVersion = [string]$status.AMEngineVersion }
    if ($null -ne $status.AntivirusSignatureVersion) { $signatureVersion = [string]$status.AntivirusSignatureVersion }
    if ($null -ne $status.AntivirusSignatureLastUpdated) {
        $signatureLastUpdated = $status.AntivirusSignatureLastUpdated.ToUniversalTime().ToString('yyyy-MM-ddTHH:mm:ssZ')
    }
    if ($null -ne $status.AMServiceEnabled) { $amServiceEnabled = [string]$status.AMServiceEnabled }
} catch {
    Emit-Warning "Get-MpComputerStatus was unavailable: $($_.Exception.Message)"
}

$scanResults = @()
$allPassed = $true
$reportTimeUtc = (Get-Date).ToUniversalTime().ToString('yyyy-MM-ddTHH:mm:ssZ')

foreach ($fullPath in $resolvedFiles) {
    $leaf = Split-Path -Leaf $fullPath
    $hash = (Get-FileHash -Algorithm SHA256 -LiteralPath $fullPath).Hash.ToLowerInvariant()
    $sizeBytes = (Get-Item -LiteralPath $fullPath).Length
    $startedUtc = (Get-Date).ToUniversalTime().ToString('yyyy-MM-ddTHH:mm:ssZ')
    $res = Invoke-Defender -ExePath $mpCmdRun -Arguments @('-Scan', '-ScanType', '3', '-File', $fullPath, '-DisableRemediation')
    $finishedUtc = (Get-Date).ToUniversalTime().ToString('yyyy-MM-ddTHH:mm:ssZ')
    $passed = ($res.ExitCode -eq 0)
    if (-not $passed) {
        $allPassed = $false
    }

    $scanResults += [ordered]@{
        file = $leaf
        sha256 = $hash
        size_bytes = $sizeBytes
        started_at_utc = $startedUtc
        finished_at_utc = $finishedUtc
        exit_code = $res.ExitCode
        passed = $passed
        output = $res.Output
    }
}

$report = [ordered]@{
    schema = 1
    channel = $Channel
    version = $Version
    commit_sha = $CommitSha
    scanned_at_utc = $reportTimeUtc
    mp_cmd_run = $mpCmdRun
    am_service_enabled = $amServiceEnabled
    engine_version = $engineVersion
    signature_version = $signatureVersion
    signature_last_updated_utc = $signatureLastUpdated
    signature_update_status = $signatureUpdateStatus
    signature_update_exit_code = $signatureUpdateExitCode
    signature_update_output = $signatureUpdateOutput
    all_passed = $allPassed
    files = $scanResults
}

$jsonPath = Join-Path $ReportDir 'defender-scan-report.json'
$txtPath = Join-Path $ReportDir 'defender-scan-report.txt'
$utf8NoBom = New-Object System.Text.UTF8Encoding($false)

$json = $report | ConvertTo-Json -Depth 6
[IO.File]::WriteAllText($jsonPath, "$json`n", $utf8NoBom)

$lines = @(
    'Microsoft Defender Scan Report'
    "Channel: $Channel"
    "Version: $Version"
    "Commit: $CommitSha"
    "Scanned at (UTC): $reportTimeUtc"
    "MpCmdRun: $mpCmdRun"
    "AM service enabled: $amServiceEnabled"
    "Engine version: $engineVersion"
    "Signature version: $signatureVersion"
    "Signature last updated (UTC): $signatureLastUpdated"
    "Signature update status: $signatureUpdateStatus"
    "All passed: $allPassed"
    ''
)

foreach ($entry in $scanResults) {
    $lines += "File: $($entry.file)"
    $lines += "  Size (bytes): $($entry.size_bytes)"
    $lines += "  SHA-256: $($entry.sha256)"
    $lines += "  Exit code: $($entry.exit_code)"
    $lines += "  Passed: $($entry.passed)"
    $lines += "  Started (UTC): $($entry.started_at_utc)"
    $lines += "  Finished (UTC): $($entry.finished_at_utc)"
    if ($entry.output) {
        $lines += "  Output:"
        foreach ($outLine in ($entry.output -split "`n")) {
            $lines += "    $outLine"
        }
    }
    $lines += ''
}

[IO.File]::WriteAllText($txtPath, (($lines -join "`n") + "`n"), $utf8NoBom)

Write-Output "Defender report written to $jsonPath and $txtPath"
if (-not $allPassed) {
    Stop-Scan "One or more Microsoft Defender scans failed. See $txtPath for details."
}
