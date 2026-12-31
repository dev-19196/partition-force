<#
.SYNOPSIS
  Build phần đã thay đổi rồi mở PartitionForge. Chạy nhanh: bấm đúp run.cmd ở thư mục gốc.

.DESCRIPTION
  - Lõi Rust chỉ build lại khi mã trong core\ mới hơn pforge_core.dll; chưa đổi thì không cần cài Rust.
  - Dùng Rust có sẵn trên máy nếu build được (toolchain GNU, hoặc MSVC kèm Visual C++).
    Không có thì chạy -SetupRust một lần: cài bộ Rust riêng vào .toolchain\ (khoảng 1,7 GB),
    không đụng tới Rust hay Visual Studio của máy. Gỡ bằng cách xóa thư mục đó.
  - App cần quyền Administrator nên Windows có thể hỏi UAC khi mở.

.EXAMPLE
  .\run.cmd               # build nếu cần rồi mở app
  .\run.cmd -Test         # chạy test lõi Rust trên disk image giả (không đụng disk thật)
  .\run.cmd -BuildOnly    # chỉ build
  .\run.cmd -SetupRust    # cài bộ Rust riêng, sau đó build và mở app
  .\run.cmd -Release      # test, build rồi đóng gói bản cho người dùng tải vào dist\
#>
param(
    [switch] $Test,
    [switch] $BuildOnly,
    [switch] $SetupRust,
    [switch] $Release,
    [string] $ToolchainDir
)

$ErrorActionPreference = 'Stop'
$root = Split-Path $PSScriptRoot -Parent
$core = Join-Path $root 'core'
$dll = Join-Path $core 'target\release\pforge_core.dll'
$exe = Join-Path $root 'ui\PartitionForge.App\bin\Release\net8.0-windows\PartitionForge.exe'
if (-not $ToolchainDir) { $ToolchainDir = Join-Path $root '.toolchain' }
$gnu = 'stable-x86_64-pc-windows-gnu'

function Write-Step([string] $text) { Write-Host "==> $text" -ForegroundColor Cyan }

# Chạy lệnh ngoài để hỏi thông tin; lỗi thì trả về $null thay vì dừng script
function Get-NativeOutput([string] $command, [string[]] $arguments) {
    if (-not (Get-Command $command -ErrorAction SilentlyContinue)) { return $null }
    $ErrorActionPreference = 'Continue'
    $output = & $command @arguments 2>$null
    if ($LASTEXITCODE -ne 0) { return $null }
    return $output
}

function Assert-Success([string] $what) {
    if ($LASTEXITCODE -ne 0) { throw "$what thất bại (mã $LASTEXITCODE). Xem lỗi ở phía trên." }
}

function Use-LocalRust {
    $env:RUSTUP_HOME = Join-Path $ToolchainDir 'rustup'
    $env:CARGO_HOME = Join-Path $ToolchainDir 'cargo'
    $env:RUSTUP_TOOLCHAIN = $gnu
    $env:PATH = (Join-Path $ToolchainDir 'bin') + ';' + $env:PATH
}

function Install-LocalRust {
    if (-not (Get-Command rustup -ErrorAction SilentlyContinue)) {
        throw 'Chưa có rustup. Cài từ https://rustup.rs rồi chạy lại run.cmd -SetupRust.'
    }
    Write-Step "Cài Rust (GNU) vào $ToolchainDir"
    foreach ($name in 'rustup', 'cargo', 'bin') {
        New-Item -ItemType Directory -Force (Join-Path $ToolchainDir $name) | Out-Null
    }
    Use-LocalRust
    rustup toolchain install $gnu --profile minimal --component llvm-tools --no-self-update
    Assert-Success 'Cài Rust'

    # Toolchain GNU cần dlltool, nhưng bản đi kèm lại cần as.exe mà Rust không phát hành.
    # llvm-ar (component llvm-tools) hoạt động như dlltool khi mang tên dlltool.exe.
    $ar = Join-Path $env:RUSTUP_HOME "toolchains\$gnu\lib\rustlib\x86_64-pc-windows-gnu\bin\llvm-ar.exe"
    Copy-Item $ar (Join-Path $ToolchainDir 'bin\dlltool.exe') -Force
}

