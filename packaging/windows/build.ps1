# Builds the Windows release files into target\release-files. Runs on a developer machine
# and in the release workflow.
#
#   build.ps1 -Version <x.y.z> [-SkipInstaller]
#
# -PackageOnly makes the installer and the hashes again for the program that is already
# there, and -SumsOnly only the hashes: both are for code signing, which changes files.

param(
    [Parameter(Mandatory = $true)][string]$Version,
    [switch]$SkipInstaller,
    [switch]$PackageOnly,
    [switch]$SumsOnly
)

$ErrorActionPreference = 'Stop'

function Stop-Build([string]$Message) {
    [Console]::Error.WriteLine("build.ps1: $Message")
    exit 1
}

# Native programs report failures by their exit code. Their progress goes to stderr, which
# Windows PowerShell would otherwise treat as an error.
function Invoke-Native([string]$Program, [string[]]$Arguments) {
    $ErrorActionPreference = 'Continue'
    & $Program @Arguments
    if ($LASTEXITCODE -ne 0) { Stop-Build "$Program failed with exit code $LASTEXITCODE" }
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

if (-not ($PackageOnly -or $SumsOnly)) {
    if (Test-Path $out) {
        Get-ChildItem $out -File |
            Where-Object { $_.Name -like 'zeal-*.exe' -or $_.Name -like 'release.json*' -or $_.Name -eq 'SHA256SUMS' } |
            Remove-Item -Force
    } else {
        New-Item -ItemType Directory -Force $out | Out-Null
    }
    # One file without further installs: the C runtime is linked in.
    $env:RUSTFLAGS = "$env:RUSTFLAGS -C target-feature=+crt-static".Trim()
    $cargo = @('build', '--release', '--locked', '-p', 'zeal-cli', '--target', $target)
    if ($env:CARGO_BUILD_JOBS) { $cargo += @('--jobs', $env:CARGO_BUILD_JOBS) }
    Invoke-Native cargo $cargo
    Copy-Item (Join-Path $targetDir "$target\release\zeal.exe") $program -Force
}
if (-not (Test-Path $program)) { Stop-Build "$program does not exist" }

if (-not $SumsOnly) {
    $reported = (Invoke-Native $program @('--version') | Out-String).Trim()
    if ($reported -cne "zeal $Version") { Stop-Build "the program reports '$reported'" }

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
$lines = @($program, $setup) | Where-Object { Test-Path $_ } | ForEach-Object {
    $hash = (Get-FileHash -Algorithm SHA256 $_).Hash.ToLowerInvariant()
    "$hash  $(Split-Path -Leaf $_)`n"
}
[IO.File]::WriteAllText((Join-Path $out 'SHA256SUMS'), ($lines -join ''))
Get-ChildItem $out -File | ForEach-Object { Write-Output "$($_.Name)  $($_.Length) bytes" }
