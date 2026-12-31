using PartitionForge.Models;

namespace PartitionForge.Operations;

/// <summary>Một partition nguồn và vị trí của nó trên disk đích.</summary>
public sealed record CloneItem(VirtualPartition Source, ulong DstOffset);

/// <summary>Kết quả tính toán bố cục clone.</summary>
/// <param name="Extend">Partition co giãn theo disk đích (null = giữ nguyên mọi vị trí).</param>
/// <param name="ExtendToSize">Đích lớn hơn: kích thước có thể mở rộng tới (0 = không mở rộng).</param>
/// <param name="ShrinkTo">Đích nhỏ hơn: phải thu nhỏ <paramref name="Extend"/> trên NGUỒN xuống kích thước này trước khi clone (0 = không).</param>
public sealed record ClonePlan(IReadOnlyList<CloneItem> Items, VirtualPartition? Extend, ulong ExtendToSize, ulong ShrinkTo, ulong DstEnd)
{
    /// <summary>
    /// Giữ nguyên vị trí các partition tới (và gồm) <paramref name="extend"/>; các partition SAU nó (thường là Recovery)
    /// được dời về sát cuối disk đích. Đích lớn hơn → khoảng trống nằm ngay sau <paramref name="extend"/>;
    /// đích nhỏ hơn → <paramref name="extend"/> được thu nhỏ (không dưới <paramref name="minSizes"/>).
    /// </summary>
    public static ClonePlan Compute(DiskInfo source, IReadOnlyList<VirtualPartition> parts, DiskInfo target,
        VirtualPartition? extend, IReadOnlyDictionary<ulong, ulong>? minSizes = null)
    {
        ulong dstEnd = source.Style == DiskPartitionStyle.Gpt
            ? Bytes.AlignDown(target.Size - Bytes.MiB, Bytes.MiB)
            : Bytes.AlignDown(Math.Min(target.Size, (ulong)uint.MaxValue * Math.Max(target.LogicalSectorSize, 512u)), Bytes.MiB);

        var ordered = parts.OrderBy(p => p.Offset).ToList();
        ulong srcLastEnd = ordered.Max(p => p.End);
        int idx = extend is null ? -1 : ordered.FindIndex(p => ReferenceEquals(p, extend));

        if (idx < 0)
        {
            if (srcLastEnd > dstEnd)
                throw new InvalidOperationException(
                    $"Disk đích quá nhỏ: dữ liệu nguồn kéo tới {Bytes.Format(srcLastEnd)}, đích dùng được {Bytes.Format(dstEnd)}. " +
                    "Chọn một partition để thu nhỏ.");
            return new ClonePlan(ordered.Select(p => new CloneItem(p, p.Offset)).ToList(), null, 0, 0, dstEnd);
        }

        var items = new List<CloneItem>();
        foreach (var p in ordered.Take(idx)) items.Add(new CloneItem(p, p.Offset));

        // Các partition phía sau giữ nguyên khoảng cách tương đối, dời về sát cuối disk đích
        var after = ordered.Skip(idx + 1).ToList();
        ulong flexEnd = dstEnd;
        var afterItems = new List<CloneItem>();
        if (after.Count > 0)
        {
            ulong span = srcLastEnd - after[0].Offset;
            if (span + extend!.Offset >= dstEnd)
                throw new InvalidOperationException("Disk đích quá nhỏ cho các partition phía sau partition được chọn.");
            ulong newStart = Bytes.AlignDown(dstEnd - span, Bytes.MiB);
            long shift = (long)newStart - (long)after[0].Offset;
            afterItems.AddRange(after.Select(p => new CloneItem(p, (ulong)((long)p.Offset + shift))));
            flexEnd = newStart;
            flexEnd -= after[0].EbrGap; // logical ngay sau: chừa chỗ cho EBR của nó
            if (flexEnd <= extend.Offset)
                throw new InvalidOperationException("Disk đích quá nhỏ cho các partition phía sau partition được chọn.");
        }

        ulong room = flexEnd - extend!.Offset;
        ulong extendTo = 0, shrinkTo = 0;
        var flexItem = extend;
        if (room < extend.Size)
        {
            // đích nhỏ hơn: thu nhỏ trên nguồn trước (căn 1 MiB)
            shrinkTo = Bytes.AlignDown(room, Bytes.MiB);
            ulong min = minSizes is not null && minSizes.TryGetValue(extend.Offset, out var m) ? m : extend.UsedBytes ?? extend.Size;
            if (shrinkTo < min)
                throw new InvalidOperationException(
                    $"Disk đích quá nhỏ: {extend.Display} phải thu xuống {Bytes.Format(shrinkTo)}, " +
                    $"nhưng chỉ thu được tới {Bytes.Format(min)}. Xóa bớt dữ liệu hoặc chọn disk lớn hơn.");
            flexItem = extend.Clone();
            flexItem.Size = shrinkTo;
            flexItem.SizeRemaining = extend.UsedBytes is { } u ? shrinkTo - u : null;
        }
        else if (room > extend.Size)
        {
            extendTo = room;
        }
        items.Add(new CloneItem(flexItem, flexItem.Offset));
        items.AddRange(afterItems);
        return new ClonePlan(items, extend, extendTo, shrinkTo, dstEnd);
    }
}

