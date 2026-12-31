namespace PartitionForge.Models;

public enum DiskPartitionStyle : ushort
{
    Unknown = 0,
    Mbr = 1,
    Gpt = 2,
}

public sealed record PartitionInfo(
    uint DiskNumber,
    uint PartitionNumber,
    ulong Offset,
    ulong Size,
    char? DriveLetter,
    string? GptType,
    ushort? MbrType,
    bool IsSystem,
    bool IsBoot,
    bool IsHidden,
    bool IsOffline,
    string? FileSystem,
    string? Label,
    ulong? SizeRemaining,
    bool IsActive)
{
    public ulong End => Offset + Size;

    /// <summary>Vỏ extended (MBR) — chứa các partition logical, bản thân không có dữ liệu.</summary>
    public bool IsExtended => MbrType is 0x05 or 0x0F or 0x85;

    /// <summary>Partition hệ thống/boot: chặn xóa, format, di chuyển.</summary>
    public bool IsProtected => IsSystem || IsBoot;

    public string Letter => DriveLetter is { } c ? $"{c}:" : "";

    public string Display =>
        $"{(Letter.Length > 0 ? Letter + " " : "")}{(string.IsNullOrEmpty(Label) ? $"Partition {PartitionNumber}" : Label)}";

    public string SizeText => Bytes.Format(Size);
    public string OffsetText => $"{Offset / Bytes.MiB:N0} MiB";

    public string Flags => string.Join(", ", new[]
    {
        IsSystem ? "Hệ thống" : null,
        IsBoot ? "Windows" : null,
        IsActive ? "Active" : null,
        IsExtended ? "Extended" : null,
        IsHidden ? "Ẩn" : null,
        IsOffline ? "Offline" : null,
    }.Where(s => s is not null));

    /// <summary>Dung lượng đang dùng; null khi không đọc được (RAW, không có volume).</summary>
    public ulong? UsedBytes => SizeRemaining is { } free && free <= Size ? Size - free : null;

    public string UsedText => UsedBytes is { } used ? Bytes.Format(used) : "";

    /// <summary>Tỉ lệ đã dùng 0..1 cho thanh dung lượng.</summary>
    public double UsedFraction => Bytes.Fraction(UsedBytes, Size);
}

public sealed record DiskInfo(
    uint Number,
    string FriendlyName,
    ulong Size,
    DiskPartitionStyle Style,
    bool IsSystem,
    bool IsBoot,
    bool IsOffline,
    bool IsReadOnly,
    uint LogicalSectorSize,
    IReadOnlyList<PartitionInfo> Partitions,
    string? DiskId)
{
    /// <summary>Partition logical (theo offset) → vị trí EBR của nó. WMI không có thông tin này, core đọc từ disk.</summary>
    public IReadOnlyDictionary<ulong, ulong> EbrOffsets { get; init; } = new Dictionary<ulong, ulong>();

    public string DevicePath => $@"\\.\PhysicalDrive{Number}";

    /// <summary>Disk chứa Windows đang chạy. Partition không phải boot/system vẫn ghi sector được (sau khi Offline);
    /// partition boot (C:) phải xử lý ở chế độ PreOS.</summary>
    public bool IsProtected => IsSystem || IsBoot;

    /// <summary>Chuẩn hóa id: GPT = GUID không ngoặc, viết hoa; MBR = signature 8 hex.</summary>
    public static string NormalizeId(string id) => id.Trim().Trim('{', '}').ToUpperInvariant();

    public string Name => $"Disk {Number}";
    public string SizeText => Bytes.Format(Size);
    public string StyleText => Style.ToString().ToUpperInvariant();
    public string Header => $"{Name} · {SizeText} · {StyleText}";

    /// <summary>Tỉ lệ đã dùng 0..1 trên cả disk (partition không đọc được dung lượng tính là 0).</summary>
    public double UsedFraction => Bytes.Fraction(
        Partitions.Aggregate(0UL, (sum, p) => sum + (p.UsedBytes ?? 0)), Size);
}

public interface IWeighted
{
    double Weight { get; }

