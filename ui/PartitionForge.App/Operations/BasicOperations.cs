using PartitionForge.Models;

namespace PartitionForge.Operations;

/// <summary>
/// Đổi kích thước (giữ nguyên điểm bắt đầu). NTFS/ReFS: MSFT_Partition.Resize.
/// FAT32/exFAT: Rust core (Windows không resize được FAT) — mở rộng tới sức chứa của bảng FAT,
/// thu nhỏ khi phần bị cắt không có dữ liệu.
/// </summary>
public sealed class ResizePartitionOperation(uint diskNumber, ulong offset, string display, ulong newSize, FatLimits? fat = null)
    : PendingOperation
{
    public static bool IsFat(string? fs) => fs is "FAT32" or "exFAT" or "EXFAT";

    public override uint DiskNumber => diskNumber;
    public override bool SupportsPreOS => true;
    public override string Title => $"Resize {display} {At(offset)} (Disk {diskNumber}) → {Bytes.Format(newSize)}";

    public override void Project(VirtualDisk layout)
    {
        var p = layout.Find(offset);
        Require(newSize >= Bytes.MiB, "Kích thước tối thiểu 1 MiB.");
        if (p.UsedBytes is { } used)
            Require(newSize >= used, $"Không thu nhỏ dưới dung lượng đang dùng ({Bytes.Format(used)}).");
        if (newSize > p.Size)
            layout.EnsureFree(p.Offset, newSize, except: p, insideExtended: p.IsLogical);
        if (IsFat(p.FileSystem))
        {
            Require(!p.IsLogical, "Chưa hỗ trợ resize FAT32/exFAT trên partition logical.");
            if (fat is not null)
                Require(newSize >= fat.Min && newSize <= fat.Max,
                    $"{p.FileSystem}: kích thước hợp lệ {Bytes.Format(fat.Min)} – {Bytes.Format(fat.Max)} " +
                    "(nhỏ hơn cần dời dữ liệu; lớn hơn cần bảng FAT lớn hơn — sao lưu rồi format lại).");
        }
        Affected = new AffectedRange(diskNumber, offset, offset + Math.Max(p.Size, newSize));
        ulong? usedBefore = p.UsedBytes;
        p.Size = newSize;
        p.SizeRemaining = usedBefore is { } u ? newSize - u : null; // giữ đúng dung lượng đã dùng
        p.IsChanged = true;
    }

    public override PlanStep ToPlanStep(string diskId) =>
        new("resize", diskId, offset, Size: newSize, Title: Title);

    protected override void Execute(OperationContext ctx, IProgress<double> progress, CancellationToken ct)
    {
        uint number = Resolve(ctx, offset);
        var real = ctx.Storage.GetPartitions(DiskNumber).First(x => x.PartitionNumber == number);
        if (IsFat(real.FileSystem))
        {
            ExecuteFat(ctx, real);
            progress.Report(1);
            return;
        }
        var (min, max) = ctx.Storage.GetSupportedSize(DiskNumber, number);
        Require(newSize >= min && newSize <= max,
            $"Windows chỉ cho phép {Bytes.Format(min)} – {Bytes.Format(max)} cho {display}.");
        ctx.Storage.Resize(DiskNumber, number, newSize);
        progress.Report(1);
    }

    private void ExecuteFat(OperationContext ctx, PartitionInfo real)
    {
        Require(!real.IsBoot && !real.IsSystem, "Không resize FAT của partition hệ thống/boot (ESP) khi Windows đang chạy.");
        string device = $@"\\.\PhysicalDrive{DiskNumber}";
        var lim = ctx.Core.GetFatLimits(device, offset);
        Require(newSize >= lim.Min && newSize <= lim.Max,
            $"{real.FileSystem}: kích thước hợp lệ {Bytes.Format(lim.Min)} – {Bytes.Format(lim.Max)}.");

        // Offline để Windows không giữ cache boot sector/FAT cũ
        bool offlined = !real.IsOffline;
        if (offlined) ctx.Storage.SetOffline(DiskNumber, real.PartitionNumber, offline: true);
        try
        {
            ctx.Core.FatResize(device, offset, newSize);
            ctx.Log($"{real.FileSystem} {display}: {Bytes.Format(real.Size)} → {Bytes.Format(newSize)}");
        }
        finally
        {
            if (offlined) MovePartitionOperation.BringOnline(ctx, DiskNumber, offset);
        }
    }
}

