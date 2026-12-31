<#
.SYNOPSIS
  Tạo VHDX test (GPT, 3 partition NTFS có dữ liệu + checksum) để thử PartitionForge an toàn.
  Chạy PowerShell với quyền Administrator. Không cần Hyper-V (dùng diskpart).

.EXAMPLE
  .\new-test-vhd.ps1 -Path D:\pf-test.vhdx -SizeMB 4096
  .\new-test-vhd.ps1 -Path D:\pf-test.vhdx -Detach
  .\new-test-vhd.ps1 -Path D:\pf-test.vhdx -Verify
#>
param(
    [Parameter(Mandatory)] [string] $Path,
    [int] $SizeMB = 4096,
    [switch] $Detach,
    [switch] $Verify
)

$ErrorActionPreference = 'Stop'
$Path = [IO.Path]::GetFullPath($Path)
$manifest = "$Path.sha256.csv"

function Invoke-DiskPart([string[]] $lines) {
    $tmp = New-TemporaryFile
    Set-Content -Path $tmp -Value $lines -Encoding ASCII
    diskpart /s $tmp | Out-Host
    Remove-Item $tmp
    if ($LASTEXITCODE -ne 0) { throw "diskpart lỗi ($LASTEXITCODE)" }
}

if ($Detach) {
    Invoke-DiskPart @("select vdisk file=`"$Path`"", "detach vdisk")
    return
}

if ($Verify) {
    $bad = 0
    foreach ($row in Import-Csv $manifest) {
        $vol = Get-Volume -FileSystemLabel $row.Label -ErrorAction SilentlyContinue
        if (-not $vol) { Write-Warning "Không thấy volume '$($row.Label)'"; $bad++; continue }
        $file = Join-Path "$($vol.DriveLetter):\" $row.File
        $hash = (Get-FileHash $file -Algorithm SHA256).Hash
        if ($hash -ne $row.Hash) { Write-Warning "SAI: $file"; $bad++ } else { Write-Host "OK  $file" }
    }
    if ($bad) { throw "$bad file sai/thiếu" } else { Write-Host "Tất cả checksum khớp." -ForegroundColor Green }
    return
}

if (Test-Path $Path) { throw "$Path đã tồn tại" }

Invoke-DiskPart @(
    "create vdisk file=`"$Path`" maximum=$SizeMB type=expandable",
    "select vdisk file=`"$Path`"",
    "attach vdisk",
    "convert gpt",
    "create partition primary size=600",  "format fs=ntfs quick label=PF_A", "assign",
    "create partition primary size=800",  "format fs=ntfs quick label=PF_B", "assign",
    "create partition primary size=500",  "format fs=ntfs quick label=PF_C", "assign"
)

# Ghi dữ liệu ngẫu nhiên + lưu SHA256 để kiểm tra sau mỗi thao tác
$rows = @()
foreach ($label in 'PF_A', 'PF_B', 'PF_C') {
    $vol = Get-Volume -FileSystemLabel $label
    foreach ($i in 1..3) {
        $name = "data$i.bin"
        $file = "$($vol.DriveLetter):\$name"
        $bytes = New-Object byte[] (Get-Random -Minimum 8MB -Maximum 64MB)
        [Security.Cryptography.RandomNumberGenerator]::Create().GetBytes($bytes)
        [IO.File]::WriteAllBytes($file, $bytes)
        $rows += [pscustomobject]@{ Label = $label; File = $name; Hash = (Get-FileHash $file -Algorithm SHA256).Hash }
    }
}
$rows | Export-Csv $manifest -NoTypeInformation -Encoding UTF8
Write-Host "Đã tạo $Path, checksum lưu ở $manifest" -ForegroundColor Green
Write-Host "Sau khi thao tác bằng PartitionForge: .\new-test-vhd.ps1 -Path `"$Path`" -Verify"
