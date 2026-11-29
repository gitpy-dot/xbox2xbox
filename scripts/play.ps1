#Requires -Version 7.0
<#
.SYNOPSIS
Phase-0 placeholder for launching xbox2xbox.

.DESCRIPTION
Phase 0 has no x2x run / title loader. This script does not launch a title,
does not touch game files, does not use a GPU, and does not change anything.
Use it only to see the honest not-implemented error. Real launcher settings
(series model, safe paths, X2X_* switches, warm shaders, no admin) come later.

.PARAMETER Exe
Path to your own title executable copy (outside this repository). Required.

.PARAMETER Safe
Accepted for forward compatibility; currently unused.

.PARAMETER RayTracing
Accepted for forward compatibility; currently unused.

.PARAMETER More
Accepted for forward compatibility; currently unused.
#>
[CmdletBinding()]
param(
    [Parameter(Mandatory = $true)]
    [string]$Exe,

    [switch]$Safe,

    [switch]$RayTracing,

    [hashtable]$More
)

$ErrorActionPreference = 'Stop'
throw 'Phase 0 skeleton: x2x run is not implemented; no title is launched and no GPU is used. See docs/shortcuts.md.'
