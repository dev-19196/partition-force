<#
  Chạy trong WinPE (startnet.cmd gọi). Thực thi plan.json do PartitionForge ghi ra.
  Thông báo trên console dùng tiếng Việt không dấu vì font console WinPE thiếu glyph.

  Bố trí:
    <ổ Windows>\PartitionForge\preos\plan.json   plan gốc (app ghi)
    <ổ Windows>\PartitionForge\preos\result.json kết quả (script ghi, app đọc sau khi về Windows)
    <work>\PartitionForge\work\                  plan copy + state.json + journal (volume KHÔNG bị ảnh hưởng)

  Chịu mất điện: state.json lưu bước kế tiếp; bước di chuyển và resize FAT có journal của pforge để resume;
  bước gộp và xóa sạch cả disk có file đánh dấu trong <work> để lần chạy sau biết đã làm tới đâu.
  Ký tự ổ: WinPE không dùng ký tự ổ của Windows, nên script sửa SYSTEM\MountedDevices trong registry của Windows đang tắt.
  BCD: app đặt WinPE làm mặc định → mất điện thì máy boot lại vào đây và tiếp tục.
#>
$ErrorActionPreference = 'Stop'
$pforge = 'X:\Windows\System32\pforge.exe'
$runLog = 'X:\PartitionForge\run.log'
Start-Transcript -Path $runLog -Append | Out-Null

function Say([string]$msg, [string]$color = 'Gray') {
    Write-Host ('[{0:HH:mm:ss}] {1}' -f (Get-Date), $msg) -ForegroundColor $color
}

# Chạy lệnh ngoài mà lỗi của nó không quan trọng. Không dùng "2>$null" trực tiếp: với ErrorActionPreference = Stop,
# PowerShell 5.1 coi dòng stderr bị chuyển hướng là lỗi và dừng cả script.
function Invoke-Quiet([scriptblock]$command) {
    $ErrorActionPreference = 'Continue'
    & $command 2>$null | Out-Null
}

# ---------- disk / partition ----------

function Norm-Id([string]$id) { ($id -replace '[{}\s]', '').ToUpperInvariant() }

function Get-DiskId($disk) {
    switch ([string]$disk.PartitionStyle) {
        'GPT' { return Norm-Id ([string]$disk.Guid) }
        'MBR' { return ('{0:X8}' -f [uint32]$disk.Signature) }
        default { return $null }
    }
}

function Find-Disk([string]$id) {
    $want = Norm-Id $id
    $d = Get-Disk | Where-Object { (Get-DiskId $_) -eq $want } | Select-Object -First 1
    if (-not $d) { throw "Khong tim thay disk $id" }
    $d
}

function Find-Partition($disk, [uint64]$offset) {
    Get-Partition -DiskNumber $disk.Number -ErrorAction SilentlyContinue |
        Where-Object { [uint64]$_.Offset -eq $offset } | Select-Object -First 1
}

function Need-Partition($disk, [uint64]$offset) {
    $p = Find-Partition $disk $offset
    if (-not $p) { throw ('Disk {0}: khong co partition tai {1:N0} MiB' -f $disk.Number, ($offset / 1MB)) }
    $p
}

function Has-Letter($obj) { $obj.DriveLetter -and [int][char]$obj.DriveLetter -ne 0 }

function Used-Letters { @(Get-Volume | Where-Object { Has-Letter $_ } | ForEach-Object { [char]$_.DriveLetter }) }

function Mount-All {
    # Gán ký tự cho mọi volume có file system (WinPE không tự gán cho ESP và một số partition)
    foreach ($p in Get-Partition) {
        if (Has-Letter $p) { continue }
        $v = $p | Get-Volume -ErrorAction SilentlyContinue
        if (-not $v -or -not $v.FileSystem) { continue }
        try { $p | Add-PartitionAccessPath -AssignDriveLetter -ErrorAction Stop } catch { }
    }
    # ESP trên máy UEFI: Add-PartitionAccessPath có thể bị từ chối → dùng mountvol /s
    if (-not (Find-OnVolumes 'EFI\Microsoft\Boot\BCD')) {
        $free = [char[]](83..90 + 68..82) | Where-Object { $_ -notin (Used-Letters) } | Select-Object -First 1
        if ($free) { Invoke-Quiet { mountvol "$($free):" /s } }
    }
}

function Find-OnVolumes([string]$relative) {
    foreach ($v in Get-Volume) {
        if (-not (Has-Letter $v) -or $v.DriveLetter -eq 'X') { continue }
        $path = '{0}:\{1}' -f $v.DriveLetter, $relative
        if (Test-Path -LiteralPath $path) { return $path }
    }
    $null
}

# ---------- ký tự ổ của Windows đang tắt ----------

# Giá trị trong SYSTEM\MountedDevices nhận diện một partition:
#   GPT = "DMIO:ID:" + GUID partition (16 byte)      MBR = signature disk (4 byte) + offset (8 byte)
function Get-MountKey($disk, [uint64]$offset) {
    if ([string]$disk.PartitionStyle -eq 'GPT') {
        $p = Need-Partition $disk $offset
        $key = [Text.Encoding]::ASCII.GetBytes('DMIO:ID:') + ([guid][string]$p.Guid).ToByteArray()
    }
    else { $key = [BitConverter]::GetBytes([uint32]$disk.Signature) + [BitConverter]::GetBytes($offset) }
    , [byte[]]$key
}

