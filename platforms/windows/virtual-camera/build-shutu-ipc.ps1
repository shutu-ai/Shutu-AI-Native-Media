# Shutu M1-T5 build script — C++ IPC read end + tests + integ harness +
# patched MediaSource DLL.
#
# Mirrors the M0-T2 playbook (platforms/windows/virtual-camera/README.md):
#   vswhere -> vcvars64 -> nuget restore (explicit -Source) -> msbuild.
# Usage: pwsh build-shutu-ipc.ps1 [-Configs Release] [-SkipMediaSource]
# Build log goes to stdout; callers tee it into the run evidence build.log.

param(
    [string[]]$Configs = @('Release'),
    [switch]$SkipMediaSource,
    # /t:Rebuild for representative evidence logs (full warning inventory).
    [switch]$Rebuild
)

$msTarget = if ($Rebuild) { 'Rebuild' } else { 'Build' }

$ErrorActionPreference = 'Stop'
$repoRoot = (Resolve-Path (Join-Path $PSScriptRoot '..\..\..')).Path
$vcamRoot = Join-Path $repoRoot 'third_party\Windows-Camera\Samples\VirtualCamera'
$msProj = Join-Path $vcamRoot 'VirtualCameraMediaSource\VirtualCameraMediaSource.vcxproj'
$testsProj = Join-Path $PSScriptRoot 'shutu-tests\ShutuIpcTests.vcxproj'
$integProj = Join-Path $PSScriptRoot 'shutu-integ\ShutuIpcInteg.vcxproj'

# --- locate VS BuildTools (same chain as build-sample.ps1) ---
$vswhere = "${env:ProgramFiles(x86)}\Microsoft Visual Studio\Installer\vswhere.exe"
if (-not (Test-Path $vswhere)) { throw 'vswhere not found' }
$vsPath = & $vswhere -latest -products * -requires Microsoft.VisualStudio.Component.VC.Tools.x86.x64 -property installationPath
if (-not $vsPath) { throw 'no VS with VC tools found' }
Write-Host "== VS at: $vsPath"
$vcvars = Join-Path $vsPath 'VC\Auxiliary\Build\vcvars64.bat'
if (-not (Test-Path $vcvars)) { throw "vcvars64.bat not found at $vcvars" }

# --- nuget restore for the sample solution (packages needed by MediaSource).
# Packages were restored in M0-T2; skip when all three are present. nuget.exe
# is located the same way as build-sample.ps1 (run artifacts), passed via
# -NuGetExe, or PATH.
$packagesRoot = Join-Path $vcamRoot 'packages'
$needRestore = -not (Test-Path (Join-Path $packagesRoot 'Microsoft.Windows.CppWinRT.3.0.260520.1')) -or
               -not (Test-Path (Join-Path $packagesRoot 'Microsoft.Windows.ImplementationLibrary.1.0.260126.7')) -or
               -not (Test-Path (Join-Path $packagesRoot 'Microsoft.VCRTForwarders.140.1.1.0'))
if ($needRestore) {
    $nugetExe = (Get-Command nuget.exe -ErrorAction SilentlyContinue).Source
    if (-not $nugetExe) {
        $runTools = Get-ChildItem (Join-Path $repoRoot 'artifacts') -Recurse -Filter 'nuget.exe' -ErrorAction SilentlyContinue |
            Sort-Object LastWriteTime -Descending | Select-Object -First 1
        if (-not $runTools) { throw 'nuget.exe not found; pass -NuGetExe <path> or restore packages first' }
        $nugetExe = $runTools.FullName
    }
    Write-Host "== nuget restore ($nugetExe)"
    cmd /c "`"$vcvars`" >nul 2>&1 && `"$nugetExe`" restore `"$vcamRoot\VirtualCameraSample.sln`" -Source https://api.nuget.org/v3/index.json"
    if ($LASTEXITCODE -ne 0) { throw "nuget restore failed ($LASTEXITCODE)" }
} else {
    Write-Host '== nuget packages already restored (M0-T2), skipping'
}

foreach ($cfg in $Configs) {
    Write-Host "== building ShutuIpcTests ($cfg, /t:$msTarget)"
    cmd /c "`"$vcvars`" >nul 2>&1 && msbuild `"$testsProj`" /t:$msTarget /p:Configuration=$cfg /p:Platform=x64 /m /nologo /v:m"
    if ($LASTEXITCODE -ne 0) { throw "ShutuIpcTests $cfg build failed ($LASTEXITCODE)" }

    Write-Host "== building ShutuIpcInteg ($cfg, /t:$msTarget)"
    cmd /c "`"$vcvars`" >nul 2>&1 && msbuild `"$integProj`" /t:$msTarget /p:Configuration=$cfg /p:Platform=x64 /m /nologo /v:m"
    if ($LASTEXITCODE -ne 0) { throw "ShutuIpcInteg $cfg build failed ($LASTEXITCODE)" }

    if (-not $SkipMediaSource) {
        Write-Host "== building VirtualCameraMediaSource ($cfg)"
        # Building the vcxproj directly leaves $(SolutionDir) undefined ->
        # NuGet targets look for packages under the PROJECT dir. Inject
        # SolutionDir (trailing backslash, M0-T2 build-sample.ps1 pattern).
        cmd /c "`"$vcvars`" >nul 2>&1 && set `"SolutionDir=$vcamRoot\`" && msbuild `"$msProj`" /t:$msTarget /p:Configuration=$cfg /p:Platform=x64 /m /nologo /v:m"
        if ($LASTEXITCODE -ne 0) { throw "VirtualCameraMediaSource $cfg build failed ($LASTEXITCODE)" }
    }
}
Write-Host '== all builds OK'
