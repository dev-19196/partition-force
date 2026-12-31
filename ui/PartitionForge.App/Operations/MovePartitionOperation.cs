using PartitionForge.Models;

namespace PartitionForge.Operations;

/// <summary>
/// Di chuyển partition (giữ kích thước) bằng Rust core, ghi sector trực tiếp + journal.
/// - Partition thường (kể cả trên disk hệ thống): chạy ngay trong Windows: core khóa volume → copy → sửa bảng → mở khóa.
/// - Partition Windows đang chạy (C:): chỉ chạy ở chế độ PreOS (WinPE), xem PreOsService.
/// - Partition logical (MBR): core chuyển cả EBR, vùng extended tự co giãn theo.
/// </summary>
public sealed class MovePartitionOperation(DiskInfo disk, ulong offset, string display, ulong newOffset, bool isBootPartition)
    : PendingOperation
{
    private ulong _size;

    public override bool IsRawWrite => true;
    public override bool RequiresPreOS => isBootPartition;
    public override bool SupportsPreOS => true;
    public override uint DiskNumber => disk.Number;

    public override string Title =>
        $"Di chuyển {display} (Disk {disk.Number}): {At(offset)} → {At(newOffset)}{(isBootPartition ? " [PreOS]" : "")}";

    /// <summary>Vì sao partition hệ thống không di chuyển được.</summary>
    public static string SystemReason(VirtualPartition p) => p.IsBoot
        ? "Ổ Windows này chứa luôn file khởi động (disk MBR không có System Reserved riêng). Mất điện giữa chừng thì máy " +
          "không còn gì để khởi động vào WinPE mà chạy tiếp."
        : "Không di chuyển partition EFI / System Reserved.";

    public override void Project(VirtualDisk layout)
    {
        Require(!disk.IsReadOnly, "Disk read-only.");
        var p = layout.Find(offset);
        Require(!p.IsSystem, SystemReason(p));
        Require(newOffset % Bytes.MiB == 0, "Vị trí mới phải căn 1 MiB.");
        Require(newOffset != p.Offset, "Vị trí mới trùng vị trí hiện tại.");
        if (p.IsLogical) layout.MoveLogical(p, newOffset);
        else layout.EnsureFree(newOffset, p.Size, except: p);
        _size = p.Size;
        Affected = new AffectedRange(disk.Number, Math.Min(offset, newOffset), Math.Max(offset, newOffset) + p.Size);
        p.Offset = newOffset;
        p.IsChanged = true;
    }

    public override PlanStep ToPlanStep(string diskId) =>
        new("move", diskId, offset, NewOffset: newOffset, Size: _size, Title: Title);

    protected override void Execute(OperationContext ctx, IProgress<double> progress, CancellationToken ct)
    {
        Require(!isBootPartition, "Di chuyển partition Windows chỉ chạy ở chế độ PreOS.");

        // --- kiểm tra trên trạng thái thật ---
        var current = ctx.Storage.GetPartitions(DiskNumber);
        var real = current.FirstOrDefault(x => x.Offset == offset)
                   ?? throw new InvalidOperationException($"Không thấy {display} tại {At(offset)} trên disk thật.");
        Require(!real.IsProtected, "Không di chuyển partition hệ thống/boot khi Windows đang chạy.");

        ulong lo = Math.Min(offset, newOffset), hi = Math.Max(offset, newOffset) + real.Size;
        string journal = Journals.Prepare(ctx, "move", DiskNumber, current, lo, hi);

        var layout = ctx.Core.ReadLayout(disk.DevicePath);
        var entry = layout.Partitions.FirstOrDefault(x => x.Offset == real.Offset && x.Length == real.Size)
                    ?? throw new InvalidOperationException("Không khớp partition giữa WMI và bảng phân vùng thô.");
        ctx.Core.ValidateMove(disk.DevicePath, entry.Slot, newOffset);

        // --- thực thi ---
        var letters = DetachedPaths.Take(ctx, DiskNumber, real, journal, newOffset);

        // Từ đây KHÔNG hủy giữa chừng: core chỉ dừng ở ranh giới chunk và cần resume.
        try
        {
            ctx.Core.MovePartition(disk.DevicePath, entry.Slot, newOffset, journal, progress, ct);
        }
        catch when (!Journals.IsPending(journal))
        {
            // Chưa ghi gì: trả partition về như cũ
            letters.Release();
            Journals.ForgetPaths(journal);
            throw;
        }
        ctx.Log("Đã copy dữ liệu và cập nhật bảng phân vùng");
        letters.Release(newOffset);
        Journals.ForgetPaths(journal);
    }

    internal static void BringOnline(OperationContext ctx, uint diskNumber, ulong offset)
    {
        // Partition number có thể đổi sau khi OS đọc lại bảng → tìm theo offset
        for (int attempt = 0; attempt < 10; attempt++)
        {
            if (ctx.Storage.FindPartitionNumberByOffset(diskNumber, offset) is { } number)
            {
                ctx.Storage.SetOffline(diskNumber, number, offline: false);
                ctx.Log($"Online lại partition {number} @ {offset / Bytes.MiB} MiB");
                return;
            }
            Thread.Sleep(500);
        }
        ctx.Log("Chưa thấy partition ở vị trí mới — mở Disk Management để kiểm tra/Online thủ công.");
    }
}