function Test-SameBytes($a, $b) { ($a -is [byte[]]) -and [BitConverter]::ToString($a) -eq [BitConverter]::ToString($b) }

function Find-SystemHive {
    $planFile = Find-OnVolumes 'PartitionForge\preos\plan.json'
    if (-not $planFile) { Mount-All; $planFile = Find-OnVolumes 'PartitionForge\preos\plan.json' }
    if (-not $planFile) { throw 'Khong tim thay o Windows de sua ky tu o' }
    '{0}\Windows\System32\config\SYSTEM' -f (Split-Path $planFile -Qualifier)
}

# Nạp một file registry (hive), chạy $action với khóa gốc của nó (ghi được), rồi đóng lại
function Use-Hive([string]$file, [scriptblock]$action) {
    if (-not (Test-Path -LiteralPath $file)) { throw "Khong thay file registry $file" }
    reg.exe load 'HKLM\PF_OFFLINE' $file | Out-Null
    if ($LASTEXITCODE -ne 0) { throw "Khong mo duoc registry $file (ma $LASTEXITCODE)" }
    try {
        $root = [Microsoft.Win32.Registry]::LocalMachine.OpenSubKey('PF_OFFLINE')
        try { & $action $root } finally { $root.Close() }
    }
    finally {
        for ($i = 0; $i -lt 10; $i++) {
            [gc]::Collect(); [gc]::WaitForPendingFinalizers()
            reg.exe unload 'HKLM\PF_OFFLINE' | Out-Null
            if ($LASTEXITCODE -eq 0) { break }
            Start-Sleep -Milliseconds 300
        }
        if ($LASTEXITCODE -ne 0) { throw "Khong dong duoc registry $file" }
    }
}

function Edit-MountedDevices([scriptblock]$edit) {
    Use-Hive (Find-SystemHive) {
        param($root)
        $key = [Microsoft.Win32.Registry]::LocalMachine.CreateSubKey('PF_OFFLINE\MountedDevices')
        try { & $edit $key } finally { $key.Close() }
    }
}

# Gán ký tự ổ ($letter rỗng = không có ký tự). Có hiệu lực khi Windows khởi động.
function Set-OfflineLetter($disk, [uint64]$offset, [string]$letter) {
    $id = Get-MountKey $disk $offset
    Edit-MountedDevices {
        param($key)
        foreach ($name in $key.GetValueNames()) {
            # '\DosDevices\X:' = ký tự; '#{guid}' = đánh dấu "không có ký tự"
            if (($name -like '\DosDevices\*' -or $name -like '#*') -and (Test-SameBytes $key.GetValue($name) $id)) {
                $key.DeleteValue($name)
            }
        }
        $name = if ($letter) { '\DosDevices\{0}:' -f $letter.ToUpperInvariant() } else { '#{{{0}}}' -f [guid]::NewGuid() }
        $key.SetValue($name, $id, [Microsoft.Win32.RegistryValueKind]::Binary)
    }
}

# MBR nhận diện volume theo offset: partition đã dời thì ánh xạ cũ trỏ vào khoảng không → chuyển sang offset mới.
# GPT nhận diện theo GUID, không cần sửa. Chạy lại nhiều lần cũng được.
function Update-MovedLetter($disk, [uint64]$old, [uint64]$new) {
    if ([string]$disk.PartitionStyle -ne 'MBR') { return }
    $oldId = Get-MountKey $disk $old
    $newId = Get-MountKey $disk $new
    Edit-MountedDevices {
        param($key)
        $names = @($key.GetValueNames() | Where-Object { Test-SameBytes $key.GetValue($_) $oldId })
        if (-not $names) { return }
        foreach ($name in $key.GetValueNames()) {
            if (Test-SameBytes $key.GetValue($name) $newId) { $key.DeleteValue($name) }
        }
        foreach ($name in $names) { $key.SetValue($name, $newId, [Microsoft.Win32.RegistryValueKind]::Binary) }
    }
}

# ---------- BCD: mục khởi động của Windows ----------

# Trên disk MBR, "partition=C:" trong BCD thực chất là offset + signature disk. Dời partition mà không sửa BCD thì máy báo
# "Windows failed to start" (0xc0000225). Disk GPT dùng GUID partition nên không cần sửa.
# Chỉ SYSTEM ghi được vào kho BCD; script này chạy bằng SYSTEM vì startnet.cmd gọi nó.
# Bố trí nhị phân: offset (8 byte), đệm 0 (8), loại ổ (4), kiểu bảng = 1 (4), signature (4). Có thể nằm lồng trong một
# thiết bị khác, vd ramdisk=[C:]\Recovery\...\Winre.wim, nên phải tìm trong toàn bộ giá trị.
function Get-BcdPattern([uint32]$signature, [uint64]$offset) {
    [BitConverter]::ToString([BitConverter]::GetBytes($offset)) +
    '(?<rest>-(?:00-){8}(?:..-){4}01-00-00-00-' + [BitConverter]::ToString([BitConverter]::GetBytes($signature)) + ')'
}