    /// <summary>Phần tử phụ (vd khe trống 1 MB do căn lề): chỉ cần một vạch hẹp, không chiếm chỗ của ô có nội dung.</summary>
    bool IsMinor { get; }
}

/// <summary>Một ô trên disk map: partition hoặc vùng trống.</summary>
public sealed class DiskSegment : IWeighted
{
    public required VirtualDisk Layout { get; init; }
    public VirtualPartition? Partition { get; init; }
    public required ulong Offset { get; init; }
    public required ulong Size { get; init; }

    public DiskInfo Disk => Layout.Disk;
    public bool IsUnallocated => Partition is null;
    public bool IsProtected => Partition?.IsProtected ?? false;
    public bool IsChanged => Partition?.IsChanged ?? false;
    public double Weight => Size;
    public bool IsMinor => IsUnallocated && Size < 64 * Bytes.MiB;

    /// <summary>Ký tự ổ ("C:"), rỗng nếu không có.</summary>
    public string Letter => Partition?.DriveLetter is { } c ? $"{c}:" : "";
    public bool HasLetter => Letter.Length > 0;

    /// <summary>Dòng tên trên ô: nhãn volume (hoặc định dạng) khi có ký tự ổ, tên partition khi không có.</summary>
    public string Caption => Partition is not { } p
        ? "Trống"
        : (p.IsChanged ? "✱ " : "")
          + (!HasLetter ? p.Display : string.IsNullOrEmpty(p.Label) ? p.FileSystem ?? "RAW" : p.Label);

    public string SizeText => Bytes.Format(Size);
    public double UsedFraction => Bytes.Fraction(Partition?.UsedBytes, Size);

    public string Title => Partition is { } p
        ? (p.IsChanged ? "✱ " : "") + p.Display
        : "Chưa phân vùng";

    public string Subtitle => Partition is { } p
        ? $"{Tags(p)}{p.FileSystem ?? "RAW"} · {(p.UsedBytes is { } used ? $"{Bytes.Format(used)} / " : "")}{Bytes.Format(p.Size)}"
        : (Layout.IsInsideExtended(Offset, Size) ? "Trống (extended) · " : "") + Bytes.Format(Size);

    private static string Tags(VirtualPartition p) =>
        (p.IsLogical ? "Logical · " : "") + (p.IsActive ? "Active · " : "") + (p.IsHidden ? "Ẩn · " : "");

    public static IReadOnlyList<DiskSegment> Build(VirtualDisk layout)
    {
        const ulong minGap = Bytes.MiB;
        var result = new List<DiskSegment>();
        ulong cursor = layout.UsableStart;
        foreach (var p in layout.Ordered)
        {
            if (p.Offset > cursor && p.Offset - cursor >= minGap)
                result.Add(new DiskSegment { Layout = layout, Offset = cursor, Size = p.Offset - cursor });
            result.Add(new DiskSegment { Layout = layout, Partition = p, Offset = p.Offset, Size = p.Size });
            cursor = Math.Max(cursor, p.End);
        }
        if (layout.UsableEnd > cursor && layout.UsableEnd - cursor >= minGap)
            result.Add(new DiskSegment { Layout = layout, Offset = cursor, Size = layout.UsableEnd - cursor });
        return result;
    }
}

public static class Bytes
{
    public const ulong MiB = 1UL << 20;
    public const ulong GiB = 1UL << 30;

    /// <summary>used/total trong khoảng 0..1; 0 khi không biết.</summary>
    public static double Fraction(ulong? used, ulong total) =>
        used is { } u && total > 0 ? Math.Min(1.0, (double)u / total) : 0;

    public static string Format(ulong bytes)
    {
        string[] units = ["B", "KB", "MB", "GB", "TB", "PB"];
        double v = bytes;
        int i = 0;
        while (v >= 1024 && i < units.Length - 1)
        {
            v /= 1024;
            i++;
        }
        return i == 0 ? $"{bytes} B" : $"{v:0.##} {units[i]}";
    }

    public static ulong AlignDown(ulong value, ulong alignment) => value / alignment * alignment;
}
