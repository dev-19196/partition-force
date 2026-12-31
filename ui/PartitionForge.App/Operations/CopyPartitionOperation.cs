using PartitionForge.Models;

namespace PartitionForge.Operations;

/// <summary>
/// Sao chép partition sang vùng trống (cùng disk hoặc disk khác) bằng Rust core.
/// Nguồn được Offline trong lúc copy để dữ liệu nhất quán. Nguồn là ổ Windows đang chạy → chế độ PreOS.
/// Thao tác thuộc disk ĐÍCH (bố cục ảo của disk đích có thêm partition mới).
/// </summary>
public sealed class CopyPartitionOperation(
    DiskInfo source,
    VirtualPartition sourcePartition,
    DiskInfo target,
    ulong targetOffset,
    bool keepGuid) : PendingOperation
{
    private readonly ulong _srcOffset = sourcePartition.Offset;
    private readonly ulong _size = sourcePartition.Size;
    private readonly string _display = sourcePartition.Display;
    private readonly bool _srcIsBoot = sourcePartition.IsBoot;
    private readonly string? _fileSystem = sourcePartition.FileSystem;
    private readonly string? _label = sourcePartition.Label;
    private readonly ulong? _used = sourcePartition.UsedBytes;

    public override bool IsRawWrite => true;
    public override bool RequiresPreOS => _srcIsBoot;
    public override bool SupportsPreOS => true;
    public override uint DiskNumber => target.Number;

    public override string Title =>
        $"Sao chép {_display} (Disk {source.Number} {At(_srcOffset)}) → Disk {target.Number} {At(targetOffset)}" +
        (keepGuid ? " [giữ GUID]" : "") + (_srcIsBoot ? " [PreOS]" : "");

    public override void Project(VirtualDisk layout)
    {
        Require(!target.IsReadOnly && !target.IsOffline, "Disk đích read-only hoặc offline.");
        Require(source.LogicalSectorSize == target.LogicalSectorSize,
            $"Sector khác nhau ({source.LogicalSectorSize} vs {target.LogicalSectorSize} byte): copy thô sẽ hỏng file system.");
        Require(!(keepGuid && source.Number == target.Number), "Không giữ GUID khi copy trên cùng disk.");
        Require(targetOffset % Bytes.MiB == 0, "Vị trí đích phải căn 1 MiB.");
        if (layout.Disk.Style == DiskPartitionStyle.Mbr)
            Require(layout.Partitions.Count(p => !p.IsLogical) + layout.Extended.Count < 4, "MBR đích đã đủ 4 entry primary.");
        layout.EnsureFree(targetOffset, _size);

        Affected = new AffectedRange(target.Number, targetOffset, targetOffset + _size);
        layout.Partitions.Add(new VirtualPartition
        {
            DiskNumber = target.Number,
            Offset = targetOffset,
            Size = _size,
            FileSystem = _fileSystem,
            Label = string.IsNullOrEmpty(_label) ? $"Bản sao {_display}" : _label,
            SizeRemaining = _used is { } u ? _size - u : null,
            IsChanged = true,
        });
    }

    public override PlanStep ToPlanStep(string diskId) =>
        new("copy", diskId, targetOffset, Size: _size, Title: Title,
            SourceDiskId: source.DiskId, SourceOffset: _srcOffset, KeepGuid: keepGuid);

    protected override void Execute(OperationContext ctx, IProgress<double> progress, CancellationToken ct)
    {
        Require(!_srcIsBoot, "Sao chép ổ Windows đang chạy chỉ thực hiện ở chế độ PreOS.");

        var src = ctx.Storage.GetPartitions(source.Number).FirstOrDefault(p => p.Offset == _srcOffset)
                  ?? throw new InvalidOperationException($"Không thấy partition nguồn tại {At(_srcOffset)} trên Disk {source.Number}.");
        Require(src.Size == _size, "Partition nguồn đã đổi kích thước so với lúc lên lịch.");
        Require(!src.IsBoot, "Không copy ổ Windows đang chạy (dữ liệu không nhất quán) — dùng chế độ PreOS.");

        bool wasOnline = !src.IsOffline;
        // ESP/System Reserved không cho Offline qua WMI và hầu như không bị ghi khi đang chạy → copy trực tiếp
        if (wasOnline && !src.IsSystem)
        {
            ctx.Log($"Offline partition nguồn {src.PartitionNumber} để dữ liệu nhất quán");
            ctx.Storage.SetOffline(source.Number, src.PartitionNumber, offline: true);
        }
        try
        {
            var r = ctx.Core.CopyPartition(source.DevicePath, _srcOffset, target.DevicePath, targetOffset, keepGuid, progress, ct);
            ctx.Log($"Đã tạo bản sao ở slot {r.Slot} ({r.FileSystem ?? "FS không rõ"})");
        }
        finally
        {
            if (wasOnline && !src.IsSystem)
                ctx.Storage.SetOffline(source.Number, src.PartitionNumber, offline: false);
        }

        // Bản sao có thể còn offline nếu chính sách SAN của Windows là OfflineShared → đưa online
        MovePartitionOperation.BringOnline(ctx, target.Number, targetOffset);
    }
}