# Đếm (và nếu $write: sửa) các thiết bị trong một kho BCD. Trả về số mục còn trỏ vị trí cũ / đã trỏ vị trí mới lúc đọc.
function Edit-BcdStore([string]$store, [uint32]$signature, [uint64]$old, [uint64]$new, [bool]$write) {
    $count = @{ old = 0; new = 0 }
    $oldPattern = Get-BcdPattern $signature $old
    $newPattern = Get-BcdPattern $signature $new
    $newHex = [BitConverter]::ToString([BitConverter]::GetBytes($new))
    Use-Hive $store {
        param($root)
        $objects = $root.OpenSubKey('Objects')
        if (-not $objects) { return }
        foreach ($object in $objects.GetSubKeyNames()) {
            $elements = $objects.OpenSubKey("$object\Elements")
            if (-not $elements) { continue }
            foreach ($element in $elements.GetSubKeyNames()) {
                $data = [Microsoft.Win32.Registry]::GetValue("$($elements.Name)\$element", 'Element', $null)
                if ($data -isnot [byte[]]) { continue }
                $text = [BitConverter]::ToString($data)
                if ($text -match $newPattern) { $count.new++ }
                if ($text -notmatch $oldPattern) { continue }
                $count.old++
                if (-not $write) { continue }
                $fixed = [regex]::Replace($text, $oldPattern, { param($m) $newHex + $m.Groups['rest'].Value })
                $bytes = [byte[]]($fixed -split '-' | ForEach-Object { [Convert]::ToByte($_, 16) })
                [Microsoft.Win32.Registry]::SetValue("$($elements.Name)\$element", 'Element', $bytes, [Microsoft.Win32.RegistryValueKind]::Binary)
            }
            $elements.Close()
        }
        $objects.Close()
    }
    $count
}

function Find-BcdStores {
    foreach ($v in Get-Volume) {
        if (-not (Has-Letter $v) -or $v.DriveLetter -eq 'X') { continue }
        foreach ($relative in 'Boot\BCD', 'EFI\Microsoft\Boot\BCD') {
            $path = '{0}:\{1}' -f $v.DriveLetter, $relative
            if (Test-Path -LiteralPath $path) { $path }
        }
    }
}

# Sửa mọi mục khởi động trỏ tới partition vừa dời. Chạy lại nhiều lần cũng được.
function Update-MovedBcd($disk, [uint64]$old, [uint64]$new) {
    if ([string]$disk.PartitionStyle -ne 'MBR') { return }
    $signature = [uint32]$disk.Signature
    $pointing = 0
    foreach ($store in @(Find-BcdStores)) {
        $found = Edit-BcdStore $store $signature $old $new $false
        $pointing += $found.new
        if ($found.old -eq 0) { continue }
        Copy-Item -LiteralPath $store -Destination "$store.pforge" -Force   # để khôi phục tay nếu cần
        [void](Edit-BcdStore $store $signature $old $new $true)
        $after = Edit-BcdStore $store $signature $old $new $false
        if ($after.old -ne 0) { throw "Khong sua duoc BCD $store" }
        $pointing += $found.old
        Say "  da sua $($found.old) muc trong BCD $store" Green
    }

    # Ổ Windows mà không mục khởi động nào trỏ tới → khởi động lại là hỏng: dừng ở đây để người dùng sửa
    $p = Find-Partition $disk $new
    if ($pointing -gt 0 -or -not $p -or -not ($p | Get-Volume -ErrorAction SilentlyContinue).FileSystem) { return }
    $letter = Need-Letter $p
    if (Test-Path -LiteralPath "$($letter):\Windows\System32\winload.exe") {
        throw "Da doi o Windows nhung khong thay muc khoi dong nao tro toi no. Chay: bcdboot $($letter):\Windows /s <o System Reserved>: /f BIOS"
    }
}

# ---------- chọn volume làm việc ----------

function Get-AffectedRanges($plan) {
    foreach ($s in $plan.steps) {
        # Bước trên disk có id mới (sau clone) chưa tồn tại lúc này → vùng đã được bước clone bao trùm
        $want = Norm-Id $s.diskId
        $disk = Get-Disk | Where-Object { (Get-DiskId $_) -eq $want } | Select-Object -First 1
        if (-not $disk) { continue }
        $off = [uint64]$s.offset
        $cur = Find-Partition $disk $off
        $curSize = if ($cur) { [uint64]$cur.Size } else { [uint64]0 }
        $size = [math]::Max([uint64]$s.size, $curSize)
        switch ($s.kind) {
            'move' {
                $new = [uint64]$s.newOffset
                $lo = [math]::Min($off, $new); $hi = [math]::Max($off, $new) + $size
            }
            default { $lo = $off; $hi = $off + [math]::Max($size, [uint64]1) }
        }
        [pscustomobject]@{ DiskId = Get-DiskId $disk; Lo = [uint64]$lo; Hi = [uint64]$hi }
    }
}

function Select-WorkVolume($plan) {
    $affected = @(Get-AffectedRanges $plan)
    $candidates = foreach ($v in Get-Volume) {
        if (-not (Has-Letter $v) -or $v.DriveLetter -eq 'X') { continue }
        if ($v.FileSystem -notin 'NTFS', 'FAT32', 'FAT', 'exFAT') { continue }
        if ($v.SizeRemaining -lt 48MB) { continue }
        $p = Get-Partition -DriveLetter $v.DriveLetter -ErrorAction SilentlyContinue
        if (-not $p) { continue }
        $id = Get-DiskId (Get-Disk -Number $p.DiskNumber)
        $lo = [uint64]$p.Offset; $hi = $lo + [uint64]$p.Size
        $hit = $affected | Where-Object { $_.DiskId -eq $id -and $lo -lt $_.Hi -and $_.Lo -lt $hi }
        if ($hit) { continue }
        [pscustomobject]@{
            Letter   = [char]$v.DriveLetter
            SameDisk = [bool]($affected | Where-Object { $_.DiskId -eq $id })
            Free     = [uint64]$v.SizeRemaining
        }
    }
    # Ưu tiên disk khác; cùng disk thì chọn volume còn nhiều chỗ nhất (thường là ESP hoặc ổ dữ liệu)
    $candidates | Sort-Object SameDisk, @{ Expression = 'Free'; Descending = $true } | Select-Object -First 1
}

