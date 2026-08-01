<#
.SYNOPSIS
    Builds Multi-Deck as a self-contained native executable.

.DESCRIPTION
    Publishes with NativeAOT to dist\MultiDeck.exe (~3 MB, no .NET runtime
    required on the target machine).

    Requires the .NET 8 SDK and the MSVC toolchain ("Desktop development with
    C++" in the Visual Studio installer) — NativeAOT links with link.exe.

.PARAMETER Install
    Registers autostart for the current user after a successful build.

.PARAMETER Run
    Starts the freshly built agent.

.EXAMPLE
    .\build.ps1
    .\build.ps1 -Install -Run
#>
[CmdletBinding()]
param(
    [switch]$Install,
    [switch]$Run
)

$ErrorActionPreference = 'Stop'
$root = $PSScriptRoot
$project = Join-Path $root 'src\MultiDeck\MultiDeck.csproj'
$dist = Join-Path $root 'dist'

# The ILCompiler shells out to vswhere to locate link.exe, but it does not add
# the Visual Studio Installer directory to PATH itself. Without this the native
# link step fails with a confusing "vswhere is not recognized" error.
$installerDir = Join-Path ${env:ProgramFiles(x86)} 'Microsoft Visual Studio\Installer'
if (Test-Path (Join-Path $installerDir 'vswhere.exe')) {
    $env:PATH = "$installerDir;$env:PATH"
} else {
    Write-Warning "vswhere.exe not found under '$installerDir'. NativeAOT linking may fail."
}

Write-Host 'Building Multi-Deck...' -ForegroundColor Cyan
dotnet publish $project -c Release -r win-x64 -o $dist -v minimal
if ($LASTEXITCODE -ne 0) { throw "Build failed with exit code $LASTEXITCODE." }

$exe = Join-Path $dist 'MultiDeck.exe'
if (-not (Test-Path $exe)) { throw "Expected output '$exe' was not produced." }

$sizeMb = [math]::Round((Get-Item $exe).Length / 1MB, 2)
Write-Host "Built $exe ($sizeMb MB)" -ForegroundColor Green

if ($Install) {
    Write-Host 'Registering autostart...' -ForegroundColor Cyan
    # MultiDeck.exe is a GUI subsystem binary, so the shell does not block on it.
    # -Wait is required or the next command races the install.
    Start-Process -FilePath $exe -ArgumentList '--install' -Wait -NoNewWindow
    $registered = (Get-ItemProperty 'HKCU:\Software\Microsoft\Windows\CurrentVersion\Run' -ErrorAction SilentlyContinue).'Multi-Deck'
    Write-Host "Autostart: $registered" -ForegroundColor Green
}

if ($Run) {
    Write-Host 'Starting the agent...' -ForegroundColor Cyan
    Start-Process -FilePath $exe
}
