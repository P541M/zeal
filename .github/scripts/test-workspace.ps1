# Run from the workspace root with PowerShell 7.
$ErrorActionPreference = 'Stop'

$metadata = cargo metadata --format-version 1 --no-deps
if ($LASTEXITCODE -ne 0) { throw 'Cargo metadata failed.' }
$packages = @{}
foreach ($package in ($metadata | ConvertFrom-Json).packages) {
    $packages[$package.id] = Split-Path -Parent $package.manifest_path
}

$build = cargo test --workspace --no-run --message-format=json
$buildExit = $LASTEXITCODE
$messages = $build | ForEach-Object { ConvertFrom-Json -InputObject $_ }
$messages | Where-Object reason -eq 'compiler-message' | ForEach-Object {
    Write-Host $_.message.rendered
}
if ($buildExit -ne 0) { throw 'Building workspace tests failed.' }
$tests = @($messages |
    Where-Object { $_.reason -eq 'compiler-artifact' -and $_.profile.test -and $_.executable } |
    Sort-Object -Property executable -Unique)
if ($tests.Count -eq 0) { throw 'Cargo reported no test executables.' }

# Schedule whole executables so custom harnesses retain their normal arguments.
$env:RUST_TEST_THREADS = '1'
$results = @($tests | ForEach-Object -ThrottleLimit 4 -Parallel {
    $ErrorActionPreference = 'Stop'
    $directories = $using:packages
    $binary = $_.executable
    Set-Location -LiteralPath $directories[$_.package_id] -ErrorAction Stop
    $output = & $binary 2>&1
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

cargo test --workspace --doc
if ($LASTEXITCODE -ne 0) { throw 'Workspace doctests failed.' }
