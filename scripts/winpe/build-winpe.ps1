<#
.SYNOPSIS
  Dựng boot.wim (WinPE x64) cho chế độ PreOS của PartitionForge.

.DESCRIPTION
  Yêu cầu: Windows ADK + "Windows PE add-on for the ADK" (cùng phiên bản), PowerShell chạy quyền Administrator.
  Kết quả: <Out>\boot.wim và <Out>\boot.sdi — app dùng hai file này để tạo mục khởi động ramdisk.

  WinPE được thêm: WMI, NetFx, Scripting, PowerShell, StorageWMI (cmdlet Get-Partition, Resize-Partition…),
  cùng pforge.exe và run-plan.ps1. startnet.cmd tự chạy run-plan.ps1.

  Bấm chuột phải vào build-winpe.cmd → Run as administrator cũng được (không vướng chính sách chặn file .ps1).

.EXAMPLE
  .\build-winpe.ps1
  .\build-winpe.ps1 -UsbDrive E:
  .\build-winpe.ps1 -Pforge ..\..\core\target\release\pforge.exe -Out C:\PartitionForge\pe
#>
param(
    # Mặc định: pforge.exe ở thư mục gốc của bản tải về, hoặc bản vừa build từ mã nguồn
    [string] $Pforge = ('..\..\pforge.exe', '..\..\core\target\release\pforge.exe' |
            ForEach-Object { Join-Path $PSScriptRoot $_ } | Where-Object { Test-Path $_ } | Select-Object -First 1),
    [string] $Out = (Join-Path $env:SystemDrive 'PartitionForge\pe'),
    [string] $Adk,
    # Tùy chọn: ghi thêm WinPE ra USB (FAT32) làm đĩa cứu hộ, vd -UsbDrive E:
    [string] $UsbDrive
)

$ErrorActionPreference = 'Stop'

if (-not ([Security.Principal.WindowsPrincipal][Security.Principal.WindowsIdentity]::GetCurrent()).IsInRole(
        [Security.Principal.WindowsBuiltInRole]::Administrator)) {
    throw 'Cần chạy PowerShell với quyền Administrator.'
}

if (-not $Adk) {
    $root = (Get-ItemProperty 'HKLM:\SOFTWARE\WOW6432Node\Microsoft\Windows Kits\Installed Roots' -ErrorAction SilentlyContinue).KitsRoot10
    if (-not $root) { $root = "${env:ProgramFiles(x86)}\Windows Kits\10\" }
    $Adk = Join-Path $root 'Assessment and Deployment Kit'
}
$peRoot = Join-Path $Adk 'Windows Preinstallation Environment\amd64'
$ocs = Join-Path $peRoot 'WinPE_OCs'
$srcWim = Join-Path $peRoot 'en-us\winpe.wim'
$srcSdi = Join-Path $peRoot 'Media\Boot\boot.sdi'

foreach ($f in $srcWim, $srcSdi, $ocs) {
    if (-not (Test-Path $f)) { throw "Không thấy $f — cài Windows ADK + WinPE add-on trước." }
}
if (-not $Pforge) { throw 'Không thấy pforge.exe. Bản tải về phải được giải nén đủ; từ mã nguồn thì chạy run.cmd -BuildOnly trước.' }
$Pforge = (Resolve-Path $Pforge).Path
$runPlan = Join-Path $PSScriptRoot 'run-plan.ps1'

$work = Join-Path $env:TEMP 'pforge-winpe'
$mount = Join-Path $work 'mount'
$wim = Join-Path $work 'boot.wim'

if (Test-Path $mount) {
    # lần trước bị ngắt khi đang mount
    Dism /Unmount-Image /MountDir:$mount /Discard | Out-Null
}
Remove-Item $work -Recurse -Force -ErrorAction SilentlyContinue
New-Item -ItemType Directory $mount -Force | Out-Null
Copy-Item $srcWim $wim

function Invoke-Dism([string[]] $dismArgs) {
    & dism.exe @dismArgs
    if ($LASTEXITCODE -ne 0) { throw "DISM lỗi ($LASTEXITCODE): $($dismArgs -join ' ')" }
}

Invoke-Dism @('/Mount-Image', "/ImageFile:$wim", '/Index:1', "/MountDir:$mount")
try {
    # Thứ tự theo phụ thuộc: StorageWMI cần WMI, NetFx, Scripting, PowerShell
    foreach ($pkg in 'WinPE-WMI', 'WinPE-NetFx', 'WinPE-Scripting', 'WinPE-PowerShell', 'WinPE-StorageWMI') {
        Write-Host "+ $pkg" -ForegroundColor Cyan
        Invoke-Dism @('/Add-Package', "/Image:$mount", "/PackagePath:$(Join-Path $ocs "$pkg.cab")")
        $lang = Join-Path $ocs "en-us\$($pkg)_en-us.cab"
        if (Test-Path $lang) { Invoke-Dism @('/Add-Package', "/Image:$mount", "/PackagePath:$lang") }
    }

    Copy-Item $Pforge (Join-Path $mount 'Windows\System32\pforge.exe') -Force
    New-Item -ItemType Directory (Join-Path $mount 'PartitionForge') -Force | Out-Null
    Copy-Item $runPlan (Join-Path $mount 'PartitionForge\run-plan.ps1') -Force
    # Bước gộp partition cần robocopy (WinPE thường có sẵn)
    if (-not (Test-Path (Join-Path $mount 'Windows\System32\robocopy.exe'))) {
        Copy-Item (Join-Path $env:SystemRoot 'System32\robocopy.exe') (Join-Path $mount 'Windows\System32') -Force
    }

    @'
@echo off
wpeinit
chcp 65001 >nul
echo PartitionForge PreOS - dang khoi dong...
powershell -NoProfile -ExecutionPolicy Bypass -File X:\PartitionForge\run-plan.ps1
'@ | Set-Content (Join-Path $mount 'Windows\System32\startnet.cmd') -Encoding ASCII

    Invoke-Dism @('/Unmount-Image', "/MountDir:$mount", '/Commit')
}
catch {
    Dism /Unmount-Image /MountDir:$mount /Discard | Out-Null
    throw
}

New-Item -ItemType Directory $Out -Force | Out-Null
Copy-Item $wim (Join-Path $Out 'boot.wim') -Force
Copy-Item $srcSdi (Join-Path $Out 'boot.sdi') -Force
Write-Host "Xong: $Out\boot.wim, $Out\boot.sdi" -ForegroundColor Green

# USB cứu hộ (UEFI): nếu máy không boot lại được vào WinPE giữa chừng, boot USB này để tự resume.
if ($UsbDrive) {
    $usb = $UsbDrive.TrimEnd('\', ':') + ':'
    $vol = Get-Volume -DriveLetter $usb[0]
    if ($vol.FileSystem -ne 'FAT32') { throw "USB $usb phải format FAT32 (UEFI chỉ boot FAT32)." }
    Copy-Item (Join-Path $peRoot 'Media\*') "$usb\" -Recurse -Force
    New-Item -ItemType Directory "$usb\sources" -Force | Out-Null
    Copy-Item $wim "$usb\sources\boot.wim" -Force
    Write-Host "USB cứu hộ sẵn sàng: $usb (boot UEFI)" -ForegroundColor Green
}
Remove-Item $work -Recurse -Force -ErrorAction SilentlyContinue
