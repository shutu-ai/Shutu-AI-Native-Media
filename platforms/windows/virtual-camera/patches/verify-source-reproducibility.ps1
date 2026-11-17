# verify-source-reproducibility.ps1 — M1-T6 前置门禁：源码可重建性检查（goal §1）。
#
# 全新目录 <run>/repro/ 内执行：
#   1. fetch-sample.ps1 → 上游 @ 626f8b1（GitHub 固定 commit）
#   2. apply-sample-patches.ps1 → 按序应用版本化 patch（0001-m1t5 + 0002-m1t6）
#   3. 逐文件 SHA-256 与 vendored 交付态比对（字节级一致）
#   4. junction platforms/ → 从干净克隆构建 C++ 测试 / integ / MediaSource DLL / Installer
#   5. ShutuIpcTests 金样（43 向量）真实运行
#   6. 幂等性：二次应用 = already-applied；注入人工修改 = refused（不覆盖）
#
# 输出：stdout JSON 摘要 + 各步骤日志落 run/logs/。退出码 0 = SOURCE_REPRODUCIBILITY=PASS。
[CmdletBinding()]
param(
    [Parameter(Mandatory)][string]$RepoRoot,
    [Parameter(Mandatory)][string]$RunDir,
    # 默认短路径：MAX_PATH——上游示例含 >200 字符相对路径，repro 根必须浅
    # （artifacts\G1\<run-id>\repro 前缀过长会导致 clone checkout "Filename too long"）
    [string]$WorkRoot = (Join-Path $env:TEMP 'm1t6-repro')
)
$ErrorActionPreference = 'Stop'
$vcamTools = Join-Path $RepoRoot 'platforms\windows\virtual-camera'
$logs = Join-Path $RunDir 'logs'
New-Item -ItemType Directory -Force -Path $logs | Out-Null
$work = $WorkRoot
if (Test-Path $work) { throw "repro work dir already exists (must be fresh): $work" }
New-Item -ItemType Directory -Force -Path (Join-Path $work 'third_party') | Out-Null
$steps = [ordered]@{}

function Step([string]$name, [scriptblock]$body) {
    Write-Host "== step: $name"
    & $body
    $steps[$name] = 'ok'
}

$patchedFiles = @(
    'Samples/VirtualCamera/VirtualCameraMediaSource/SimpleMediaStream.cpp',
    'Samples/VirtualCamera/VirtualCameraMediaSource/SimpleMediaStream.h',
    'Samples/VirtualCamera/VirtualCameraMediaSource/VirtualCameraMediaSource.vcxproj',
    'Samples/VirtualCamera/VirtualCameraTest/MediaSourceUT_Common.cpp'
)

Step 'fetch-upstream-pinned' {
    $out = Join-Path $logs 'repro-fetch.log'
    & pwsh -NoProfile -File (Join-Path $vcamTools 'fetch-sample.ps1') `
        -CloneDir (Join-Path $work 'third_party\Windows-Camera') *>&1 | Tee-Object -FilePath $out
    if ($LASTEXITCODE -ne 0) { throw "fetch failed ($LASTEXITCODE)" }
}

Step 'apply-patch' {
    $out = Join-Path $logs 'repro-apply.log'
    & pwsh -NoProfile -File (Join-Path $vcamTools 'patches\apply-sample-patches.ps1') `
        -SampleDir (Join-Path $work 'third_party\Windows-Camera') *>&1 | Tee-Object -FilePath $out
    if ($LASTEXITCODE -ne 0) { throw "apply failed ($LASTEXITCODE)" }
}

