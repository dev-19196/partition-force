<#
.SYNOPSIS
  Đóng gói bản phát hành: dist\PartitionForge-<phiên bản>-win-x64.zip kèm file .sha256.

.DESCRIPTION
  Người dùng giải nén rồi chạy PartitionForge.exe, không cần cài .NET hay Rust.
  Số phiên bản lấy từ <Version> trong PartitionForge.App.csproj.
  Không kèm WinPE vì đó là phần mềm của Microsoft: người dùng cài ADK rồi tự dựng bằng build-winpe.cmd.

.EXAMPLE
  .\run.cmd -Release                       # test, build rồi đóng gói
  .\scripts\release.ps1 -Tag v0.1.0        # như trên, dừng nếu tag không khớp phiên bản (GitHub Actions dùng)
#>
param(
    [string] $Tag,
    [switch] $SetupRust,
    [switch] $SkipTest
)

$ErrorActionPreference = 'Stop'
$root = Split-Path $PSScriptRoot -Parent
$run = Join-Path $PSScriptRoot 'run.ps1'
$project = Join-Path $root 'ui\PartitionForge.App\PartitionForge.App.csproj'
$release = Join-Path $root 'core\target\release'

function Write-Step([string] $text) { Write-Host "==> $text" -ForegroundColor Cyan }

function Invoke-Run([hashtable] $options, [string] $what) {
    $global:LASTEXITCODE = 0
    & $run @options
    if ($LASTEXITCODE -ne 0) { throw "$what thất bại (mã $LASTEXITCODE)." }
}

try {
    $xml = New-Object Xml.XmlDocument
    $xml.Load($project)
    $version = $xml.SelectSingleNode('//Version').InnerText
    if ($version -notmatch '^\d+\.\d+\.\d+$') { throw "Phiên bản trong $project không hợp lệ: '$version'" }
    if ($Tag -and $Tag -ne "v$version") { throw "Tag $Tag không khớp phiên bản $version trong csproj." }

    Invoke-Run @{ BuildOnly = $true; SetupRust = $SetupRust } 'Build'
    if (-not $SkipTest) { Invoke-Run @{ Test = $true } 'Test' }

    $name = "PartitionForge-$version-win-x64"
    $dist = Join-Path $root 'dist'
    $folder = Join-Path $dist $name
    $zip = Join-Path $dist "$name.zip"
    foreach ($old in $folder, $zip, "$zip.sha256") {
        if (Test-Path -LiteralPath $old) { Remove-Item -LiteralPath $old -Recurse -Force }
    }

    Write-Step "Đóng gói $name"
    # Một file exe kèm sẵn .NET. Thư viện native để cạnh exe thay vì tự bung ra %TEMP%: app chạy quyền Administrator,
    # không được nạp dll từ nơi mà chương trình thường ghi vào được
    dotnet publish $project -c Release -r win-x64 --self-contained true -o $folder -nologo -v quiet `
        -p:SkipRust=true -p:PublishSingleFile=true -p:DebugType=none
    if ($LASTEXITCODE -ne 0) { throw "dotnet publish thất bại (mã $LASTEXITCODE)." }

    Copy-Item (Join-Path $release 'pforge.exe') $folder
    $winpe = Join-Path $folder 'scripts\winpe'
    New-Item -ItemType Directory -Force $winpe | Out-Null
    Copy-Item (Join-Path $PSScriptRoot 'winpe\*') $winpe
    $guide = [IO.File]::ReadAllText((Join-Path $PSScriptRoot 'release\HUONG-DAN.txt')).Replace('{VERSION}', $version)
    # Notepad của Windows 10 cũ cần CRLF và BOM để hiện đúng tiếng Việt
    [IO.File]::WriteAllText((Join-Path $folder 'HUONG-DAN.txt'), ($guide -replace '\r?\n', "`r`n"), (New-Object Text.UTF8Encoding $true))

    foreach ($file in 'PartitionForge.exe', 'pforge_core.dll', 'pforge.exe', 'HUONG-DAN.txt',
        'scripts\winpe\build-winpe.cmd', 'scripts\winpe\build-winpe.ps1', 'scripts\winpe\run-plan.ps1') {
        if (-not (Test-Path -LiteralPath (Join-Path $folder $file))) { throw "Gói thiếu $file" }
    }

    # Không dùng Compress-Archive: PowerShell 5.1 ghi tên file bằng dấu \, trái chuẩn zip nên có trình giải nén hiểu sai
    Add-Type -AssemblyName System.IO.Compression, System.IO.Compression.FileSystem
    $archive = [IO.Compression.ZipFile]::Open($zip, 'Create')
    try {
        foreach ($file in Get-ChildItem -LiteralPath $folder -Recurse -File) {
            $entry = $file.FullName.Substring($dist.Length + 1).Replace('\', '/')
            [void][IO.Compression.ZipFileExtensions]::CreateEntryFromFile($archive, $file.FullName, $entry, 'Optimal')
        }
    }
    finally { $archive.Dispose() }
    $hash = (Get-FileHash -LiteralPath $zip -Algorithm SHA256).Hash.ToLowerInvariant()
    [IO.File]::WriteAllText("$zip.sha256", "$hash  $name.zip`n")

    Write-Step ('Xong: {0} ({1:N0} MB)' -f $zip, ((Get-Item -LiteralPath $zip).Length / 1MB))
    Write-Host "    SHA-256 $hash"
}
catch {
    Write-Host "`n$($_.Exception.Message)" -ForegroundColor Red
    exit 1
}