# ---------- state ----------

# Ép cache của mọi volume (cả việc tạo/đổi tên/xóa file) xuống disk
function Sync-Volumes {
    foreach ($v in Get-Volume) {
        if (-not (Has-Letter $v) -or $v.DriveLetter -eq 'X' -or -not $v.FileSystem -or $v.DriveType -eq 'CD-ROM') { continue }
        try { Write-VolumeCache -DriveLetter $v.DriveLetter -ErrorAction Stop }
        catch { Say "Canh bao: khong ghi duoc cache cua $($v.DriveLetter): xuong disk: $($_.Exception.Message)" Yellow }
    }
}

# File tạm được ghi hẳn xuống disk rồi mới đổi tên đè lên bản cũ. Bỏ bước ghi hẳn thì sau khi mất điện file có đủ độ dài
# nhưng toàn byte 0. Read-Json đọc file tạm khi mất điện đúng lúc đổi tên.
function Save-Json($obj, [string]$path) {
    $tmp = "$path.tmp"
    $encoding = New-Object Text.UTF8Encoding $true
    $bytes = $encoding.GetPreamble() + $encoding.GetBytes(($obj | ConvertTo-Json -Depth 6))
    $file = New-Object IO.FileStream $tmp, 'Create', 'Write', 'None', 4096, 'WriteThrough'
    try { $file.Write($bytes, 0, $bytes.Length); $file.Flush($true) } finally { $file.Dispose() }
    Move-Item -LiteralPath $tmp -Destination $path -Force
    $file = New-Object IO.FileStream $path, 'Open', 'Write', 'Read'
    try { $file.Flush($true) } finally { $file.Dispose() }
}

# Ghi nhận bước đã xong. Kết quả của bước đó (BCD, registry, file đã chép...) phải xuống disk TRƯỚC khi state.json nói là xong
function Save-State($state, [string]$path) {
    Sync-Volumes
    Save-Json $state $path
}

# ---------- thực thi ----------

function Read-Json([string]$path) {
    foreach ($file in $path, "$path.tmp") {
        if (-not (Test-Path -LiteralPath $file)) { continue }
        try { $value = Get-Content -LiteralPath $file -Raw | ConvertFrom-Json } catch { continue }
        if ($value) { return $value }
    }
}

function Show-PforgeLine([string]$line) {
    if ($line -match '^progress (\d+) (\d+)$') {
        $total = [double]$Matches[2]
        $pct = if ($total -gt 0) { [math]::Min(100, [int][math]::Floor(100 * [double]$Matches[1] / $total)) } else { 100 }
        Write-Progress -Activity 'Dang ghi disk, khong tat may' -Status "$pct%" -PercentComplete $pct
    }
    elseif ($line) {
        if ($line -match '^error: (.+)$') { $script:pforgeError = $Matches[1] }
        Say "  pforge: $line"
    }
}

# Tự đọc stderr của pforge theo dòng. Không dùng "& pforge 2>&1": khi chạy trong cửa sổ console, PowerShell 5.1
# trả stderr theo từng khúc đọc được từ pipe (nửa dòng, vài dòng) nên không nhận ra dòng tiến độ.
# pforge ghi UTF-8, phải nói rõ để lý do lỗi tiếng Việt vào nhật ký và vào app không bị vỡ chữ.
function Invoke-Pforge([string[]]$arguments) {
    $script:pforgeError = ''
    $info = New-Object Diagnostics.ProcessStartInfo $pforge, (($arguments | ForEach-Object { '"{0}"' -f $_ }) -join ' ')
    $info.UseShellExecute = $false
    $info.RedirectStandardError = $true
    $info.RedirectStandardOutput = $true
    $info.StandardErrorEncoding = [Text.Encoding]::UTF8
    $info.StandardOutputEncoding = [Text.Encoding]::UTF8
    $process = [Diagnostics.Process]::Start($info)
    $output = $process.StandardOutput.ReadToEndAsync()
    while ($null -ne ($line = $process.StandardError.ReadLine())) { Show-PforgeLine $line }
    $process.WaitForExit()
    Show-PforgeLine $output.Result.Trim()
    Write-Progress -Activity 'Dang ghi disk, khong tat may' -Completed
    $process.ExitCode
}

# Lỗi kèm lý do pforge đưa ra, để app hiện được cho người dùng
function Get-PforgeFailure([string]$command, [int]$rc) {
    "pforge $command that bai (ma $rc)" + $(if ($script:pforgeError) { ": $($script:pforgeError)" })
}

# Không cần offline partition trước khi gọi pforge: nó tự khóa + dismount volume trong lúc ghi

