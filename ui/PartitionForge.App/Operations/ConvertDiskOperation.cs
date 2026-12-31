using PartitionForge.Models;

namespace PartitionForge.Operations;

/// <summary>
/// Đổi kiểu bảng phân vùng MBR ↔ GPT tại chỗ, giữ dữ liệu (Rust core). Chỉ cho disk dữ liệu;
/// disk Windows dùng mbr2gpt của Microsoft (cần đổi cả cách khởi động).
/// Là thao tác duy nhất trên disk trong hàng đợi vì kiểu bảng và ID disk đổi.
/// </summary>
public sealed class ConvertDiskOperation(DiskInfo disk, DiskPartitionStyle to, string newDiskId) : PendingOperation
{
    private static readonly string[] MbrCompatibleGptTypes =
    [
        "EBD0A0A2-B9E5-4433-87C0-68B6B72699C7", // Basic data
        "C12A7328-F81F-11D2-BA4B-00A0C93EC93B", // EFI System
        "DE94BBA4-06D1-4D40-A16A-BFD50179D6AC", // Windows Recovery
        "0FC63DAF-8483-4772-8E79-3D69D8477DE4", // Linux filesystem
    ];

    public override bool IsRawWrite => true;
    public override bool ExclusiveOnDisk => true;
    public override bool SupportsPreOS => true;
    public override uint DiskNumber => disk.Number;
    private string StyleText => to.ToString().ToUpperInvariant();

    public override string Title => $"Đổi Disk {disk.Number} từ {disk.Style.ToString().ToUpperInvariant()} sang {StyleText} (giữ dữ liệu)";

    public override void Project(VirtualDisk layout)
    {
        Require(!disk.IsBoot && !disk.IsSystem,
            "Disk Windows: dùng mbr2gpt (Microsoft) vì còn phải đổi chế độ khởi động BIOS → UEFI.");
        Require(to is DiskPartitionStyle.Gpt or DiskPartitionStyle.Mbr && disk.Style != to, $"Disk đã là {StyleText}.");
        Require(!layout.HasChanges, "Đổi kiểu bảng phải là thao tác duy nhất trên disk này trong hàng đợi.");

        ulong ss = Math.Max(disk.LogicalSectorSize, 512u);
        if (to == DiskPartitionStyle.Gpt)
        {
            ulong ent = (128UL * 128 + ss - 1) / ss;
            ulong head = (2 + ent) * ss, tail = (1 + ent) * ss;
            var bad = layout.Partitions.FirstOrDefault(p => p.Offset < head || p.End > disk.Size - tail);
            Require(bad is null,
                $"{bad?.Display} chồng vùng cấu trúc GPT: cần {head / 1024} KiB trống ở đầu và {tail / 1024} KiB ở cuối disk.");
            // GPT không có extended: các logical thành partition bình thường
            layout.Extended.Clear();
            foreach (var p in layout.Partitions) (p.IsLogical, p.EbrGap) = (false, 0);
        }
        else
        {
            var data = layout.Partitions.Where(p => !p.IsMsr).ToList();
            Require(data.Count <= 4, $"MBR chỉ chứa được 4 partition, disk có {data.Count}.");
            Require(data.All(p => p.End <= (ulong)uint.MaxValue * ss),
                $"Có partition vượt giới hạn {Bytes.Format((ulong)uint.MaxValue * ss)} của MBR.");
            var odd = data.FirstOrDefault(p => p.GptType is { } t
                && !MbrCompatibleGptTypes.Contains(t.Trim('{', '}'), StringComparer.OrdinalIgnoreCase));
            Require(odd is null, $"{odd?.Display}: loại partition GPT không có tương đương MBR.");
            layout.Partitions.RemoveAll(p => p.IsMsr);
        }
        foreach (var p in layout.Partitions) p.IsChanged = true;
        Affected = new AffectedRange(disk.Number, 0, disk.Size);
    }

    public override PlanStep ToPlanStep(string diskId) =>
        new("convert", diskId, 0, Size: disk.Size, Title: Title, NewDiskId: newDiskId, Style: to.ToString().ToLowerInvariant());

    protected override void Execute(OperationContext ctx, IProgress<double> progress, CancellationToken ct)
    {
        var before = ctx.Storage.GetPartitions(disk.Number);
        Require(before.All(p => !p.IsBoot && !p.IsSystem), "Disk có partition hệ thống/boot.");

        // Đổi kiểu bảng làm Windows coi mọi partition là volume mới → giữ lại ký tự ổ để trả về (tìm theo offset)
        var letters = new List<DetachedPaths>();
        try
        {
            foreach (var p in before.Where(p => !p.IsOffline && p.FileSystem is not null))
                letters.Add(DetachedPaths.Take(ctx, disk.Number, p));
            var layout = ctx.Core.ConvertDisk(disk.DevicePath, to.ToString().ToLowerInvariant(), newDiskId);
            ctx.Log($"Disk {disk.Number} giờ là {StyleText} ({layout.Partitions.Count} partition, ID {layout.DiskId})");
            progress.Report(0.7);
        }
        finally
        {
            foreach (var l in letters) l.Release();
        }
        progress.Report(1);
    }
}