public sealed class DeletePartitionOperation(uint diskNumber, ulong offset, string display) : PendingOperation
{
    public override uint DiskNumber => diskNumber;
    public override bool SupportsPreOS => true;
    public override string Title => $"Xóa {display} {At(offset)} (Disk {diskNumber})";

    public override void Project(VirtualDisk layout)
    {
        var p = layout.Find(offset);
        Require(!p.IsProtected, "Không xóa partition hệ thống/boot.");
        Affected = new AffectedRange(diskNumber, p.Offset, p.End);
        layout.Partitions.Remove(p);
    }

    public override PlanStep ToPlanStep(string diskId) => new("delete", diskId, offset, Title: Title);

    protected override void Execute(OperationContext ctx, IProgress<double> progress, CancellationToken ct)
    {
        uint number = Resolve(ctx, offset);
        ctx.Storage.DeletePartition(DiskNumber, number);
        progress.Report(1);
    }
}

public sealed class FormatPartitionOperation(uint diskNumber, ulong offset, string display, string fileSystem, string label)
    : PendingOperation
{
    public override uint DiskNumber => diskNumber;
    public override bool SupportsPreOS => true;
    public override string Title => $"Format {display} {At(offset)} → {fileSystem} \"{label}\"";

    private string WmiFileSystem => fileSystem == "REFS" ? "ReFS" : fileSystem;

    public override void Project(VirtualDisk layout)
    {
        var p = layout.Find(offset);
        Require(!p.IsProtected, "Không format partition hệ thống/boot.");
        Require(fileSystem is "NTFS" or "exFAT" or "FAT32" or "REFS", "File system phải là NTFS, exFAT, FAT32 hoặc ReFS.");
        Require(fileSystem != "FAT32" || p.Size <= 32UL * Bytes.GiB, "Windows chỉ format FAT32 tối đa 32 GB.");
        Affected = new AffectedRange(diskNumber, p.Offset, p.End);
        p.FileSystem = fileSystem;
        p.Label = label;
        p.SizeRemaining = null; // nội dung bị xóa → không còn biết dung lượng dùng
        p.IsChanged = true;
    }

    public override PlanStep ToPlanStep(string diskId) =>
        new("format", diskId, offset, FileSystem: WmiFileSystem, Label: label, Title: Title);

    protected override void Execute(OperationContext ctx, IProgress<double> progress, CancellationToken ct)
    {
        uint number = Resolve(ctx, offset);
        ctx.Storage.Format(DiskNumber, number, WmiFileSystem, label);
        progress.Report(1);
    }
}

public sealed class CreatePartitionOperation(uint diskNumber, ulong offset, ulong size, string fileSystem, string label)
    : PendingOperation
{
    public override uint DiskNumber => diskNumber;
    public override bool SupportsPreOS => true;
    public override string Title => $"Tạo partition {Bytes.Format(size)} {fileSystem} \"{label}\" {At(offset)} (Disk {diskNumber})";

    public override void Project(VirtualDisk layout)
    {
        Require(!layout.Disk.IsReadOnly && !layout.Disk.IsOffline, "Disk đang read-only hoặc offline.");
        Require(offset % Bytes.MiB == 0 && size % Bytes.MiB == 0, "Offset và kích thước phải căn 1 MiB.");
        if (layout.Disk.Style == DiskPartitionStyle.Mbr && !layout.IsInsideExtended(offset, size))
            Require(layout.Partitions.Count(p => !p.IsLogical) + layout.Extended.Count < 4, "MBR tối đa 4 partition primary (gồm extended).");
        // Vùng trống trong extended → Windows tạo partition logical
        bool logical = layout.IsInsideExtended(offset, size);
        layout.EnsureFree(offset, size, insideExtended: logical);
        Affected = new AffectedRange(diskNumber, offset, offset + size);
        layout.Partitions.Add(new VirtualPartition
        {
            DiskNumber = diskNumber,
            Offset = offset,
            Size = size,
            FileSystem = fileSystem,
            Label = label,
            IsLogical = logical,
            IsChanged = true,
        });
    }

    public override PlanStep ToPlanStep(string diskId) =>
        new("create", diskId, offset, Size: size, FileSystem: fileSystem, Label: label, Title: Title);

    protected override void Execute(OperationContext ctx, IProgress<double> progress, CancellationToken ct)
    {
        uint number = ctx.Storage.CreatePartition(DiskNumber, offset, size, assignDriveLetter: true);
        progress.Report(0.5);
        ctx.Storage.Format(DiskNumber, number, fileSystem, label);
        progress.Report(1);
    }
}