function Complete-Move($s) {
    Bring-Online $s.diskId ([uint64]$s.newOffset)
    $disk = Find-Disk $s.diskId
    # BCD trước: thiếu nó thì Windows không khởi động được, còn ký tự ổ thì sửa sau cũng được
    Update-MovedBcd $disk ([uint64]$s.offset) ([uint64]$s.newOffset)
    Update-MovedLetter $disk ([uint64]$s.offset) ([uint64]$s.newOffset)
}

function Bring-Online([string]$diskId, [uint64]$offset) {
    for ($i = 0; $i -lt 20; $i++) {
        $disk = Find-Disk $diskId
        Update-Disk -Number $disk.Number -ErrorAction SilentlyContinue
        $p = Find-Partition $disk $offset
        if ($p) {
            if ($p.IsOffline) { Set-Partition -DiskNumber $disk.Number -PartitionNumber $p.PartitionNumber -IsOffline $false }
            return
        }
        Start-Sleep -Milliseconds 500
    }
    Say ('Canh bao: chua thay partition tai {0:N0} MiB, can kiem tra tay' -f ($offset / 1MB)) Yellow
}

function Invoke-Clone($s) {
    $want = Norm-Id $s.diskId
    $dst = Get-Disk | Where-Object { (Get-DiskId $_) -eq $want } | Select-Object -First 1
    if (-not $dst) {
        # id đích đã đổi thành id mới → bước clone đã xong ở lần chạy trước
        Say '  disk dich da duoc clone truoc do, bo qua'
        return
    }
    $src = Find-Disk $s.sourceDiskId
    $cloneArgs = @('clone', "\\.\PhysicalDrive$($src.Number)", "\\.\PhysicalDrive$($dst.Number)",
        '--map', [string]$s.map, '--disk-id', [string]$s.newDiskId)
    if ($s.keepGuid) { $cloneArgs += @('--keep-part-ids', '1') }
    $rc = Invoke-Pforge $cloneArgs
    if ($rc -ne 0) { throw (Get-PforgeFailure 'clone' $rc) }
    Update-Disk -Number $dst.Number -ErrorAction SilentlyContinue
}

function Invoke-Convert($s) {
    $want = Norm-Id $s.diskId
    $disk = Get-Disk | Where-Object { (Get-DiskId $_) -eq $want } | Select-Object -First 1
    if (-not $disk) { Say '  disk da doi kieu bang truoc do, bo qua'; return }
    $rc = Invoke-Pforge @('convert', "\\.\PhysicalDrive$($disk.Number)", '--to', [string]$s.style, '--disk-id', [string]$s.newDiskId)
    if ($rc -ne 0) { throw (Get-PforgeFailure 'convert' $rc) }
    Update-Disk -Number $disk.Number -ErrorAction SilentlyContinue
}

function Need-Letter($p) {
    if (-not (Has-Letter $p)) {
        $p | Add-PartitionAccessPath -AssignDriveLetter
        $p = Get-Partition -DiskNumber $p.DiskNumber -PartitionNumber $p.PartitionNumber
    }
    if (-not (Has-Letter $p)) { throw "Partition $($p.PartitionNumber) khong co ky tu o" }
    [string]$p.DriveLetter
}

