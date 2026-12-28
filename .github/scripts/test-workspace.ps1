# Run from the workspace root with PowerShell 7.
param(
    [ValidateSet('all', 'frontend', 'engine', 'backend', 'platform')]
    [string]$Group = 'all'
)

$ErrorActionPreference = 'Stop'

$metadata = cargo metadata --format-version 1 --no-deps
if ($LASTEXITCODE -ne 0) { throw 'Cargo metadata failed.' }
$packages = @{}
$members = ($metadata | ConvertFrom-Json).packages
foreach ($package in $members) {
    $packages[$package.id] = Split-Path -Parent $package.manifest_path
}

$frontend = 'zeal-gui', 'zeal-tui', 'zeal-cli'
$backend = 'zeal-core', 'zeal-daemon', 'zeal-protocol'
# Slow zeal-core suites run in the engine job. New suites run in backend by default.
$engineSuites = @(
    'agents', 'customization', 'engine_turns', 'extensions_engine'
    'orchestration', 'policy', 'safety_net', 'workspace'
)
# Include future workspace members in platform by default.
[string[]]$selection = switch ($Group) {
    'frontend' { foreach ($name in $frontend) { '-p', $name } }
    'engine'   { '-p', 'zeal-core' }
    'backend'  { foreach ($name in $backend) { '-p', $name } }
    'platform' {
        '--workspace'
        foreach ($name in ($frontend + $backend)) { '--exclude', $name }
    }
    'all' { '--workspace' }
}

[string[]]$targets = switch ($Group) {
    'engine'  { foreach ($name in $engineSuites) { '--test', $name } }
    'backend' {
        '--lib'
        foreach ($target in ($members | Where-Object name -in $backend).targets) {
            if ($target.kind -contains 'test' -and $target.name -notin $engineSuites) {
                '--test', $target.name
            }
        }
    }
    default { @() }
}

$build = cargo test @selection @targets --timings --no-run --message-format=json
$buildExit = $LASTEXITCODE
$messages = $build | ForEach-Object { ConvertFrom-Json -InputObject $_ }
$messages | Where-Object reason -eq 'compiler-message' | ForEach-Object {
    Write-Host $_.message.rendered
}
if ($buildExit -ne 0) { throw 'Building workspace tests failed.' }
$tests = @($messages |
    Where-Object { $_.reason -eq 'compiler-artifact' -and $_.profile.test -and $_.executable } |
    # Start long suites first so shorter ones can fill the remaining slots.
    Sort-Object -Property { $_.target.name -notin 'daemon_ipc', 'engine_turns', 'safety_net', 'shadow_repo', 'manager' }, executable -Unique)
if ($tests.Count -eq 0) { throw 'Cargo reported no test executables.' }

# Schedule whole executables so custom harnesses retain their normal arguments.
$env:RUST_TEST_THREADS = '1'
$results = @($tests | ForEach-Object -ThrottleLimit 4 -Parallel {
    $ErrorActionPreference = 'Stop'
    $directories = $using:packages
    $binary = $_.executable
    Set-Location -LiteralPath $directories[$_.package_id] -ErrorAction Stop
    $testArgs = @()
    if ($_.target.name -in 'safety_net', 'shadow_repo', 'manager') {
        $testArgs = @('--test-threads=2')
    }
    $output = & $binary @testArgs 2>&1
    $exitCode = $LASTEXITCODE
    [pscustomobject]@{ Binary = $binary; ExitCode = $exitCode; Output = $output }
})

foreach ($result in $results) {
    Write-Host "=== $(Split-Path -Leaf $result.Binary) (exit $($result.ExitCode)) ==="
    $result.Output | ForEach-Object { Write-Host $_ }
}
if ($results.Count -ne $tests.Count -or @($results | Where-Object ExitCode -ne 0).Count) {
    throw 'One or more workspace test executables failed.'
}

# The backend job runs the zeal-core doctests.
if ($Group -ne 'engine') {
    cargo test @selection --doc
    if ($LASTEXITCODE -ne 0) { throw 'Workspace doctests failed.' }
}