Step 'byte-compare-vendored' {
    foreach ($f in $patchedFiles) {
        $rel = $f -replace '/', '\'
        $a = Join-Path $RepoRoot ("third_party\Windows-Camera\" + $rel)
        $b = Join-Path $work ("third_party\Windows-Camera\" + $rel)
        $ha = (Get-FileHash $a -Algorithm SHA256).Hash.ToLower()
        $hb = (Get-FileHash $b -Algorithm SHA256).Hash.ToLower()
        if ($ha -ne $hb) { throw "byte mismatch vs vendored: $f ($ha vs $hb)" }
    }
    $steps['byte-compare-vendored'] = ($patchedFiles | ForEach-Object {
        $h = (Get-FileHash (Join-Path $RepoRoot ("third_party\Windows-Camera\" + ($_ -replace '/', '\'))) -Algorithm SHA256).Hash.ToLower()
        "$_=$h"
    }) -join ';'
}

Step 'junction-platforms' {
    $p = Join-Path $work 'platforms\windows'
    New-Item -ItemType Directory -Force -Path $p | Out-Null
    New-Item -ItemType Junction -Path (Join-Path $p 'virtual-camera') `
        -Target (Join-Path $RepoRoot 'platforms\windows\virtual-camera') | Out-Null
}

Step 'stage-nuget' {
    $nuget = Get-ChildItem (Join-Path $RepoRoot 'artifacts') -Recurse -Filter 'nuget.exe' -ErrorAction SilentlyContinue |
        Sort-Object LastWriteTime -Descending | Select-Object -First 1
    if (-not $nuget) { throw 'nuget.exe not found under repo artifacts' }
    New-Item -ItemType Directory -Force -Path (Join-Path $work 'artifacts') | Out-Null
    Copy-Item $nuget.FullName (Join-Path $work 'artifacts\nuget.exe')
}

Step 'build-clean-clone' {
    $out = Join-Path $logs 'repro-build.log'
    & pwsh -NoProfile -File (Join-Path $work 'platforms\windows\virtual-camera\build-shutu-ipc.ps1') `
        -Configs Release -Rebuild *>&1 | Out-File -FilePath $out -Encoding utf8
    if ($LASTEXITCODE -ne 0) { throw "clean-clone build failed ($LASTEXITCODE) — see $out" }
    Get-Content $out -Tail 5
}

Step 'build-installer-clean-clone' {
    $out = Join-Path $logs 'repro-build-installer.log'
    & pwsh -NoProfile -File (Join-Path $work 'platforms\windows\virtual-camera\build-installer-app.ps1') `
        *>&1 | Out-File -FilePath $out -Encoding utf8
    if ($LASTEXITCODE -ne 0) { throw "installer build failed ($LASTEXITCODE) — see $out" }
    Get-Content $out -Tail 3
}

Step 'run-golden-tests' {
    $exe = Join-Path $RepoRoot 'platforms\windows\virtual-camera\shutu-tests\out\Release\ShutuIpcTests.exe'
    $golden = Join-Path $RepoRoot 'tests\contract\golden'
    $out = Join-Path $logs 'repro-tests.log'
    & $exe $golden *>&1 | Tee-Object -FilePath $out | Select-Object -Last 6
    if ($LASTEXITCODE -ne 0) { throw "ShutuIpcTests failed ($LASTEXITCODE)" }
}

Step 'idempotency-reapply' {
    $out = Join-Path $logs 'repro-idempotency.log'
    & pwsh -NoProfile -File (Join-Path $vcamTools 'patches\apply-sample-patches.ps1') `
        -SampleDir (Join-Path $work 'third_party\Windows-Camera') *>&1 |
        Tee-Object -FilePath $out -Append | Out-Null
    if ($LASTEXITCODE -ne 0) { throw "re-apply not idempotent ($LASTEXITCODE)" }
    ('PASS: second apply = already-applied no-op') | Tee-Object -FilePath $out -Append
}

Step 'drift-guard' {
    # 注入人工修改 → apply 必须拒绝且不覆盖（goal §1 幂等红线）
    $out = Join-Path $logs 'repro-idempotency.log'
    $target = Join-Path $work 'third_party\Windows-Camera\Samples\VirtualCamera\VirtualCameraMediaSource\SimpleMediaStream.h'
    Add-Content -Path $target -Value '// manual drift probe (must NOT be overwritten)'
    & pwsh -NoProfile -File (Join-Path $vcamTools 'patches\apply-sample-patches.ps1') `
        -SampleDir (Join-Path $work 'third_party\Windows-Camera') *>&1 |
        Tee-Object -FilePath $out -Append | Out-Null
    if ($LASTEXITCODE -ne 2) {
        # 还原后再报错（不留脏状态）
        git -C (Join-Path $work 'third_party\Windows-Camera') checkout -- Samples/VirtualCamera/VirtualCameraMediaSource/SimpleMediaStream.h
        throw "drift guard FAILED: exit=$LASTEXITCODE (expected 2 = refuse)"
    }
    $tail = Get-Content $target -Tail 1
    if ($tail -notmatch 'manual drift probe') { throw 'drift probe line lost — script overwrote manual edits' }
    ('PASS: manual modification refused (exit 2), content preserved') | Tee-Object -FilePath $out -Append
    # 还原 pristine 后重新应用补丁（终态=已补丁）。注意：必须还原全部 4 个目标文件——
    # 部分还原（其余仍处已补丁态）会被守护逻辑正确拒绝（非 pristine 非 expected ⇒ refuse）
    git -C (Join-Path $work 'third_party\Windows-Camera') checkout -- $patchedFiles
    & pwsh -NoProfile -File (Join-Path $vcamTools 'patches\apply-sample-patches.ps1') `
        -SampleDir (Join-Path $work 'third_party\Windows-Camera') *>&1 |
        Tee-Object -FilePath $out -Append | Out-Null
    if ($LASTEXITCODE -ne 0) { throw "re-apply after restore failed ($LASTEXITCODE)" }
}

Step 'cleanup-junction' {
    # rmdir 只删链接本身（无 /s），不触碰 junction 目标
    cmd /c rmdir (Join-Path $work 'platforms\windows\virtual-camera')
    if (Test-Path (Join-Path $RepoRoot 'platforms\windows\virtual-camera\ipc\client_core.cpp')) {
        ('junction target intact') | Out-Null
    } else {
        throw 'junction target damaged — repo sources missing!'
    }
}

@{ result = 'SOURCE_REPRODUCIBILITY=PASS'; run = (Split-Path $RunDir -Leaf);
   work_root = $work;
   upstream = '626f8b19c5f367602f2e89c6b314573d3776c9df';
   patches = @('0001-m1t5-shutu-ipc-read-end.patch', '0002-m1t6-720p-perf-trace.patch');
   steps = $steps } | ConvertTo-Json -Depth 3 -Compress
