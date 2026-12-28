#Requires -Version 7.2
# Preserve the original release command; do not maintain a second build path.
[CmdletBinding()]
param([string]$Destination, [string]$Python = 'python')
& "$PSScriptRoot/build-desktop.ps1" @PSBoundParameters
