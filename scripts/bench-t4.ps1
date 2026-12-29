#requires -Version 5.1
<#
.SYNOPSIS
运行 T4 demo 管线基准，并在进程外采样工作集与私有内存。

.DESCRIPTION
每个 (模式, worker 数) 使用独立的 release 可执行文件，避免前一个场景的进程
峰值污染后一个场景。模式：
  pipeline-shared  经过 RenderPipeline，走共享位图接口（T4 验收对象）
  direct-shared    绕过管线，每线程直接使用共享位图接口
  direct-owned     绕过管线，每线程直接使用旧的 OwnedBitmap 接口
多轮时每轮轮换模式顺序，奇偶轮 worker 顺序反向，用于降低固定顺序偏差。
输出包含原始吞吐、单块耗时和进程外 20ms 采样的工作集/私有内存峰值；
采样值不是验收软件内部精确分配的计量，不替代真实窗口和专业采样器。

.PARAMETER Workers
每个场景的 worker 数，每个值单独启动进程；默认 4 与 16。

.PARAMETER Modes
要运行的模式；默认三个模式都运行。

.PARAMETER Rounds
每个场景重复的轮数；默认 1。

.EXAMPLE
.\scripts\bench-t4.ps1 -Workers 4,16 -Rounds 5

.EXAMPLE
.\scripts\bench-t4.ps1 -Modes pipeline-shared -Workers 1,4,16
#>
[CmdletBinding()]
param(
    [int[]]$Workers = @(4, 16),

    [ValidateSet('pipeline-shared', 'direct-owned', 'direct-shared')]
    [string[]]$Modes = @('pipeline-shared', 'direct-shared', 'direct-owned'),

    [ValidateRange(1, 50)]
    [int]$Rounds = 1,

    [switch]$SkipBuild
)

$ErrorActionPreference = 'Stop'
$repo = Split-Path -Parent $PSScriptRoot
$logPath = Join-Path (Join-Path $repo 'target') 't4-bench.out'
$allLogs = [System.Collections.Generic.List[string]]::new()
$timeoutSeconds = 300

if ($Workers.Count -eq 0 -or ($Workers | Where-Object { $_ -lt 1 }).Count -gt 0) {
    throw 'Workers 必须全部大于零'
}
if ($Modes.Count -eq 0) {
    throw 'Modes 不能为空'
}

Push-Location $repo
try {
    if (-not $SkipBuild) {
        & cargo build -p freader-core --features demo --release --example t4_bench --locked
        if ($LASTEXITCODE -ne 0) {
            throw "构建 t4_bench 失败，退出码 $LASTEXITCODE"
        }
    }
    $exe = Join-Path $repo 'target\release\examples\t4_bench.exe'
    if (-not (Test-Path -LiteralPath $exe -PathType Leaf)) {
        throw "找不到 release t4_bench：$exe；请去掉 -SkipBuild 重新构建"
    }

    foreach ($round in 1..$Rounds) {
        $modeOrder = @($Modes)
        if ($round % 2 -eq 0) {
            [array]::Reverse($modeOrder)
        }
        $workerOrder = @($Workers)
        if ($round % 2 -eq 0) {
            [array]::Reverse($workerOrder)
        }

        foreach ($mode in $modeOrder) {
            foreach ($workerCount in $workerOrder) {
                $arguments = switch ($mode) {
                    'pipeline-shared' { [string]$workerCount }
                    'direct-shared' { "--direct-shared $workerCount" }
                    'direct-owned' { "--direct $workerCount" }
                }
                $startInfo = [System.Diagnostics.ProcessStartInfo]::new()
                $startInfo.FileName = $exe
                $startInfo.WorkingDirectory = $repo
                $startInfo.UseShellExecute = $false
                $startInfo.RedirectStandardOutput = $true
                $startInfo.RedirectStandardError = $true
                $startInfo.StandardOutputEncoding = [System.Text.UTF8Encoding]::new($false)
                $startInfo.StandardErrorEncoding = [System.Text.UTF8Encoding]::new($false)
                $startInfo.Arguments = $arguments

                $process = [System.Diagnostics.Process]::new()
                $process.StartInfo = $startInfo
                try {
                    if (-not $process.Start()) {
                        throw "无法启动 $exe $arguments"
                    }
                    $stdoutTask = $process.StandardOutput.ReadToEndAsync()
                    $stderrTask = $process.StandardError.ReadToEndAsync()
                    $workingSet = [System.Collections.Generic.List[long]]::new()
                    $privateBytes = [System.Collections.Generic.List[long]]::new()
                    $timer = [System.Diagnostics.Stopwatch]::StartNew()

                    while (-not $process.HasExited) {
                        try {
                            $process.Refresh()
                            if (-not $process.HasExited) {
                                $workingSet.Add($process.WorkingSet64)
                                $privateBytes.Add($process.PrivateMemorySize64)
                            }
                        } catch {
                            # 进程刚好退出时不再采样。
                        }
                        if ($timer.Elapsed.TotalSeconds -ge $timeoutSeconds) {
                            try {
                                $process.Kill()
                            } catch {
                                # 已经退出时无需清理。
                            }
                            throw "场景 round=$round mode=$mode workers=$workerCount 超过 $timeoutSeconds 秒，已终止"
                        }
                        Start-Sleep -Milliseconds 20
                    }
                    $process.WaitForExit()
                    $stdout = $stdoutTask.GetAwaiter().GetResult()
                    $stderr = $stderrTask.GetAwaiter().GetResult()

                    if ($process.ExitCode -ne 0) {
                        throw "场景 round=$round mode=$mode workers=$workerCount 失败，退出码 $($process.ExitCode)：$stderr"
                    }
                    $modeLines = @($stdout -split "`r?`n" | Where-Object { $_ -like 'mode=*' -or $_ -like '  cache_mib=*' -or $_ -like 'geometry=*' })
                    if (-not ($modeLines | Where-Object { $_ -like "mode=$mode workers=*" })) {
                        throw "场景 round=$round mode=$mode workers=$workerCount 没有预期模式的结果：$stdout $stderr"
                    }
                    $peakWorkingSet = ($workingSet | Measure-Object -Maximum).Maximum
                    $peakPrivate = ($privateBytes | Measure-Object -Maximum).Maximum
                    $header = '[bench-os] round={0} mode={1} workers={2} samples={3} peak_ws_mib={4:F2} peak_private_mib={5:F2}' -f `
                        $round, $mode, $workerCount, $workingSet.Count, ($peakWorkingSet / 1MB), ($peakPrivate / 1MB)
                    $allLogs.Add($header)
                    $allLogs.AddRange([string[]]$modeLines)
                    if ($stderr) {
                        $allLogs.Add('[stderr] ' + $stderr.Trim())
                    }
                    Write-Output $header
                    Write-Output ($modeLines | Where-Object { $_ -like 'mode=*' -or $_ -like '  cache_mib=*' })
                    Write-Output ($modeLines | Where-Object { $_ -like 'geometry=*' } | Select-Object -First 1)
                    if ($stderr) {
                        Write-Output ('[stderr] ' + $stderr.Trim())
                    }
                }
                finally {
                    $process.Dispose()
                }
            }
        }
    }

    [System.IO.File]::WriteAllLines($logPath, $allLogs, [System.Text.UTF8Encoding]::new($false))
    Write-Output "原始结果（含重复的几何信息）已写入：$logPath"
}
finally {
    Pop-Location
}
