#Requires -Version 7.0
<#
.SYNOPSIS
Starts xbox2xbox with the measured title settings.

.DESCRIPTION
Run from a normal, non-administrator window. The script changes environment
variables only in its own process and invokes the locally built x2x executable.
Use -WhatIf to validate paths and settings without launching anything.

.PARAMETER Exe
Path to your own title executable copy, outside this repository.

.PARAMETER Safe
Disable the newer thin-write, joined-submission and upload-ahead paths.

.PARAMETER RayTracing
Enable the title's BVH builder path and ambient indirect-light stand-in.

.PARAMETER Build
Build profile to use. The default is the diagnostics build.

.PARAMETER Console
Console memory model presented to the title.

.PARAMETER More
Additional X2X_* settings, for example @{ X2X_PANEL = '1' }.
#>
[CmdletBinding(SupportsShouldProcess = $true)]
param(
    [Parameter(Mandatory = $true)]
    [string]$Exe,

    [switch]$Safe,

    [switch]$RayTracing,

    [ValidateSet('diag', 'release')]
    [string]$Build = 'diag',

    [ValidateSet('series-x', 'series-s')]
    [string]$Console = 'series-x',

    [hashtable]$More = @{}
)

$ErrorActionPreference = 'Stop'

$settings = @{
    X2X_RELAY = '2'
    X2X_WIDE_BACK = '1'
    X2X_JOIN_COPIES = '1'
    X2X_INDIRECT_WINDOW = '1'
    X2X_CARD_STEPS = '2'
    X2X_INDIRECT_BATCH = '2'
    X2X_MAP_THREADS = '1'
    X2X_TITLE_PRIORITIES = '0'
    X2X_SHOW_AFTER = '1'
    X2X_AMBIENT = '0.8'
    X2X_D3D12_DRED = '1'
}
if ($Safe) {
    $settings.X2X_THIN = '0'
    $settings.X2X_JOIN_PARTS = '0'
    $settings.X2X_UPLOAD_AHEAD = '0'
} else {
    $settings.X2X_THIN = '1'
    $settings.X2X_JOIN_PARTS = '8'
    $settings.X2X_UPLOAD_AHEAD = '1'
}
if ($RayTracing) {
    $settings.X2X_BVH_BUILDER = '1'
}
foreach ($key in $More.Keys) {
    if ($key -notmatch '^X2X_[A-Z0-9_]+$') {
        throw "Setting name '$key' must match X2X_[A-Z0-9_]+."
    }
    $settings[$key] = [string]$More[$key]
}

$x2x = Join-Path $PSScriptRoot "..\target\$Build\x2x.exe"
if (-not (Test-Path -LiteralPath $x2x -PathType Leaf)) {
    throw "No $x2x. Build it first; see README.md."
}
if (-not (Test-Path -LiteralPath $Exe -PathType Leaf)) {
    throw "No title executable at $Exe."
}

$preserved = @(
    'X2X_CONFIG', 'X2X_GAME_DIR', 'X2X_CACHE_DIR', 'X2X_DATA_DIR',
    'X2X_TEST_TITLES', 'X2X_D3D12_ADAPTER'
)
$inherited = @(Get-ChildItem Env:X2X_* | Where-Object { $_.Name -notin $preserved })
foreach ($entry in $inherited) {
    Remove-Item "Env:$($entry.Name)"
}
foreach ($key in $settings.Keys) {
    Set-Item "Env:$key" $settings[$key]
}

$Exe = (Resolve-Path -LiteralPath $Exe).Path
$arguments = @('run', $Exe, '--execute', '--console', $Console)
if ($PSCmdlet.ShouldProcess($Exe, "Run x2x ($Build, $Console)")) {
    Push-Location (Join-Path $PSScriptRoot '..')
    try {
        & $x2x @arguments
        $code = $LASTEXITCODE
    } finally {
        Pop-Location
    }
    exit $code
}
