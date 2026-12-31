<#
  Chạy trong WinPE (startnet.cmd gọi). Thực thi plan.json do PartitionForge ghi ra.
  Thông báo trên console dùng tiếng Việt không dấu vì font console WinPE thiếu glyph.

  Bố trí:
    <ổ Windows>\PartitionForge\preos\plan.json   plan gốc (app ghi)
    <ổ Windows>\PartitionForge\preos\result.json kết quả (script ghi, app đọc sau khi về Windows)
    <work>\PartitionForge\work\                  plan copy + state.json + journal (volume KHÔNG bị ảnh hưởng)

  Chịu mất điện: state.json lưu bước kế tiếp, journal của pforge cho phép resume bước di chuyển.
  BCD: app đặt WinPE làm mặc định → mất điện thì máy boot lại vào đây và tiếp tục.
#>
$ErrorActionPreference = 'Stop'
$pforge = 'X:\Windows\System32\pforge.exe'
$runLog = 'X:\PartitionForge\run.log'
Start-Transcript -Path $runLog -Append | Out-Null

function Say([string]$msg, [string]$color = 'Gray') {
    Write-Host ('[{0:HH:mm:ss}] {1}' -f (Get-Date), $msg) -ForegroundColor $color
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
        if ($free) { mountvol "$($free):" /s 2>$null | Out-Null }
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

function Save-Json($obj, [string]$path) {
    $tmp = "$path.tmp"
    $obj | ConvertTo-Json -Depth 6 | Set-Content -LiteralPath $tmp -Encoding UTF8
    Move-Item -LiteralPath $tmp -Destination $path -Force
}

# ---------- thực thi ----------

function Invoke-Pforge([string[]]$arguments) {
    $ErrorActionPreference = 'Continue'   # stderr của exe không được coi là lỗi PowerShell
    & $pforge @arguments 2>&1 | ForEach-Object {
        $line = "$_"
        if ($line -match '^progress (\d+) (\d+)$') {
            $total = [double]$Matches[2]
            $pct = if ($total -gt 0) { [int](100 * [double]$Matches[1] / $total) } else { 100 }
            Write-Progress -Activity 'Dang di chuyen partition' -Status "$pct%" -PercentComplete $pct
        }
        else { Say "  pforge: $line" }
    }
    Write-Progress -Activity 'Dang di chuyen partition' -Completed
    $LASTEXITCODE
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
    if ($rc -ne 0) { throw "pforge clone that bai (ma $rc)" }
    Update-Disk -Number $dst.Number -ErrorAction SilentlyContinue
}

function Invoke-Convert($s) {
    $want = Norm-Id $s.diskId
    $disk = Get-Disk | Where-Object { (Get-DiskId $_) -eq $want } | Select-Object -First 1
    if (-not $disk) { Say '  disk da doi kieu bang truoc do, bo qua'; return }
    $rc = Invoke-Pforge @('convert', "\\.\PhysicalDrive$($disk.Number)", '--to', [string]$s.style, '--disk-id', [string]$s.newDiskId)
    if ($rc -ne 0) { throw "pforge convert that bai (ma $rc)" }
    Update-Disk -Number $disk.Number -ErrorAction SilentlyContinue
}

function Invoke-Step($s, [string]$workDir) {
    if ($s.kind -eq 'clone') { Invoke-Clone $s; return }
    if ($s.kind -eq 'convert') { Invoke-Convert $s; return }
    $disk = Find-Disk $s.diskId
    $n = $disk.Number
    switch ($s.kind) {
        'resize' {
            $p = Need-Partition $disk $s.offset
            if ([uint64]$p.Size -eq [uint64]$s.size) { Say '  da dung kich thuoc, bo qua'; return }
            $fs = [string]($p | Get-Volume -ErrorAction SilentlyContinue).FileSystem
            if ($fs -in 'FAT32', 'exFAT') {
                # Windows/WinPE không resize được FAT → pforge
                $rc = Invoke-Pforge @('fatsize', "\\.\PhysicalDrive$n", '--at', [string]$s.offset, '--length', [string]$s.size)
                if ($rc -ne 0) { throw "pforge fatsize that bai (ma $rc)" }
                Update-Disk -Number $n -ErrorAction SilentlyContinue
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
                    Bring-Online $s.diskId ([uint64]$s.newOffset)
                    return
                }
                $p = Need-Partition $disk $s.offset
            }
            $journal = Join-Path $workDir 'move.json'
            Set-Partition -DiskNumber $n -PartitionNumber $p.PartitionNumber -IsOffline $true
            $rc = Invoke-Pforge @('move', "\\.\PhysicalDrive$n", '--from', [string]$s.offset,
                '--to', [string]$s.newOffset, '--journal', $journal)
            if ($rc -ne 0) { throw "pforge move that bai (ma $rc). Journal: $journal" }
            Bring-Online $s.diskId ([uint64]$s.newOffset)
        }
        'copy' {
            $existing = Find-Partition $disk $s.offset
            if ($existing -and [uint64]$existing.Size -eq [uint64]$s.size) { Say '  ban sao da ton tai, bo qua'; return }
            $srcDisk = Find-Disk $s.sourceDiskId
            $src = Need-Partition $srcDisk $s.sourceOffset
            $wasOnline = -not $src.IsOffline
            if ($wasOnline) { Set-Partition -DiskNumber $srcDisk.Number -PartitionNumber $src.PartitionNumber -IsOffline $true -ErrorAction SilentlyContinue }
            try {
                $copyArgs = @('copy', "\\.\PhysicalDrive$($srcDisk.Number)", "\\.\PhysicalDrive$n",
                    '--from', [string]$s.sourceOffset, '--to', [string]$s.offset)
                if ($s.keepGuid) { $copyArgs += @('--keep-guid', '1') }
                $rc = Invoke-Pforge $copyArgs
                if ($rc -ne 0) { throw "pforge copy that bai (ma $rc)" }
            }
            finally {
                if ($wasOnline) { Set-Partition -DiskNumber $srcDisk.Number -PartitionNumber $src.PartitionNumber -IsOffline $false -ErrorAction SilentlyContinue }
            }
            Bring-Online $s.diskId ([uint64]$s.offset)
        }
        'label' {
            $p = Need-Partition $disk $s.offset
            $p | Get-Volume | Set-Volume -NewFileSystemLabel ([string]$s.label)
        }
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
            if ($rc -ne 0) { throw "pforge $cmd that bai (ma $rc)" }
            Update-Disk -Number $n -ErrorAction SilentlyContinue
        }
        default { throw "Buoc khong ho tro: $($s.kind)" }
    }
}

