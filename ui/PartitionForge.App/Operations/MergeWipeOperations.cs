using System.Diagnostics;
using System.IO;
using PartitionForge.Models;
using PartitionForge.Services;

namespace PartitionForge.Operations;

/// <summary>
/// Gộp B vào A: chép toàn bộ file của B vào thư mục con trong A (robocopy), xác minh, xóa B, mở rộng A
/// sang phần trống vừa có. B phải nằm ngay sau A (chỉ có vùng trống ở giữa) và cùng loại primary/logical.
/// Không xóa B nếu robocopy báo lỗi.
/// </summary>
public sealed class MergePartitionOperation(
    uint diskNumber,
    VirtualPartition a,
    VirtualPartition b,
    string folderName) : PendingOperation
{
    private readonly ulong _aOffset = a.Offset, _bOffset = b.Offset;
    private readonly string _aDisplay = a.Display, _bDisplay = b.Display;
    private ulong _targetSize;

    public override uint DiskNumber => diskNumber;
    public override bool SupportsPreOS => true;
    public override string Title => $"Gộp {_bDisplay} vào {_aDisplay}\\{folderName} (Disk {diskNumber})";

    public override void Project(VirtualDisk layout)
    {
        var pa = layout.Find(_aOffset);
        var pb = layout.Find(_bOffset);
        Require(!pb.IsProtected, "Không gộp (xóa) partition hệ thống/boot.");
        Require(!pa.IsSystem, "Không gộp vào partition hệ thống.");
        Require(pa.FileSystem is "NTFS", "Partition đích phải là NTFS (mới mở rộng được trong Windows).");
        Require(pb.FileSystem is not null, "Partition nguồn chưa có file system.");
        Require(!pa.IsNew && !pb.IsNew && !pa.IsChanged && !pb.IsChanged,
            "Hai partition đã có thao tác khác trong hàng đợi — áp dụng trước rồi mới gộp.");
        Require(pb.Offset > pa.Offset, "Partition được gộp phải nằm SAU partition đích.");
        Require(pa.IsLogical == pb.IsLogical, "Hai partition phải cùng là primary hoặc cùng là logical.");
        Require(!layout.Partitions.Any(p => p.Offset > pa.Offset && p.Offset < pb.Offset),
            "Có partition khác nằm giữa hai partition.");
        Require(pa.DriveLetter is not null && pb.DriveLetter is not null, "Cả hai partition cần có ký tự ổ.");
        if (pb.UsedBytes is { } used && pa.SizeRemaining is { } free)
            Require(free > used + used / 20 + 64 * Bytes.MiB,
                $"{_aDisplay} không đủ chỗ: còn {Bytes.Format(free)}, cần ~{Bytes.Format(used + used / 20)}.");

        _targetSize = pb.End - pa.Offset;
        Affected = new AffectedRange(diskNumber, pa.Offset, pb.End);
        layout.Partitions.Remove(pb);
        ulong? usedA = pa.UsedBytes, usedB = pb.UsedBytes;
        pa.Size = _targetSize;
        pa.SizeRemaining = usedA is { } ua && usedB is { } ub ? _targetSize - ua - ub : null;
        pa.IsChanged = true;
    }

    public override PlanStep ToPlanStep(string diskId) =>
        new("merge", diskId, _aOffset, Size: _targetSize, Title: Title, SourceOffset: _bOffset, Folder: folderName);

    protected override void Execute(OperationContext ctx, IProgress<double> progress, CancellationToken ct)
    {
        var parts = ctx.Storage.GetPartitions(DiskNumber);
        var ra = parts.FirstOrDefault(p => p.Offset == _aOffset) ?? throw new InvalidOperationException($"Không thấy {_aDisplay}.");
        var rb = parts.FirstOrDefault(p => p.Offset == _bOffset) ?? throw new InvalidOperationException($"Không thấy {_bDisplay}.");
        Require(ra.DriveLetter is not null && rb.DriveLetter is not null, "Cả hai partition cần có ký tự ổ.");
        Require(!rb.IsBoot && !rb.IsSystem, "Không gộp partition hệ thống/boot.");

        string src = $"{rb.DriveLetter}:\\";
        string dst = Path.Combine($"{ra.DriveLetter}:\\", folderName);
        Require(!Directory.Exists(dst) || !Directory.EnumerateFileSystemEntries(dst).Any(),
            $"Thư mục {dst} đã tồn tại và không rỗng.");

        // 1) chép file — /COPY:DATS giữ dữ liệu, thuộc tính, thời gian, quyền NTFS
        ctx.Log($"Chép {src} → {dst} (robocopy)");
        progress.Report(0.05);
        var psi = new ProcessStartInfo("robocopy.exe",
            // nguồn là gốc ổ ("X:\") — không đặt trong ngoặc kép vì \" bị hiểu là dấu nháy thoát
            $"{src} \"{dst}\" /E /COPY:DATS /DCOPY:DAT /R:1 /W:1 /XJ /MT:8 " +
            "/XD \"System Volume Information\" \"$RECYCLE.BIN\" /NP /NFL /NDL /NJH")
        {
            UseShellExecute = false,
            CreateNoWindow = true,
            RedirectStandardOutput = true,
            RedirectStandardError = true,
        };
        using (var proc = Process.Start(psi) ?? throw new InvalidOperationException("Không chạy được robocopy."))
        {
            string output = proc.StandardOutput.ReadToEnd();
            proc.WaitForExit();
            // robocopy: 0–7 = thành công (có/không chép), >= 8 = có file lỗi
            if (proc.ExitCode >= 8)
                throw new InvalidOperationException(
                    $"robocopy báo lỗi (mã {proc.ExitCode}). {_bDisplay} được GIỮ NGUYÊN.\n{output.Trim()}");
            foreach (var line in output.Split('\n').Select(l => l.Trim()).Where(l => l.Length > 0).TakeLast(8))
                ctx.Log("  " + line);
        }
        // Bản chép phải nằm trên disk trước khi bản gốc bị xóa
        Durable.FlushVolume(ra.DriveLetter!.Value);
        progress.Report(0.8);

        // 2) xóa B rồi 3) mở rộng A tới hết vùng trống vừa có
        ctx.Storage.DeletePartition(DiskNumber, rb.PartitionNumber);
        ctx.Log($"Đã xóa {_bDisplay}");
        uint na = Resolve(ctx, _aOffset);
        var (_, max) = ctx.Storage.GetSupportedSize(DiskNumber, na);
        ctx.Storage.Resize(DiskNumber, na, Math.Min(max, _targetSize));
        ctx.Log($"Đã mở rộng {_aDisplay} lên {Bytes.Format(Math.Min(max, _targetSize))}");
        progress.Report(1);
    }
}