/// <summary>
/// Clone disk: bảng phân vùng mới cùng kiểu trên disk đích + copy từng partition (Rust core).
/// - <c>keepIds</c> = true: disk GUID/signature và GUID partition y hệt nguồn → boot được từ disk mới,
///   nhưng hai disk trùng id: phải tháo disk cũ; thao tác phải đứng cuối hàng đợi.
/// - <c>keepIds</c> = false: id mới (biết trước, do app sinh) → dùng song song hai disk.
/// Nguồn là disk Windows đang chạy → chế độ PreOS.
/// </summary>
public sealed class CloneDiskOperation(DiskInfo source, ClonePlan plan, DiskInfo target, string newDiskId, bool keepIds)
    : PendingOperation
{
    private readonly ulong _totalBytes = plan.Items.Aggregate(0UL, (sum, i) => sum + i.Source.Size);

    public override bool IsRawWrite => true;
    public override bool RequiresPreOS => source.IsBoot;
    public override bool MustBeLast => keepIds;
    public override bool SupportsPreOS => true;
    public override uint DiskNumber => target.Number;
    public bool KeepIds => keepIds;
    public string NewDiskId => newDiskId;

    public override string Title =>
        $"Clone Disk {source.Number} → Disk {target.Number} ({plan.Items.Count} partition, {Bytes.Format(_totalBytes)})" +
        (keepIds ? " [giữ ID]" : " [ID mới]") + (RequiresPreOS ? " [PreOS]" : "");

    private string MapString => string.Join(",", plan.Items.Select(i => $"{i.Source.Offset}:{i.DstOffset}"));

    public override void Project(VirtualDisk layout)
    {
        Require(source.Number != target.Number, "Nguồn và đích là cùng một disk.");
        Require(!target.IsReadOnly && !target.IsOffline, "Disk đích read-only hoặc offline.");
        Require(!target.IsBoot && !target.IsSystem, "Disk đích đang chạy Windows.");
        Require(source.LogicalSectorSize == target.LogicalSectorSize,
            $"Sector khác nhau ({source.LogicalSectorSize} vs {target.LogicalSectorSize} byte).");
        Require(layout.Partitions.All(p => p.IsMsr),
            "Disk đích phải trống — thêm thao tác Xóa cho các partition của disk đích trước.");

        layout.Partitions.Clear();
        foreach (var it in plan.Items)
        {
            layout.Partitions.Add(new VirtualPartition
            {
                DiskNumber = target.Number,
                Offset = it.DstOffset,
                Size = it.Source.Size,
                FileSystem = it.Source.FileSystem,
                Label = it.Source.Label,
                SizeRemaining = it.Source.SizeRemaining,
                GptType = it.Source.GptType,
                IsLogical = it.Source.IsLogical,
                EbrGap = it.Source.EbrGap,
                IsChanged = true,
            });
        }
        layout.Extended.Clear();
        var logical = layout.Partitions.Where(p => p.IsLogical).ToList();
        if (logical.Count > 0)
        {
            // Như core: extended kéo tới partition primary kế tiếp hoặc cuối disk, để logical cuối còn mở rộng được
            var primaries = layout.Partitions.Where(p => !p.IsLogical).ToList();
            Require(primaries.Count < 4, "MBR tối đa 4 partition primary (gồm extended).");
            ulong last = logical.Max(p => p.End);
            ulong end = primaries.Where(p => p.Offset >= last).Select(p => p.Offset)
                .DefaultIfEmpty(Bytes.AlignDown(layout.UsableEnd, Bytes.MiB)).Min();
            layout.SetExtended(logical.Min(p => p.Offset - p.EbrGap), last, end, primaries);
        }
        Affected = new AffectedRange(target.Number, 0, target.Size);
    }

    public override PlanStep ToPlanStep(string diskId) =>
        new("clone", diskId, 0, Size: target.Size, Title: Title,
            SourceDiskId: source.DiskId, KeepGuid: keepIds, Map: MapString, NewDiskId: newDiskId);

    protected override void Execute(OperationContext ctx, IProgress<double> progress, CancellationToken ct)
    {
        Require(!source.IsBoot, "Clone disk Windows đang chạy chỉ thực hiện ở chế độ PreOS.");

        // Core khóa các volume nguồn trong lúc copy để dữ liệu nhất quán
        ctx.Core.CloneDisk(source.DevicePath, target.DevicePath,
            plan.Items.Select(i => (i.Source.Offset, i.DstOffset)), newDiskId, keepIds, progress, ct);
        ctx.Log($"Đã clone {plan.Items.Count} partition sang Disk {target.Number}");

        if (keepIds)
        {
            ctx.Log("Disk đích trùng ID với nguồn: Windows sẽ tự đưa một disk về Offline. Tắt máy và tháo disk cũ.");
            return;
        }
        // Chờ Windows nhận bảng mới để thao tác resize phía sau tìm được partition
        var last = plan.Items[^1].DstOffset;
        for (int i = 0; i < 20 && ctx.Storage.FindPartitionNumberByOffset(target.Number, last) is null; i++)
            Thread.Sleep(500);
    }
}