# Gộp B (sourceOffset) vào thư mục trong A (offset): chép → đánh dấu đã chép xong → xóa B → mở rộng A.
# B chỉ bị xóa khi robocopy không báo lỗi. merge.json cho biết lần chạy trước dừng ở đâu.
function Invoke-Merge($s, [string]$workDir) {
    $disk = Find-Disk $s.diskId
    $n = $disk.Number
    $markFile = Join-Path $workDir 'merge.json'
    $mark = Read-Json $markFile
    $ours = $mark -and [uint64]$mark.source -eq [uint64]$s.sourceOffset
    $copied = $ours -and [bool]$mark.copied

    $a = Need-Partition $disk $s.offset
    $b = Find-Partition $disk $s.sourceOffset
    if ($b -and -not $copied) {
        $la = Need-Letter $a
        $lb = Need-Letter $b
        $dst = '{0}:\{1}' -f $la, $s.folder
        if (-not $ours -and (Test-Path -LiteralPath $dst) -and (Get-ChildItem -LiteralPath $dst -Force | Select-Object -First 1)) {
            throw "Thu muc $dst da ton tai va khong rong"
        }
        Save-Json ([pscustomobject]@{ source = [uint64]$s.sourceOffset; copied = $false }) $markFile
        Say "  chep $($lb):\ -> $dst"
        # Chạy lại sau khi mất điện thì chép đè tất cả (/IS /IT): file chép lần trước có thể đủ kích thước và ngày giờ
        # nhưng nội dung chưa kịp xuống disk, mà robocopy thì coi như thế là đã chép xong
        $again = @(if ($ours) { '/IS'; '/IT' })
        robocopy.exe "$($lb):\" $dst /E /COPY:DATS /DCOPY:DAT /R:1 /W:1 /XJ /MT:8 /NP /NFL /NDL /NJH @again `
            /XD "$($lb):\System Volume Information" "$($lb):\`$RECYCLE.BIN" `
            /XF "$($lb):\pagefile.sys" "$($lb):\hiberfil.sys" "$($lb):\swapfile.sys" | ForEach-Object { if ("$_".Trim()) { Say "  $("$_".Trim())" } }
        if ($LASTEXITCODE -ge 8) { throw "robocopy bao loi (ma $LASTEXITCODE). Partition nguon duoc giu nguyen" }
        # Partition nguồn chỉ được xóa khi bản chép đã nằm trên disk
        Write-VolumeCache -DriveLetter $la
        Save-Json ([pscustomobject]@{ source = [uint64]$s.sourceOffset; copied = $true }) $markFile
        $copied = $true
    }
    if (-not $copied) { throw ('Disk {0}: khong thay partition can gop tai {1:N0} MiB' -f $n, ([uint64]$s.sourceOffset / 1MB)) }
    if ($b) { Remove-Partition -DiskNumber $n -PartitionNumber $b.PartitionNumber -Confirm:$false }

    $a = Need-Partition $disk $s.offset
    $max = (Get-PartitionSupportedSize -DiskNumber $n -PartitionNumber $a.PartitionNumber).SizeMax
    $size = [math]::Min([uint64]$max, [uint64]$s.size)
    if ([uint64]$a.Size -lt $size) { Resize-Partition -DiskNumber $n -PartitionNumber $a.PartitionNumber -Size $size }
    Remove-Item -LiteralPath $markFile -Force
}

function Invoke-Wipe($s, [string]$workDir) {
    if (-not [bool]$s.value) {
        $disk = Find-Disk $s.diskId
        $p = Need-Partition $disk $s.offset
        if ([uint64]$p.Size -ne [uint64]$s.size) { throw 'Partition da doi kich thuoc so voi luc len lich' }
        $rc = Invoke-Pforge @('wipe', "\\.\PhysicalDrive$($disk.Number)", '--from', [string]$s.offset,
            '--length', [string]$s.size, '--mode', [string]$s.mode)
        if ($rc -ne 0) { throw (Get-PforgeFailure 'wipe' $rc) }
        return
    }

    # Cả disk: lượt ghi đầu tiên đã xóa mất ID disk → ghi lại định danh phần cứng trước, để chạy lại đúng disk đó
    $markFile = Join-Path $workDir 'wipe.json'
    $mark = Read-Json $markFile
    $want = Norm-Id $s.diskId
    $ours = $mark -and (Norm-Id $mark.diskId) -eq $want
    $found = @(Get-Disk | Where-Object { (Get-DiskId $_) -eq $want })
    if (-not $found -and $ours) {
        $found = @(Get-Disk | Where-Object {
                $_.UniqueId -eq $mark.uniqueId -and [string]$_.SerialNumber -eq [string]$mark.serial -and [uint64]$_.Size -eq [uint64]$mark.size
            })
    }
    if ($found.Count -ne 1) { throw "Khong xac dinh duoc disk can xoa ($($found.Count) disk khop)" }
    $disk = $found[0]
    if (-not $ours) {
        Save-Json ([pscustomobject]@{
                diskId = $s.diskId; uniqueId = $disk.UniqueId; serial = [string]$disk.SerialNumber; size = [uint64]$disk.Size
            }) $markFile
    }
    Set-Disk -Number $disk.Number -IsOffline $true
    try { $rc = Invoke-Pforge @('wipe', "\\.\PhysicalDrive$($disk.Number)", '--from', '0', '--length', '0', '--mode', [string]$s.mode) }
    finally { Set-Disk -Number $disk.Number -IsOffline $false }
    if ($rc -ne 0) { throw (Get-PforgeFailure 'wipe' $rc) }
    Remove-Item -LiteralPath $markFile -Force
}

function Invoke-Step($s, [string]$workDir) {
    if ($s.kind -eq 'clone') { Invoke-Clone $s; return }
    if ($s.kind -eq 'convert') { Invoke-Convert $s; return }
    if ($s.kind -eq 'merge') { Invoke-Merge $s $workDir; return }
    if ($s.kind -eq 'wipe') { Invoke-Wipe $s $workDir; return }
    $disk = Find-Disk $s.diskId
    $n = $disk.Number
    switch ($s.kind) {
        'resize' {
            $p = Need-Partition $disk $s.offset
            if ([uint64]$p.Size -eq [uint64]$s.size) { Say '  da dung kich thuoc, bo qua'; return }
            $fs = [string]($p | Get-Volume -ErrorAction SilentlyContinue).FileSystem
            if ($fs -in 'FAT32', 'exFAT') {
                # Windows/WinPE không resize được FAT → pforge (dời dữ liệu nếu cần, có journal)
                $journal = Join-Path $workDir 'fat.json'
                $rc = Invoke-Pforge @('fatsize', "\\.\PhysicalDrive$n", '--at', [string]$s.offset,
                    '--length', [string]$s.size, '--journal', $journal)
                if ($rc -ne 0) { throw (Get-PforgeFailure 'fatsize' $rc) }
                Bring-Online $s.diskId ([uint64]$s.offset)
                return
            }
            Resize-Partition -DiskNumber $n -PartitionNumber $p.PartitionNumber -Size ([uint64]$s.size)
        }
        'delete' {
            $p = Find-Partition $disk $s.offset
            if (-not $p) { Say '  partition da bi xoa truoc do, bo qua'; return }
            Remove-Partition -DiskNumber $n -PartitionNumber $p.PartitionNumber -Confirm:$false
        }
        'format' {
            $p = Need-Partition $disk $s.offset
            Format-Volume -Partition $p -FileSystem $s.fileSystem -NewFileSystemLabel $s.label -Force -Confirm:$false | Out-Null
        }
        'create' {
            $p = Find-Partition $disk $s.offset
            if ($p -and [uint64]$p.Size -eq [uint64]$s.size) { Say '  partition da duoc tao, chi format lai' }
            else { $p = New-Partition -DiskNumber $n -Offset ([uint64]$s.offset) -Size ([uint64]$s.size) }
            Format-Volume -Partition $p -FileSystem $s.fileSystem -NewFileSystemLabel $s.label -Force -Confirm:$false | Out-Null
        }
        'move' {
            $p = Find-Partition $disk $s.offset
            if (-not $p) {
                $done = Find-Partition $disk $s.newOffset
                if ($done -and [uint64]$done.Size -eq [uint64]$s.size) {
                    Say '  partition da o vi tri moi, bo qua'
                    Complete-Move $s
                    return
                }
                $p = Need-Partition $disk $s.offset
            }
            $journal = Join-Path $workDir 'move.json'
            $rc = Invoke-Pforge @('move', "\\.\PhysicalDrive$n", '--from', [string]$s.offset,
                '--to', [string]$s.newOffset, '--journal', $journal)
            if ($rc -ne 0) { throw "$(Get-PforgeFailure 'move' $rc). Journal: $journal" }
            Complete-Move $s
        }
        'copy' {
            $existing = Find-Partition $disk $s.offset
            if ($existing -and [uint64]$existing.Size -eq [uint64]$s.size) { Say '  ban sao da ton tai, bo qua'; return }
            $srcDisk = Find-Disk $s.sourceDiskId
            $src = Need-Partition $srcDisk $s.sourceOffset
            $copyArgs = @('copy', "\\.\PhysicalDrive$($srcDisk.Number)", "\\.\PhysicalDrive$n",
                '--from', [string]$src.Offset, '--to', [string]$s.offset)
            if ($s.keepGuid) { $copyArgs += @('--keep-guid', '1') }
            $rc = Invoke-Pforge $copyArgs
            if ($rc -ne 0) { throw (Get-PforgeFailure 'copy' $rc) }
            Bring-Online $s.diskId ([uint64]$s.offset)
        }
        'label' {
            $p = Need-Partition $disk $s.offset
            $p | Get-Volume | Set-Volume -NewFileSystemLabel ([string]$s.label)
        }
        'letter' { Set-OfflineLetter $disk ([uint64]$s.offset) ([string]$s.letter) }
        'active' {
            $p = Need-Partition $disk $s.offset
            Set-Partition -DiskNumber $n -PartitionNumber $p.PartitionNumber -IsActive ([bool]$s.value)
        }
        'hidden' {
            $p = Need-Partition $disk $s.offset
            Set-Partition -DiskNumber $n -PartitionNumber $p.PartitionNumber -IsHidden ([bool]$s.value)
        }
        'logical' {
            $want = [bool]$s.value
            $dev = "\\.\PhysicalDrive$n"
            $ErrorActionPreference = 'Continue'
            $layout = (& $pforge layout $dev | Out-String) | ConvertFrom-Json
            $ErrorActionPreference = 'Stop'
            $cur = @($layout.partitions) | Where-Object { [uint64]$_.offset -eq [uint64]$s.offset } | Select-Object -First 1
            if (-not $cur) { throw ('Khong co partition tai {0:N0} MiB' -f ([uint64]$s.offset / 1MB)) }
            if ([bool]$cur.logical -eq $want) { Say '  da dung loai primary/logical, bo qua'; return }
            $cmd = if ($want) { 'logical' } else { 'primary' }
            $rc = Invoke-Pforge @($cmd, $dev, '--at', [string]$s.offset)
            if ($rc -ne 0) { throw (Get-PforgeFailure $cmd $rc) }
            Update-Disk -Number $n -ErrorAction SilentlyContinue
        }
        default { throw "Buoc khong ho tro: $($s.kind)" }
    }
}

# Chạy tiếp thao tác còn journal (mất điện lần trước)
function Resume-Step($s, [string]$journal) {
    $rc = Invoke-Pforge @('resume', '--journal', $journal)
    if ($rc -ne 0) { throw (Get-PforgeFailure 'resume' $rc) }
    if ($s.kind -eq 'move') { Complete-Move $s } else { Bring-Online $s.diskId ([uint64]$s.offset) }
}

function Restore-Bcd($plan) {
    $store = Find-OnVolumes 'EFI\Microsoft\Boot\BCD'
    if (-not $store) { $store = Find-OnVolumes 'Boot\BCD' }
    if (-not $store -or -not $plan.bcd.previousDefault) {
        Say 'Khong tim thay BCD store de khoi phuc muc khoi dong mac dinh!' Yellow
        return
    }
    bcdedit /store $store /default $plan.bcd.previousDefault | Out-Null
    Invoke-Quiet { bcdedit /store $store /displayorder $plan.bcd.peEntry /remove }
    Say "Da khoi phuc muc khoi dong mac dinh ($store)" Green
}

function Write-Result($plan, $state, [bool]$ok, [string]$message) {
    $planFile = Find-OnVolumes 'PartitionForge\preos\plan.json'
    if (-not $planFile) {
        # Ổ Windows trên disk MBR vừa được dời là volume mới với WinPE, chưa có ký tự
        Mount-All
        $planFile = Find-OnVolumes 'PartitionForge\preos\plan.json'
    }
    if (-not $planFile) { Say 'Khong tim thay thu muc plan de ghi ket qua' Yellow; return }
    $dir = Split-Path $planFile
    Save-Json ([pscustomobject]@{
            ok         = $ok
            message    = $message
            completed  = $state.next
            total      = @($plan.steps).Count
            finishedAt = (Get-Date).ToString('o')
        }) (Join-Path $dir 'result.json')
    Stop-Transcript | Out-Null
    Copy-Item $runLog (Join-Path $dir 'run.log') -Force
    Start-Transcript -Path $runLog -Append | Out-Null
}

# ---------- main ----------

Say 'PartitionForge PreOS' Cyan
Mount-All

$stateFile = Find-OnVolumes 'PartitionForge\work\state.json'
if (-not $stateFile) {
    # Mất điện đúng lúc đổi tên state.json: chỉ còn file tạm
    $tmp = Find-OnVolumes 'PartitionForge\work\state.json.tmp'
    if ($tmp -and (Read-Json $tmp)) { $stateFile = $tmp -replace '\.tmp$', '' }
}
if ($stateFile) {
    $workDir = Split-Path $stateFile
    $plan = Read-Json (Join-Path $workDir 'plan.json')
    $state = Read-Json $stateFile
    if (-not $plan -or -not $state) {
        Say "Khong doc duoc trang thai trong $workDir. DUNG LAI, khong ghi gi len disk." Red
        Say 'Giu nguyen thu muc do. Go "wpeutil reboot" va chon Windows neu C: chua bi doi.' Yellow
        exit 1
    }
    Say "Tiep tuc plan dang do tai buoc $($state.next + 1)/$(@($plan.steps).Count)" Yellow
}
else {
    $planFile = Find-OnVolumes 'PartitionForge\preos\plan.json'
    if (-not $planFile) { Say 'Khong co plan.json. Thoat ve dong lenh.' Yellow; exit 1 }
    $plan = Get-Content -LiteralPath $planFile -Raw | ConvertFrom-Json
    $work = Select-WorkVolume $plan
    if (-not $work) {
        Say 'Khong co volume an toan de ghi journal (can >= 48 MB trong, khong bi thao tac anh huong).' Red
        $state = [pscustomobject]@{ next = 0 }
        Write-Result $plan $state $false 'Không có volume an toàn để ghi journal.'
        Restore-Bcd $plan
        exit 1
    }
    $workDir = '{0}:\PartitionForge\work' -f $work.Letter
    New-Item -ItemType Directory -Path $workDir -Force | Out-Null
    Copy-Item -LiteralPath $planFile -Destination (Join-Path $workDir 'plan.json') -Force
    $state = [pscustomobject]@{ next = 0 }
    $stateFile = Join-Path $workDir 'state.json'
    Save-State $state $stateFile
    Say "Volume lam viec: $($work.Letter): (cung disk: $($work.SameDisk))"
}

$steps = @($plan.steps)
$journals = 'move.json', 'fat.json'
try {
    # Bước di chuyển / resize FAT bị gián đoạn lần trước → resume trước
    foreach ($name in $journals) {
        $journal = Join-Path $workDir $name
        if (-not (Test-Path -LiteralPath $journal)) { continue }
        Say "Phat hien thao tac dang do ($name) -> resume" Yellow
        Resume-Step $steps[$state.next] $journal
        $state.next++
        Save-State $state $stateFile
    }

    while ($state.next -lt $steps.Count) {
        $s = $steps[$state.next]
        Say ('Buoc {0}/{1}: {2}' -f ($state.next + 1), $steps.Count, $s.kind) Cyan
        Invoke-Step $s $workDir
        $state.next++
        Save-State $state $stateFile
    }

    Write-Result $plan $state $true 'Hoàn tất tất cả thao tác.'
    Restore-Bcd $plan
    # Trạng thái chỉ được xóa khi BCD đã trỏ về Windows trên disk; ngược lại lần khởi động sau sẽ chạy lại plan từ đầu
    Sync-Volumes
    Remove-Item -LiteralPath $workDir -Recurse -Force
    Sync-Volumes
    if ($plan.shutdownAtEnd) {
        # Clone giữ ID: hai disk trùng GUID → phải tháo một disk trước khi khởi động lại
        Say 'Hoan tat. MAY SE TAT sau 20 giay. Thao disk cu roi moi bat lai.' Green
        Start-Sleep -Seconds 20
        wpeutil shutdown
    }
    else {
        Say 'Hoan tat. Khoi dong lai sau 10 giay...' Green
        Start-Sleep -Seconds 10
        wpeutil reboot
    }
}
catch {
    $err = $_.Exception.Message
    Say "LOI: $err" Red
    Write-Result $plan $state $false $err
    $left = @($journals | Where-Object { Test-Path -LiteralPath (Join-Path $workDir $_) })
    if ($left) {
        # Dữ liệu đang ở trạng thái giữa chừng: giữ WinPE làm mặc định để lần boot sau resume tiếp
        Say 'Con thao tac dang do: KHONG khoi phuc BCD. Khoi dong lai se tu resume.' Yellow
        Say "Hoac chay tay: pforge resume --journal $workDir\$($left[0])" Yellow
    }
    else {
        Restore-Bcd $plan
        Say 'Da dung. Cac buoc da xong duoc giu nguyen. Go "wpeutil reboot" de ve Windows.' Yellow
    }
    exit 1
}