function Restore-Bcd($plan) {
    $store = Find-OnVolumes 'EFI\Microsoft\Boot\BCD'
    if (-not $store) { $store = Find-OnVolumes 'Boot\BCD' }
    if (-not $store -or -not $plan.bcd.previousDefault) {
        Say 'Khong tim thay BCD store de khoi phuc muc khoi dong mac dinh!' Yellow
        return
    }
    bcdedit /store $store /default $plan.bcd.previousDefault | Out-Null
    bcdedit /store $store /displayorder $plan.bcd.peEntry /remove 2>$null | Out-Null
    Say "Da khoi phuc muc khoi dong mac dinh ($store)" Green
}

function Write-Result($plan, $state, [bool]$ok, [string]$message) {
    $planFile = Find-OnVolumes 'PartitionForge\preos\plan.json'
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
if ($stateFile) {
    $workDir = Split-Path $stateFile
    $plan = Get-Content -LiteralPath (Join-Path $workDir 'plan.json') -Raw | ConvertFrom-Json
    $state = Get-Content -LiteralPath $stateFile -Raw | ConvertFrom-Json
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
    Save-Json $state $stateFile
    Say "Volume lam viec: $($work.Letter): (cung disk: $($work.SameDisk))"
}

$steps = @($plan.steps)
try {
    # Bước di chuyển bị gián đoạn lần trước → resume trước
    $journal = Join-Path $workDir 'move.json'
    if (Test-Path -LiteralPath $journal) {
        Say 'Phat hien journal di chuyen dang do -> resume' Yellow
        $rc = Invoke-Pforge @('resume', '--journal', $journal)
        if ($rc -ne 0) { throw "pforge resume that bai (ma $rc)" }
        $s = $steps[$state.next]
        Bring-Online $s.diskId ([uint64]$s.newOffset)
        $state.next++
        Save-Json $state $stateFile
    }

    while ($state.next -lt $steps.Count) {
        $s = $steps[$state.next]
        Say ('Buoc {0}/{1}: {2}' -f ($state.next + 1), $steps.Count, $s.kind) Cyan
        Invoke-Step $s $workDir
        $state.next++
        Save-Json $state $stateFile
    }

    Write-Result $plan $state $true 'Hoàn tất tất cả thao tác.'
    Restore-Bcd $plan
    Remove-Item -LiteralPath $workDir -Recurse -Force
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
    if (Test-Path -LiteralPath (Join-Path $workDir 'move.json')) {
        # Dữ liệu đang ở trạng thái giữa chừng: giữ WinPE làm mặc định để lần boot sau resume tiếp
        Say 'Con journal di chuyen dang do: KHONG khoi phuc BCD. Khoi dong lai se tu resume.' Yellow
        Say "Hoac chay tay: pforge resume --journal $workDir\move.json" Yellow
    }
    else {
        Restore-Bcd $plan
        Say 'Da dung. Cac buoc da xong duoc giu nguyen. Go "wpeutil reboot" de ve Windows.' Yellow
    }
    exit 1
}
