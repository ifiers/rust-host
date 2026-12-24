<#
.SYNOPSIS
Prints the crate version and, when a tag is given, checks the tag against it.

.DESCRIPTION
A tag is v<MAJOR>.<MINOR>.<PATCH> and must equal the version in Cargo.toml.
Without -Tag the tag comparison is skipped and the script says so.
Run it with -Tag before creating a tag: a pushed tag is never moved.

Keep this file ASCII-only (Windows PowerShell 5.1 reads a BOM-less .ps1 as ANSI).

.EXAMPLE
powershell.exe -NoProfile -ExecutionPolicy Bypass -File scripts\check-version.ps1 -Tag v0.1.0
#>
[CmdletBinding()]
param([string]$Tag)

if (-not (Get-Command cargo -ErrorAction SilentlyContinue)) {
    Write-Host 'version: FAILED: cargo not found; install Rust with rustup (https://rustup.rs)'
    exit 1
}

# Prints <url>#<version> or <url>#<name>@<version>. --locked: never rewrite a stale Cargo.lock here.
$root = Split-Path -Parent $PSScriptRoot
Push-Location $root
try {
    $id = & cargo pkgid --locked
    if ($LASTEXITCODE -ne 0) {
        Write-Host "version: FAILED: cargo pkgid (exit $LASTEXITCODE)"
        exit 1
    }
} finally {
    Pop-Location
}
$version = ($id -split '[#@]')[-1]
Write-Host "version: $version"

if (-not $Tag) {
    Write-Host 'version: no tag given, tag comparison skipped'
    exit 0
}
if ($Tag -cne "v$version") {
    Write-Host "version: FAILED: tag $Tag does not match v$version"
    exit 1
}
Write-Host "version: tag $Tag matches Cargo.toml"
exit 0