/// <summary>
/// Xóa sạch dữ liệu (ghi đè) một partition hoặc cả disk. Không thể khôi phục.
/// Partition: giữ partition, mất file system (RAW). Disk: mất cả bảng phân vùng (RAW).
/// SSD: ghi đè không bảo đảm xóa mọi ô nhớ (wear-leveling) — nên dùng Secure Erase của hãng.
/// </summary>
public sealed class WipeOperation(DiskInfo disk, ulong? offset, ulong length, string display, string mode) : PendingOperation
{
    public bool WholeDisk => offset is null;
    public override bool IsRawWrite => true;
    public override bool SupportsPreOS => true;
    public override bool ExclusiveOnDisk => WholeDisk;
    public override uint DiskNumber => disk.Number;

    private string ModeText => mode switch { "zero" => "ghi 0", "random" => "ngẫu nhiên", _ => "3 lượt" };
    public override string Title => WholeDisk
        ? $"XÓA SẠCH toàn bộ Disk {disk.Number} ({Bytes.Format(disk.Size)}, {ModeText})"
        : $"XÓA SẠCH {display} @{offset / Bytes.MiB:N0} MiB ({Bytes.Format(length)}, {ModeText})";

    public override void Project(VirtualDisk layout)
    {
        Require(!disk.IsReadOnly, "Disk read-only.");
        if (WholeDisk)
        {
            Require(!disk.IsBoot && !disk.IsSystem, "Không xóa sạch disk đang chạy Windows.");
            Require(!layout.HasChanges, "Xóa sạch disk phải là thao tác duy nhất trên disk.");
            layout.Partitions.Clear();
            layout.Extended.Clear();
            Affected = new AffectedRange(disk.Number, 0, disk.Size);
            return;
        }
        var p = layout.Find(offset!.Value);
        Require(!p.IsProtected, "Không xóa sạch partition hệ thống/boot.");
        Require(!p.IsNew, "Partition chưa được tạo.");
        p.FileSystem = null;
        p.Label = null;
        p.SizeRemaining = null;
        p.DriveLetter = null;
        p.IsChanged = true;
        Affected = new AffectedRange(disk.Number, p.Offset, p.End);
    }

    public override PlanStep ToPlanStep(string diskId) =>
        new("wipe", diskId, offset ?? 0, Size: length, Title: Title, Value: WholeDisk, Mode: mode);

    protected override void Execute(OperationContext ctx, IProgress<double> progress, CancellationToken ct)
    {
        if (WholeDisk)
        {
            Require(!disk.IsBoot && !disk.IsSystem, "Không xóa sạch disk đang chạy Windows.");
            ctx.Log($"Offline Disk {disk.Number}");
            ctx.Storage.SetDiskOffline(disk.Number, offline: true);
            try
            {
                ctx.Core.Wipe(disk.DevicePath, 0, 0, mode, progress, ct);
            }
            finally
            {
                ctx.Storage.SetDiskOffline(disk.Number, offline: false);
            }
            ctx.Log($"Disk {disk.Number} đã được xóa sạch (RAW)");
            return;
        }

        var real = ctx.Storage.GetPartitions(disk.Number).FirstOrDefault(p => p.Offset == offset)
                   ?? throw new InvalidOperationException($"Không thấy {display}.");
        Require(!real.IsProtected, "Không xóa sạch partition hệ thống/boot.");
        Require(real.Size == length, "Partition đã đổi kích thước so với lúc lên lịch.");
        if (real.DriveLetter is { } l) ctx.Storage.RemoveLetter(disk.Number, real.PartitionNumber, l);
        ctx.Core.Wipe(disk.DevicePath, real.Offset, real.Size, mode, progress, ct); // core khóa volume khi ghi
        ctx.Log($"{display} đã được xóa sạch (RAW) — Format để dùng lại");
    }
}
