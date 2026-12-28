#requires -Version 5.1
<#
.SYNOPSIS
组装 fuly-reader 的最小 Windows x64 PDF 应用预览包。

.DESCRIPTION
调用 release 构建，把主程序、同目录 PDFium 动态库、示例 PDF、启动入口、
说明与许可文件放到 target\packages\freader-minimal-win-x64，再生成同名 zip
及 SHA256。生成的目录与压缩包都在被忽略的 target 下，不进入源码提交。

该脚本只处理 Windows x64 预览包，不替代正式的 NSIS 安装包与完整第三方声明。

.EXAMPLE
  powershell -NoProfile -ExecutionPolicy Bypass -File scripts/package-windows.ps1

.NOTES
  需要同级目录 ../fui，以及 target/pdfium-runtime/win-x64（bblanchon chromium/8230）。
#>
[CmdletBinding()]
param(
    [string]$OutputRoot = '',

    [string]$PdfiumRuntime = '',

    [switch]$NoBuild
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'

$repo = Split-Path -Parent $PSScriptRoot
$manifest = Join-Path $repo 'Cargo.toml'
if ([string]::IsNullOrWhiteSpace($OutputRoot)) {
    $OutputRoot = Join-Path $repo 'target\packages'
}
if ([string]::IsNullOrWhiteSpace($PdfiumRuntime)) {
    $PdfiumRuntime = Join-Path $repo 'target\pdfium-runtime\win-x64'
}
$OutputRoot = [System.IO.Path]::GetFullPath($OutputRoot)
$PdfiumRuntime = [System.IO.Path]::GetFullPath($PdfiumRuntime)
$packageName = 'freader-minimal-win-x64'
$zipPath = Join-Path $OutputRoot ($packageName + '.zip')
$hashPath = $zipPath + '.sha256'
$utf8NoBom = New-Object System.Text.UTF8Encoding($false)

if ($env:PROCESSOR_ARCHITECTURE -ne 'AMD64') {
    throw "当前进程不是 Windows x64（PROCESSOR_ARCHITECTURE=$($env:PROCESSOR_ARCHITECTURE)）。"
}

$requiredRuntime = @(
    'bin\pdfium.dll',
    'LICENSE',
    'VERSION',
    'revinfo.json',
    'licenses\pdfium.txt'
)
foreach ($relative in $requiredRuntime) {
    $candidate = Join-Path $PdfiumRuntime $relative
    if (-not (Test-Path -LiteralPath $candidate -PathType Leaf)) {
        throw "PDFium 运行库缺少文件：$candidate"
    }
}
$fuiRoot = [System.IO.Path]::GetFullPath((Join-Path $repo '..\fui'))
$requiredFui = @('LICENSE', 'NOTICE', 'TRADEMARKS.md')
foreach ($name in $requiredFui) {
    $candidate = Join-Path $fuiRoot $name
    if (-not (Test-Path -LiteralPath $candidate -PathType Leaf)) {
        throw "FUI 声明缺少文件：$candidate"
    }
}
foreach ($name in @('LICENSE', 'NOTICE', 'packaging\windows\README.txt', 'packaging\windows\START-HERE.cmd', 'packaging\windows\demo.pdf')) {
    $candidate = Join-Path $repo $name
    if (-not (Test-Path -LiteralPath $candidate -PathType Leaf)) {
        throw "打包所需文件不存在：$candidate"
    }
}

if (-not $NoBuild) {
    Write-Host '正在构建 freader-app release…'
    & cargo build --manifest-path $manifest -p freader-app --release --locked --offline
    if ($LASTEXITCODE -ne 0) {
        throw "cargo build 失败，退出码 $LASTEXITCODE"
    }
}

$metadataLines = & cargo metadata --manifest-path $manifest --format-version 1 --no-deps --offline --locked
if ($LASTEXITCODE -ne 0) {
    throw "cargo metadata 失败，退出码 $LASTEXITCODE"
}
$metadata = ($metadataLines -join "`n") | ConvertFrom-Json
$appPackage = $metadata.packages | Where-Object { $_.name -eq 'freader-app' } | Select-Object -First 1
if ($null -eq $appPackage) {
    throw 'cargo metadata 中没有 freader-app。'
}
$version = [string]$appPackage.version
$exePath = Join-Path $repo 'target\release\freader.exe'
if (-not (Test-Path -LiteralPath $exePath -PathType Leaf)) {
    throw "找不到 release 主程序：$exePath"
}

$versionLines = Get-Content -LiteralPath (Join-Path $PdfiumRuntime 'VERSION') -Encoding ASCII
$parts = @{}
foreach ($line in $versionLines) {
    if ($line -match '^(MAJOR|MINOR|BUILD|PATCH)=(.*)$') {
        $parts[$Matches[1]] = $Matches[2].Trim()
    }
}
foreach ($key in @('MAJOR', 'MINOR', 'BUILD', 'PATCH')) {
    if (-not $parts.ContainsKey($key)) {
        throw "PDFium VERSION 缺少 $key"
    }
}
$pdfiumVersion = '{0}.{1}.{2}.{3}' -f $parts['MAJOR'], $parts['MINOR'], $parts['BUILD'], $parts['PATCH']
$builtAt = Get-Date -Format 'yyyy-MM-dd HH:mm:ss zzz'

$gitHead = 'unknown'
$gitState = 'unknown'
$previousErrorAction = $ErrorActionPreference
$ErrorActionPreference = 'Continue'
try {
    $headText = & git -C $repo rev-parse --short HEAD 2>$null
    if ($LASTEXITCODE -eq 0 -and $headText) {
        $gitHead = ([string]$headText | Select-Object -First 1).Trim()
    }
    $statusText = & git -C $repo status --porcelain 2>$null
    if ($LASTEXITCODE -eq 0) {
        $gitState = if (@($statusText | Where-Object { $_ }).Count -gt 0) { 'dirty' } else { 'clean' }
    }
} finally {
    $ErrorActionPreference = $previousErrorAction
}

$rustcVersion = 'unknown'
if (Get-Command rustc -ErrorAction SilentlyContinue) {
    $rustcVersion = ([string](& rustc --version | Select-Object -First 1)).Trim()
}
$pdfiumRuntimeHash = (Get-FileHash -LiteralPath (Join-Path $PdfiumRuntime 'bin\pdfium.dll') -Algorithm SHA256).Hash.ToLowerInvariant()
$exeHash = (Get-FileHash -LiteralPath $exePath -Algorithm SHA256).Hash.ToLowerInvariant()

if (-not (Test-Path -LiteralPath $OutputRoot -PathType Container)) {
    New-Item -ItemType Directory -Path $OutputRoot -Force | Out-Null
}
$stagingRoot = Join-Path $OutputRoot ('.build-' + [guid]::NewGuid().ToString('N'))
$stagingPackage = Join-Path $stagingRoot $packageName
$stagingZip = Join-Path $OutputRoot ('.freader-' + [guid]::NewGuid().ToString('N') + '.zip')
$finalDirectory = Join-Path $OutputRoot $packageName

try {
    New-Item -ItemType Directory -Path $stagingPackage -Force | Out-Null
    New-Item -ItemType Directory -Path (Join-Path $stagingPackage 'licenses\fui') -Force | Out-Null
    New-Item -ItemType Directory -Path (Join-Path $stagingPackage 'licenses\pdfium\licenses') -Force | Out-Null

    Copy-Item -LiteralPath $exePath -Destination (Join-Path $stagingPackage 'freader.exe') -Force
    Copy-Item -LiteralPath (Join-Path $PdfiumRuntime 'bin\pdfium.dll') -Destination (Join-Path $stagingPackage 'pdfium.dll') -Force
    Copy-Item -LiteralPath (Join-Path $repo 'packaging\windows\demo.pdf') -Destination (Join-Path $stagingPackage 'demo.pdf') -Force
    Copy-Item -LiteralPath (Join-Path $repo 'LICENSE') -Destination (Join-Path $stagingPackage 'LICENSE') -Force
    Copy-Item -LiteralPath (Join-Path $repo 'NOTICE') -Destination (Join-Path $stagingPackage 'NOTICE') -Force
    Copy-Item -LiteralPath (Join-Path $repo 'packaging\windows\START-HERE.cmd') -Destination (Join-Path $stagingPackage 'START-HERE.cmd') -Force
    foreach ($name in $requiredFui) {
        Copy-Item -LiteralPath (Join-Path $fuiRoot $name) -Destination (Join-Path $stagingPackage ('licenses\fui\' + $name)) -Force
    }
    Copy-Item -LiteralPath (Join-Path $PdfiumRuntime 'LICENSE') -Destination (Join-Path $stagingPackage 'licenses\pdfium\LICENSE') -Force
    Copy-Item -LiteralPath (Join-Path $PdfiumRuntime 'VERSION') -Destination (Join-Path $stagingPackage 'licenses\pdfium\VERSION') -Force
    Copy-Item -LiteralPath (Join-Path $PdfiumRuntime 'revinfo.json') -Destination (Join-Path $stagingPackage 'licenses\pdfium\revinfo.json') -Force
    Copy-Item -Path (Join-Path $PdfiumRuntime 'licenses\*') -Destination (Join-Path $stagingPackage 'licenses\pdfium\licenses') -Recurse -Force

    $readme = [System.IO.File]::ReadAllText((Join-Path $repo 'packaging\windows\README.txt'), [System.Text.Encoding]::UTF8)
    $readme = $readme.Replace('{{VERSION}}', $version).Replace('{{BUILT_AT}}', $builtAt)
    $readme = $readme.Replace('{{SOURCE_HEAD}}', $gitHead).Replace('{{PDFIUM_VERSION}}', $pdfiumVersion)
    [System.IO.File]::WriteAllText((Join-Path $stagingPackage 'README.txt'), $readme, $utf8NoBom)

    $startSource = [System.IO.File]::ReadAllText((Join-Path $repo 'packaging\windows\START-HERE.cmd'), [System.Text.Encoding]::ASCII)
    $startText = ($startSource -replace "`r?`n", "`r`n")
    [System.IO.File]::WriteAllText((Join-Path $stagingPackage 'START-HERE.cmd'), $startText, [System.Text.Encoding]::ASCII)

    $buildInfo = @(
        'format=1'
        "package=$packageName"
        "version=$version"
        "target=windows-x64"
        "built_at=$builtAt"
        "source_commit=$gitHead"
        "source_state=$gitState"
        "rustc=$rustcVersion"
        "pdfium_version=$pdfiumVersion"
        "pdfium_source=bblanchon/pdfium-binaries chromium/8230"
        "freader_exe_sha256=$exeHash"
        "pdfium_dll_sha256=$pdfiumRuntimeHash"
    )
    [System.IO.File]::WriteAllText((Join-Path $stagingPackage 'BUILD-INFO.txt'), ($buildInfo -join "`r`n") + "`r`n", $utf8NoBom)

    $fileLines = New-Object System.Collections.Generic.List[string]
    foreach ($file in (Get-ChildItem -LiteralPath $stagingPackage -Recurse -File | Sort-Object FullName)) {
        if ($file.Name -eq 'SHA256SUMS.txt') {
            continue
        }
        $relative = $file.FullName.Substring($stagingPackage.Length + 1).Replace('\', '/')
        $fileHash = (Get-FileHash -LiteralPath $file.FullName -Algorithm SHA256).Hash.ToLowerInvariant()
        $fileLines.Add(('{0}  {1}' -f $fileHash, $relative))
    }
    [System.IO.File]::WriteAllText((Join-Path $stagingPackage 'SHA256SUMS.txt'), ($fileLines -join "`n") + "`n", $utf8NoBom)

    Add-Type -AssemblyName System.IO.Compression
    Add-Type -AssemblyName System.IO.Compression.FileSystem
    $zipStream = [System.IO.File]::Open($stagingZip, [System.IO.FileMode]::CreateNew)
    try {
        $zipWriter = New-Object System.IO.Compression.ZipArchive($zipStream, [System.IO.Compression.ZipArchiveMode]::Create)
        try {
            foreach ($file in (Get-ChildItem -LiteralPath $stagingRoot -Recurse -File | Sort-Object FullName)) {
                $relative = $file.FullName.Substring($stagingRoot.Length + 1).Replace('\', '/')
                $entry = $zipWriter.CreateEntry($relative, [System.IO.Compression.CompressionLevel]::Optimal)
                $entry.LastWriteTime = $file.LastWriteTime
                $inputStream = [System.IO.File]::OpenRead($file.FullName)
                try {
                    $outputStream = $entry.Open()
                    try {
                        $inputStream.CopyTo($outputStream)
                    } finally {
                        $outputStream.Dispose()
                    }
                } finally {
                    $inputStream.Dispose()
                }
            }
        } finally {
            $zipWriter.Dispose()
        }
    } finally {
        $zipStream.Dispose()
    }
    $archive = [System.IO.Compression.ZipFile]::OpenRead($stagingZip)
    try {
        $entryNames = @($archive.Entries | ForEach-Object { $_.FullName })
        $requiredEntries = @(
            "$packageName/freader.exe",
            "$packageName/pdfium.dll",
            "$packageName/README.txt",
            "$packageName/NOTICE",
            "$packageName/licenses/pdfium/licenses/pdfium.txt",
            "$packageName/licenses/fui/NOTICE"
        )
        foreach ($entry in $requiredEntries) {
            if ($entryNames -notcontains $entry) {
                throw "压缩包缺少条目：$entry"
            }
        }
    } finally {
        $archive.Dispose()
    }

    foreach ($target in @($finalDirectory, $zipPath, $hashPath)) {
        if (Test-Path -LiteralPath $target) {
            Remove-Item -LiteralPath $target -Recurse -Force
        }
    }
    Move-Item -LiteralPath $stagingPackage -Destination $finalDirectory
    Move-Item -LiteralPath $stagingZip -Destination $zipPath
    $zipHash = (Get-FileHash -LiteralPath $zipPath -Algorithm SHA256).Hash.ToLowerInvariant()
    [System.IO.File]::WriteAllText($hashPath, ('{0}  {1}' -f $zipHash, [System.IO.Path]::GetFileName($zipPath)) + "`n", $utf8NoBom)

    [pscustomobject]@{
        PackageDirectory = $finalDirectory
        ZipPath = $zipPath
        ZipSha256 = $zipHash
        Version = $version
        SourceCommit = $gitHead
        SourceState = $gitState
    } | Format-List
} finally {
    if (Test-Path -LiteralPath $stagingRoot) {
        Remove-Item -LiteralPath $stagingRoot -Recurse -Force
    }
    if (Test-Path -LiteralPath $stagingZip) {
        Remove-Item -LiteralPath $stagingZip -Force
    }
}
