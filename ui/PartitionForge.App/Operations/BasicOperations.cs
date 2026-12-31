using PartitionForge.Models;

namespace PartitionForge.Operations;

/// <summary>
/// Đổi kích thước (giữ nguyên điểm bắt đầu). NTFS/ReFS: MSFT_Partition.Resize.
/// FAT32/exFAT: Rust core (Windows không resize được FAT). Khi phần đuôi có file hoặc bảng FAT hết chỗ,
/// core dời dữ liệu và ghi lại bảng FAT, có journal.
/// </summary>
public sealed class ResizePartitionOperation(uint diskNumber, ulong offset, string display, ulong newSize, FatLimits? fat = null)
    : PendingOperation
{
    public static bool IsFat(string? fs) => fs is "FAT32" or "exFAT" or "EXFAT";

    private bool Relocates => fat is not null && !fat.InPlace(newSize);

    public override uint DiskNumber => diskNumber;
    public override bool SupportsPreOS => true;
    public override bool IsRawWrite => Relocates;
    public override string Title =>
        $"Resize {display} {At(offset)} (Disk {diskNumber}) → {Bytes.Format(newSize)}{(Relocates ? " [dời dữ liệu]" : "")}";

    public override void Project(VirtualDisk layout)
    {
        var p = layout.Find(offset);
        Require(newSize >= Bytes.MiB, "Kích thước tối thiểu 1 MiB.");
        if (p.UsedBytes is { } used)
            Require(newSize >= used, $"Không thu nhỏ dưới dung lượng đang dùng ({Bytes.Format(used)}).");
        if (newSize > p.Size)
            layout.EnsureFree(p.Offset, newSize, except: p, insideExtended: p.IsLogical);
        if (newSize > p.Size && p.IsLogical)
            Require(!layout.Partitions.Any(o => o.IsLogical && o.Offset > p.Offset && o.Offset - o.EbrGap < p.Offset + newSize),
                "Phải chừa chỗ trống ngay trước partition logical phía sau (chỗ của EBR).");
        if (IsFat(p.FileSystem) && fat is not null)
            Require(newSize >= fat.Min && newSize <= fat.Max,
                $"{p.FileSystem}: kích thước hợp lệ {Bytes.Format(fat.Min)} – {Bytes.Format(fat.Max)}.");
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
            ExecuteFat(ctx, real, progress);
            progress.Report(1);
            return;
        }
        var (min, max) = ctx.Storage.GetSupportedSize(DiskNumber, number);
        Require(newSize >= min && newSize <= max,
            $"Windows chỉ cho phép {Bytes.Format(min)} – {Bytes.Format(max)} cho {display}.");
        ctx.Storage.Resize(DiskNumber, number, newSize);
        progress.Report(1);
    }

    private void ExecuteFat(OperationContext ctx, PartitionInfo real, IProgress<double> progress)
    {
        Require(!real.IsBoot && !real.IsSystem, "Không resize FAT của partition hệ thống/boot (ESP) khi Windows đang chạy.");
        string device = $@"\\.\PhysicalDrive{DiskNumber}";
        var lim = ctx.Core.GetFatLimits(device, offset);
        Require(newSize >= lim.Min && newSize <= lim.Max,
            $"{real.FileSystem}: kích thước hợp lệ {Bytes.Format(lim.Min)} – {Bytes.Format(lim.Max)}.");
        string journal = Journals.Prepare(ctx, "fat", DiskNumber, ctx.Storage.GetPartitions(DiskNumber),
            offset, offset + Math.Max(real.Size, newSize));

        var letters = DetachedPaths.Take(ctx, DiskNumber, real, journal);
        try
        {
            ctx.Core.FatResize(device, offset, newSize, journal, progress);
            ctx.Log($"{real.FileSystem} {display}: {Bytes.Format(real.Size)} → {Bytes.Format(newSize)}");
        }
        finally
        {
            if (Journals.IsPending(journal))
            {
                ctx.Log($"{display} chưa dùng được vì thao tác chưa xong — mở lại PartitionForge để chạy tiếp.");
            }
            else
            {
                letters.Release();
                Journals.ForgetPaths(journal);
            }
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
            EbrGap = logical ? VirtualDisk.MaxEbrGap : 0,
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