function Test-Msvc {
    $vswhere = Join-Path ${env:ProgramFiles(x86)} 'Microsoft Visual Studio\Installer\vswhere.exe'
    if (-not (Test-Path $vswhere)) { return $false }
    return [bool](Get-NativeOutput $vswhere @('-products', '*', '-latest', '-property', 'installationPath',
            '-requires', 'Microsoft.VisualStudio.Component.VC.Tools.x86.x64'))
}

# Chuẩn bị cargo dùng được, hoặc dừng với hướng dẫn cụ thể
function Initialize-Rust {
    if ($SetupRust) { Install-LocalRust; return }
    if (Test-Path (Join-Path $ToolchainDir 'bin\dlltool.exe')) { Use-LocalRust; return }

    $rustInfo = Get-NativeOutput 'rustc' @('-vV')
    $hasCargo = Get-NativeOutput 'cargo' @('--version')
    if ($rustInfo -and $hasCargo) {
        if ($rustInfo -match '^host: .*-gnu') { return }
        if (Test-Msvc) { return }
        $reason = 'Rust trên máy dùng MSVC nhưng Visual Studio chưa có "Desktop development with C++".'
    }
    else { $reason = 'Rust trên máy chưa cài hoặc cài dở (rustc/cargo không chạy được).' }
    throw "$reason`nChạy một lần: .\run.cmd -SetupRust  (cài bộ Rust riêng, khoảng 1,7 GB, vào $ToolchainDir)"
}

function Test-CoreOutdated {
    if (-not (Test-Path $dll)) { return $true }
    $built = (Get-Item $dll).LastWriteTimeUtc
    $sources = @(Get-ChildItem (Join-Path $core 'src') -Recurse -File) +
               @(Get-Item (Join-Path $core 'Cargo.toml'), (Join-Path $core 'Cargo.lock'))
    return [bool]($sources | Where-Object { $_.LastWriteTimeUtc -gt $built })
}

function Assert-DotNet {
    if (-not ((Get-NativeOutput 'dotnet' @('--list-sdks')) -match '^([89]|[1-9]\d)\.')) {
        throw 'Cần .NET SDK 8 trở lên: https://dotnet.microsoft.com/download/dotnet/8.0'
    }
    if (-not ((Get-NativeOutput 'dotnet' @('--list-runtimes')) -match '^Microsoft\.WindowsDesktop\.App 8\.')) {
        throw 'Cần .NET 8 Desktop Runtime: https://dotnet.microsoft.com/download/dotnet/8.0'
    }
}

if ($Release) {
    & (Join-Path $PSScriptRoot 'release.ps1') -SetupRust:$SetupRust
    exit $LASTEXITCODE
}

try {
    if ($Test) {
        Initialize-Rust
        Write-Step 'Chạy test lõi Rust (trên disk image giả)'
        Push-Location $core
        try { cargo test --locked } finally { Pop-Location }
        Assert-Success 'Test'
        return
    }

    # App đang mở thì khóa file exe/dll. Không tự tắt: app có thể đang ghi disk.
    if (Get-Process PartitionForge -ErrorAction SilentlyContinue | Where-Object { -not $_.Path -or $_.Path -eq $exe }) {
        throw 'PartitionForge đang mở. Chờ thao tác (nếu có) chạy xong, đóng app rồi chạy lại.'
    }

    Assert-DotNet
    if ($SetupRust -or (Test-CoreOutdated)) {
        Initialize-Rust
        Write-Step 'Build lõi Rust'
        Push-Location $core
        try { cargo build --release --locked } finally { Pop-Location }
        Assert-Success 'Build lõi Rust'
    }

    Write-Step 'Build giao diện'
    dotnet build (Join-Path $root 'PartitionForge.sln') -c Release -nologo -v quiet -p:SkipRust=true
    Assert-Success 'Build giao diện'

    if ($BuildOnly) { Write-Step "Xong: $exe"; return }
    Write-Step 'Mở PartitionForge'
    Start-Process $exe -WorkingDirectory (Split-Path $exe)
}
catch {
    Write-Host "`n$($_.Exception.Message)" -ForegroundColor Red
    exit 1
}
