using PartitionForge.Models;

namespace PartitionForge.Operations;

/// <summary>Đổi nhãn volume (MSFT_Volume.SetFileSystemLabel).</summary>
public sealed class SetLabelOperation(uint diskNumber, ulong offset, string display, string label) : PendingOperation
{
    public override uint DiskNumber => diskNumber;
    public override bool SupportsPreOS => true;
    public override string Title => $"Đổi nhãn {display} {At(offset)} → \"{label}\"";

    public override void Project(VirtualDisk layout)
    {
        var p = layout.Find(offset);
        Require(p.FileSystem is not null, "Partition chưa có file system.");
        Require(label.Length <= (p.FileSystem is "NTFS" or "ReFS" or "REFS" ? 32 : 11),
            "Nhãn quá dài (NTFS tối đa 32 ký tự, FAT/exFAT tối đa 11).");
        p.Label = label;
        p.IsChanged = true;
        Affected = new AffectedRange(diskNumber, p.Offset, p.End);
    }

    public override PlanStep ToPlanStep(string diskId) => new("label", diskId, offset, Label: label, Title: Title);

    protected override void Execute(OperationContext ctx, IProgress<double> progress, CancellationToken ct)
    {
        ctx.Storage.SetLabel(DiskNumber, Resolve(ctx, offset), label);
        progress.Report(1);
    }
}

/// <summary>
/// Đổi hoặc gỡ ký tự ổ. Trong WinPE: sửa ánh xạ ký tự ổ trong registry của Windows đang tắt, có hiệu lực khi khởi động lại.
/// </summary>
public sealed class ChangeLetterOperation(uint diskNumber, ulong offset, string display, char? oldLetter, char? newLetter)
    : PendingOperation
{
    public override uint DiskNumber => diskNumber;
    public override bool SupportsPreOS => true;
    public override string Title => newLetter is { } n
        ? $"Đổi ký tự {display} {At(offset)}: {(oldLetter is { } o ? $"{o}:" : "(không)")} → {n}:"
        : $"Gỡ ký tự ổ {oldLetter}: của {display}";

    public override void Project(VirtualDisk layout)
    {
        var p = layout.Find(offset);
        Require(!p.IsProtected, "Không đổi ký tự ổ của partition hệ thống/boot.");
        Require(p.FileSystem is not null, "Partition chưa có file system.");
        if (newLetter is { } n) Require(n is >= 'D' and <= 'Z', "Ký tự ổ hợp lệ: D–Z.");
        p.DriveLetter = newLetter;
        p.IsChanged = true;
        Affected = new AffectedRange(diskNumber, p.Offset, p.End);
    }

    public override PlanStep ToPlanStep(string diskId) =>
        new("letter", diskId, offset, Title: Title, Letter: newLetter is { } n ? char.ToUpperInvariant(n).ToString() : null);

    protected override void Execute(OperationContext ctx, IProgress<double> progress, CancellationToken ct)
    {
        uint number = Resolve(ctx, offset);
        if (newLetter is { } n)
            Require(!ctx.Storage.UsedLetters().Contains(char.ToUpperInvariant(n)), $"Ký tự {n}: đang được dùng.");
        var current = ctx.Storage.GetPartitions(DiskNumber).First(x => x.PartitionNumber == number).DriveLetter;
        if (current is { } c) ctx.Storage.RemoveLetter(DiskNumber, number, c);
        if (newLetter is { } l) ctx.Storage.AssignLetter(DiskNumber, number, char.ToUpperInvariant(l));
        progress.Report(1);
    }
}

/// <summary>Đặt / bỏ cờ Active (MBR). Đặt Active cho một partition sẽ bỏ cờ ở partition khác.</summary>
public sealed class SetActiveOperation(uint diskNumber, ulong offset, string display, bool active) : PendingOperation
{
    public override uint DiskNumber => diskNumber;
    public override bool SupportsPreOS => true;
    public override string Title => $"{(active ? "Đặt" : "Bỏ")} Active {display} {At(offset)} (Disk {diskNumber})";

    public override void Project(VirtualDisk layout)
    {
        Require(layout.Disk.Style == DiskPartitionStyle.Mbr, "Cờ Active chỉ có trên disk MBR.");
        var p = layout.Find(offset);
        Require(!p.IsLogical, "Partition logical không thể Active.");
        Require(p.IsActive != active, active ? "Partition đã Active." : "Partition không Active.");
        if (active)
            foreach (var o in layout.Partitions.Where(o => o.IsActive)) { o.IsActive = false; o.IsChanged = true; }
        p.IsActive = active;
        p.IsChanged = true;
        Affected = new AffectedRange(diskNumber, 0, Bytes.MiB); // chỉ sửa sector 0
    }

    public override PlanStep ToPlanStep(string diskId) =>
        new("active", diskId, offset, Title: Title, Value: active);

    protected override void Execute(OperationContext ctx, IProgress<double> progress, CancellationToken ct)
    {
        ctx.Storage.SetAttributes(DiskNumber, Resolve(ctx, offset), isActive: active);
        progress.Report(1);
    }
}

