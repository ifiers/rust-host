<#
.SYNOPSIS
One-line check: crate version, cargo fmt --check, cargo clippy -D warnings, cargo test.

.DESCRIPTION
Runs, in order, stopping at the first failure:
  scripts/check-version.ps1 [-Tag <tag>]
  cargo fmt -- --check
  cargo clippy --locked --all-targets -- -D warnings
  cargo test --locked
Cargo.lock must be current: a dependency change without the updated lock fails here.
The architecture test (tests/architecture.rs) runs as part of cargo test.
Exit code is the failing step's exit code, 0 when all pass.

Keep this file ASCII-only (Windows PowerShell 5.1 reads a BOM-less .ps1 as ANSI).

.EXAMPLE
powershell.exe -NoProfile -ExecutionPolicy Bypass -File scripts\check.ps1
#>
[CmdletBinding()]
param([string]$Tag)

$root = Split-Path -Parent $PSScriptRoot

$steps = @(
    , @('fmt', '--', '--check')
    , @('clippy', '--locked', '--all-targets', '--', '-D', 'warnings')
    , @('test', '--locked')
)

Write-Host '==> check-version.ps1'
& (Join-Path $PSScriptRoot 'check-version.ps1') -Tag $Tag
if ($LASTEXITCODE -ne 0) {
    Write-Host "check: FAILED at: check-version.ps1 (exit $LASTEXITCODE)"
    exit $LASTEXITCODE
}

Push-Location $root
try {
    foreach ($step in $steps) {
        $line = 'cargo ' + ($step -join ' ')
        Write-Host "==> $line"
        & cargo @step
        if ($LASTEXITCODE -ne 0) {
            Write-Host "check: FAILED at: $line (exit $LASTEXITCODE)"
            exit $LASTEXITCODE
        }
    }
} finally {
    Pop-Location
}
Write-Host 'check: all passed (version, fmt, clippy -D warnings, test)'
exit 0
