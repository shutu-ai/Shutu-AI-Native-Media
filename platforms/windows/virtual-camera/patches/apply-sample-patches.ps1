# apply-sample-patches.ps1 — Shutu 上游补丁应用器（M1-T6 源码可重建性检查）。
#
# 语义（goal §1）：
#   - 目标 = 干净上游克隆 @ 固定 commit + 本目录版本化 patch（按序应用）；
#   - 幂等：已应用状态（内容哈希匹配）直接 no-op——与 HEAD 无关
#     （vendored 克隆可合法停在本地 patch-state 分支上）；
#   - 人工修改保护：目标文件被改动且内容 != 预期补丁结果 ⇒ 拒绝（exit 2），
#     绝不覆盖未提交的人工修改；
#   - 应用前要求 HEAD == 固定 commit（只对「将要应用」的移动基线设防）；
#   - 应用后逐文件 SHA-256 校验（预期表见 $EXPECTED，M1-T6 交付态）。
#
# 用法:
#   pwsh -NoProfile -File apply-sample-patches.ps1 [-SampleDir <path>] [-Commit <sha>]
# 退出码: 0=applied / already-applied；2=refused（人工修改漂移）；其他=环境错误。
[CmdletBinding()]
param(
    [string]$SampleDir = '',
    [string]$Commit = '626f8b19c5f367602f2e89c6b314573d3776c9df'
)

$ErrorActionPreference = 'Stop'
$repoRoot = (Resolve-Path (Join-Path $PSScriptRoot '..\..\..')).Path
if (-not $SampleDir) { $SampleDir = Join-Path $repoRoot 'third_party\Windows-Camera' }
$patches = @(
    '0001-m1t5-shutu-ipc-read-end.patch',
    '0002-m1t6-720p-perf-trace.patch'
)

$files = @(
    'Samples/VirtualCamera/VirtualCameraMediaSource/SimpleMediaStream.cpp',
    'Samples/VirtualCamera/VirtualCameraMediaSource/SimpleMediaStream.h',
    'Samples/VirtualCamera/VirtualCameraMediaSource/VirtualCameraMediaSource.vcxproj',
    'Samples/VirtualCamera/VirtualCameraTest/MediaSourceUT_Common.cpp'
)

# 预期补丁结果哈希（M1-T6 交付态：2026-11-17 建立，2026-11-24 回调预算修复后更新，run G1-20261116-155907-4428；
# = 0001+0002 全部应用后的最终态。worktree 为 LF 字节——应用前脚本会把
# 目标克隆统一为 LF，保证逐字节可比）。
$EXPECTED = @{
    'Samples/VirtualCamera/VirtualCameraMediaSource/SimpleMediaStream.cpp'   = 'ef75044b97eae72d5210878ac97b9a7d3264a44f5eed3d4da06670e198515068'
    'Samples/VirtualCamera/VirtualCameraMediaSource/SimpleMediaStream.h'     = 'ff8670eaf4489f2d7e15d8b74bb965e9a82dbcd12d688b43a96cf927d1ee6465'
    'Samples/VirtualCamera/VirtualCameraMediaSource/VirtualCameraMediaSource.vcxproj' = '8d9856b3609878a76254b0eb81f0b7de3f33602941f16f8ceaea807e048bb2cd'
    'Samples/VirtualCamera/VirtualCameraTest/MediaSourceUT_Common.cpp'       = '36f0874403127932df8d6150de616569c7aacd1b0b99534d373414a800cf765a'
}

function Get-Sha([string]$p) {
    (Get-FileHash -LiteralPath $p -Algorithm SHA256).Hash.ToLower()
}

if (-not (Test-Path (Join-Path $SampleDir '.git'))) {
    throw "not a git clone: $SampleDir (run fetch-sample.ps1 -CloneDir first)"
}
foreach ($p in $patches) {
    if (-not (Test-Path (Join-Path $PSScriptRoot $p))) { throw "patch missing: $p" }
}

# --- 1. 状态判定（内容优先）：already-applied / drifted / pristine ---
$contentMatch = $true
foreach ($f in $files) {
    $p = Join-Path $SampleDir ($f -replace '/', '\')
    if (-not (Test-Path $p) -or (Get-Sha $p) -ne $EXPECTED[$f]) { $contentMatch = $false; break }
}
$dirty = @(git -C $SampleDir status --porcelain -- $files | Where-Object { $_ -match '^\s*M' })

if ($contentMatch) {
    @{ result = 'already-applied'; patches = $patches; commit = $Commit;
       files = $files.Count } | ConvertTo-Json -Compress
    exit 0
}
# 人工修改保护：内容不匹配且工作区脏 ⇒ 拒绝（不覆盖人工编辑；HEAD 无关）。
if ($dirty.Count -gt 0) {
    @{ result = 'refused'; reason = 'target files carry modifications that are NOT the recorded patch result (manual edits preserved, nothing overwritten)';
       files = $dirty } | ConvertTo-Json -Compress
    exit 2
}

# --- 2. 移动基线设防：仅对「将要应用」的干净克隆要求 HEAD == 固定 commit ---
$head = (git -C $SampleDir rev-parse HEAD).Trim()
if ($head -ne $Commit) {
    throw "HEAD=$head != pinned commit $Commit (refusing to patch a moving baseline)"
}

# --- 3. 应用前归一化：pristine 状态才允许 checkout（保证 LF 基线可比较）---
git -C $SampleDir config core.autocrlf false
git -C $SampleDir checkout -- $files
if ($LASTEXITCODE -ne 0) { throw "checkout normalization failed ($LASTEXITCODE)" }

# --- 4. 按序应用补丁 ---
foreach ($p in $patches) {
    git -C $SampleDir apply --whitespace=nowarn (Join-Path $PSScriptRoot $p)
    if ($LASTEXITCODE -ne 0) { throw "git apply failed: $p ($LASTEXITCODE)" }
}

# --- 5. 逐文件校验 ---
$failed = @()
foreach ($f in $files) {
    $p = Join-Path $SampleDir ($f -replace '/', '\')
    if ((Get-Sha $p) -ne $EXPECTED[$f]) { $failed += $f }
}
if ($failed.Count -gt 0) {
    throw "post-apply hash mismatch: $($failed -join ', ')"
}

@{ result = 'applied'; patches = $patches; commit = $Commit;
   files = $files.Count; verified = 'sha256-all-match' } | ConvertTo-Json -Compress
exit 0
