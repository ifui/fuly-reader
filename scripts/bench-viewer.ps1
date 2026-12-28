#requires -Version 5.1
<#
.SYNOPSIS
运行 freader-ui 的真实 PDF 离屏滚动基准，并从进程外采样工作集与私有内存。

.DESCRIPTION
该脚本调用 `freader-ui` 内被忽略的 `viewer::bench::real_pdf_scroll_metrics` 测试。
测试使用真实 PDFium、`fui-test` 的离屏帧和默认 16 worker 管线，不显示真实窗口；
帧耗时是离屏 UI 帧的 CPU 墙钟，不等同于真实显示器的 vsync 表现。

需要 FREADER_PDFIUM_PATH（或 target/pdfium-runtime/win-x64/bin/pdfium.dll），
以及一份真实 PDF。报告写到 target/viewer-bench.out 与 target/viewer-bench.err。
#>
[CmdletBinding()]
param(
    [Parameter(Mandatory = $true)]
    [string]$Pdf,

    [ValidateRange(25, 400)]
    [int]$Zoom = 100,

    [ValidateRange(0, 1000)]
    [int]$ScrollSteps = 24,

    [string]$PdfiumPath = $env:FREADER_PDFIUM_PATH,

    [ValidateRange(1, 3600)]
    [int]$TimeoutSeconds = 300
)

$ErrorActionPreference = 'Stop'
$repo = Split-Path -Parent $PSScriptRoot
$logBase = Join-Path (Join-Path $repo 'target') 'viewer-bench'
$stdoutPath = "$logBase.out"
$stderrPath = "$logBase.err"
$process = $null

$oldPdf = $env:FREADER_BENCH_PDF
$oldZoom = $env:FREADER_BENCH_ZOOM
$oldSteps = $env:FREADER_BENCH_SCROLL_STEPS
$oldPdfium = $env:FREADER_PDFIUM_PATH

Push-Location $repo
try {
    $Pdf = (Resolve-Path -LiteralPath $Pdf -ErrorAction Stop).Path
    if (-not (Test-Path -LiteralPath $Pdf -PathType Leaf)) {
        throw "PDF 不是普通文件：$Pdf"
    }

    if ([string]::IsNullOrWhiteSpace($PdfiumPath)) {
        $PdfiumPath = Join-Path $repo 'target\pdfium-runtime\win-x64\bin\pdfium.dll'
    }
    $PdfiumPath = (Resolve-Path -LiteralPath $PdfiumPath -ErrorAction Stop).Path
    if (-not (Test-Path -LiteralPath $PdfiumPath -PathType Leaf)) {
        throw "没有 PDFium 动态库；请通过 -PdfiumPath 或 FREADER_PDFIUM_PATH 指定：$PdfiumPath"
    }

    Write-Host '正在构建 freader-ui 的 release 测试可执行文件…'
    $cargoLines = & cargo test -p freader-ui --release --offline --no-run --message-format=json
    if ($LASTEXITCODE -ne 0) {
        throw "cargo test --no-run 失败，退出码 $LASTEXITCODE"
    }
    $exe = $null
    foreach ($line in $cargoLines) {
        try {
            $message = $line | ConvertFrom-Json -ErrorAction Stop
        } catch {
            continue
        }
        if ($message.reason -eq 'compiler-artifact' -and $message.target.name -eq 'freader_ui' -and $message.profile.test -and $message.target.kind -contains 'lib' -and $message.executable) {
            $exe = $message.executable
        }
    }
    if (-not $exe -or -not (Test-Path -LiteralPath $exe -PathType Leaf)) {
        throw '没有从 cargo 输出中找到 freader-ui 测试可执行文件'
    }

    $env:FREADER_BENCH_PDF = $Pdf
    $env:FREADER_BENCH_ZOOM = [string]$Zoom
    $env:FREADER_BENCH_SCROLL_STEPS = [string]$ScrollSteps
    $env:FREADER_PDFIUM_PATH = $PdfiumPath

    $startInfo = [System.Diagnostics.ProcessStartInfo]::new()
    $startInfo.FileName = $exe
    $startInfo.WorkingDirectory = $repo
    $startInfo.UseShellExecute = $false
    $startInfo.RedirectStandardOutput = $true
    $startInfo.RedirectStandardError = $true
    $startInfo.StandardOutputEncoding = [System.Text.UTF8Encoding]::new($false)
    $startInfo.StandardErrorEncoding = [System.Text.UTF8Encoding]::new($false)
    $startInfo.Arguments = 'viewer::bench::real_pdf_scroll_metrics --ignored --nocapture --test-threads=1'

    Remove-Item -LiteralPath $stdoutPath, $stderrPath -ErrorAction SilentlyContinue
    $process = [System.Diagnostics.Process]::new()
    $process.StartInfo = $startInfo
    if (-not $process.Start()) {
        throw '无法启动 freader-ui 基准可执行文件'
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
        if ($timer.Elapsed.TotalSeconds -ge $TimeoutSeconds) {
            try {
                $process.Kill()
            } catch {
                # 已经退出时无需清理。
            }
            throw "基准超过 $TimeoutSeconds 秒，已终止"
        }
        Start-Sleep -Milliseconds 20
    }
    $process.WaitForExit()
    $stdout = $stdoutTask.GetAwaiter().GetResult()
    $stderr = $stderrTask.GetAwaiter().GetResult()
    [System.IO.File]::WriteAllText($stdoutPath, $stdout, [System.Text.UTF8Encoding]::new($false))
    [System.IO.File]::WriteAllText($stderrPath, $stderr, [System.Text.UTF8Encoding]::new($false))

    if ($stdout) {
        Write-Output $stdout.TrimEnd()
    }
    if ($stderr) {
        Write-Output $stderr.TrimEnd()
    }
    if ($process.ExitCode -ne 0 -or $stdout -notmatch 'test result: ok\. 1 passed') {
        throw "基准失败，退出码 $($process.ExitCode)；原始输出见 $stdoutPath 与 $stderrPath"
    }

    $peakWorkingSet = ($workingSet | Measure-Object -Maximum).Maximum
    $peakPrivate = ($privateBytes | Measure-Object -Maximum).Maximum
    Write-Output ('[bench-os] samples={0} peak_ws_mib={1:F2} peak_private_mib={2:F2} logs={3}' -f `
        $workingSet.Count, ($peakWorkingSet / 1MB), ($peakPrivate / 1MB), $stdoutPath)
}
finally {
    $env:FREADER_BENCH_PDF = $oldPdf
    $env:FREADER_BENCH_ZOOM = $oldZoom
    $env:FREADER_BENCH_SCROLL_STEPS = $oldSteps
    $env:FREADER_PDFIUM_PATH = $oldPdfium
    if ($process) {
        $process.Dispose()
    }
    Pop-Location
}
