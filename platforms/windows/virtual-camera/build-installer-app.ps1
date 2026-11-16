# Shutu M1-T5: rebuild the upstream VirtualCamera_Installer app (sample-count
# patch D1, see DIFF_NOTES.md). Same toolchain discovery as build-shutu-ipc.ps1.
$ErrorActionPreference = 'Stop'
$repoRoot = (Resolve-Path (Join-Path $PSScriptRoot '..\..\..')).Path
$vcamRoot = Join-Path $repoRoot 'third_party\Windows-Camera\Samples\VirtualCamera'
$proj = Join-Path $vcamRoot 'VirtualCamera_Installer\VirtualCamera_Installer.vcxproj'

$vswhere = "${env:ProgramFiles(x86)}\Microsoft Visual Studio\Installer\vswhere.exe"
if (-not (Test-Path $vswhere)) { throw 'vswhere not found' }
$vsPath = & $vswhere -latest -products * -requires Microsoft.VisualStudio.Component.VC.Tools.x86.x64 -property installationPath
if (-not $vsPath) { throw 'no VS with VC tools found' }
$vcvars = Join-Path $vsPath 'VC\Auxiliary\Build\vcvars64.bat'
if (-not (Test-Path $vcvars)) { throw "vcvars64.bat not found at $vcvars" }

Write-Host "== building VirtualCamera_Installer (Release)"
cmd /c "`"$vcvars`" >nul 2>&1 && set `"SolutionDir=$vcamRoot\`" && msbuild `"$proj`" /t:Build /p:Configuration=Release /p:Platform=x64 /m /nologo /v:m"
if ($LASTEXITCODE -ne 0) { throw "VirtualCamera_Installer build failed ($LASTEXITCODE)" }
Write-Host '== installer app build OK'