/// <summary>Ẩn / hiện partition (MBR: đổi type ẩn; GPT: thuộc tính hidden). Ẩn sẽ gỡ ký tự ổ.</summary>
public sealed class SetHiddenOperation(uint diskNumber, ulong offset, string display, bool hidden) : PendingOperation
{
    public override uint DiskNumber => diskNumber;
    public override bool SupportsPreOS => true;
    public override string Title => $"{(hidden ? "Ẩn" : "Hiện")} {display} {At(offset)} (Disk {diskNumber})";

    public override void Project(VirtualDisk layout)
    {
        var p = layout.Find(offset);
        Require(!p.IsProtected, "Không ẩn/hiện partition hệ thống/boot.");
        Require(p.IsHidden != hidden, hidden ? "Partition đã ẩn." : "Partition không ẩn.");
        p.IsHidden = hidden;
        if (hidden) p.DriveLetter = null;
        p.IsChanged = true;
        Affected = new AffectedRange(diskNumber, p.Offset, p.End);
    }

    public override PlanStep ToPlanStep(string diskId) =>
        new("hidden", diskId, offset, Title: Title, Value: hidden);

    protected override void Execute(OperationContext ctx, IProgress<double> progress, CancellationToken ct)
    {
        uint number = Resolve(ctx, offset);
        var p = ctx.Storage.GetPartitions(DiskNumber).First(x => x.PartitionNumber == number);
        if (hidden && p.DriveLetter is { } l) ctx.Storage.RemoveLetter(DiskNumber, number, l);
        ctx.Storage.SetAttributes(DiskNumber, number, isHidden: hidden);
        progress.Report(1);
    }
}

/// <summary>
/// Đổi Primary ⇄ Logical (MBR) bằng Rust core: chỉ sửa MBR/EBR, dữ liệu không di chuyển.
/// Primary → Logical: cần ≥ 1 sector trống ngay trước partition (cho EBR) và nằm liền kề vùng extended.
/// Logical → Primary: chỉ logical đầu hoặc cuối của extended, và còn entry primary trống.
/// </summary>
public sealed class ToggleLogicalOperation(DiskInfo disk, ulong offset, string display, bool toLogical) : PendingOperation
{
    public override uint DiskNumber => disk.Number;
    public override bool IsRawWrite => true;
    public override bool SupportsPreOS => true;
    public override string Title => $"Đổi {display} {At(offset)} sang {(toLogical ? "logical" : "primary")} (Disk {disk.Number})";

    public override void Project(VirtualDisk layout)
    {
        Require(layout.Disk.Style == DiskPartitionStyle.Mbr, "Primary/Logical chỉ có trên disk MBR.");
        var p = layout.Find(offset);
        Require(!p.IsSystem, "Không đổi partition hệ thống.");
        var ordered = layout.Ordered.ToList();
        int idx = ordered.IndexOf(p);

        if (toLogical)
        {
            Require(!p.IsLogical, "Partition đã là logical.");
            Require(!p.IsActive, "Partition đang Active — bỏ Active trước.");
            ulong prevEnd = idx > 0 ? ordered[idx - 1].End : layout.SectorSize;
            Require(p.Offset - prevEnd >= layout.SectorSize, "Không còn chỗ trống ngay trước partition để đặt EBR.");
            if (layout.Extended.FirstOrDefault() is { Hi: > 0 } e)
            {
                ulong lo = Math.Min(p.End, e.Lo), hi = Math.Max(p.Offset, e.Hi);
                Require(!ordered.Any(o => !o.IsLogical && !ReferenceEquals(o, p) && o.Offset < hi && lo < o.End),
                    "Có partition primary nằm giữa partition này và vùng extended.");
            }
        }
        else
        {
            Require(p.IsLogical, "Partition không phải logical.");
            var logical = ordered.Where(o => o.IsLogical).ToList();
            Require(ReferenceEquals(logical[0], p) || ReferenceEquals(logical[^1], p),
                "Chỉ đổi được partition logical đầu hoặc cuối vùng extended.");
            int primaries = ordered.Count(o => !o.IsLogical) + (logical.Count > 1 ? 1 : 0);
            Require(primaries < 4, "MBR đã đủ 4 entry primary (gồm extended).");
        }
        p.IsLogical = toLogical;
        p.EbrGap = toLogical ? layout.SectorSize : 0; // core đặt EBR ở sector ngay trước
        p.IsChanged = true;
        layout.RecomputeExtended();
        Affected = new AffectedRange(disk.Number, 0, Bytes.MiB); // chỉ sửa MBR/EBR (sector nằm ngoài volume)
    }

    public override PlanStep ToPlanStep(string diskId) =>
        new("logical", diskId, offset, Title: Title, Value: toLogical);

    protected override void Execute(OperationContext ctx, IProgress<double> progress, CancellationToken ct)
    {
        Resolve(ctx, offset); // partition phải còn ở vị trí cũ
        ctx.Core.SetLogical(disk.DevicePath, offset, toLogical);
        ctx.Log($"Đã đổi {display} sang {(toLogical ? "logical" : "primary")}");
        // Windows đọc lại bảng: partition number đổi, volume giữ nguyên (cùng signature + offset)
        for (int i = 0; i < 10 && ctx.Storage.FindPartitionNumberByOffset(disk.Number, offset) is null; i++)
            Thread.Sleep(500);
        progress.Report(1);
    }
}
