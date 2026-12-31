namespace PartitionForge.Models;

// Khớp với JSON (camelCase) do pforge_core trả về.

public enum CorePartitionStyle
{
    Mbr,
    Gpt,
}

public sealed record CorePartition(
    uint Slot,
    ulong Offset,
    ulong Length,
    string TypeId,
    string? UniqueId,
    string Name,
    ulong? EbrOffset = null);

public sealed record DiskLayout(
    CorePartitionStyle Style,
    string DiskId,
    uint SectorSize,
    ulong DiskSize,
    ulong UsableStart,
    ulong UsableEnd,
    IReadOnlyList<CorePartition> Partitions);

public sealed record ScanReport(
    ulong Offset,
    ulong Length,
    ulong Scanned,
    IReadOnlyList<ulong> BadSectors,
    bool Truncated,
    bool Cancelled);

/// <param name="Kind">"Fat32" | "ExFat"</param>
/// <param name="Min">Nhỏ nhất nếu dời dữ liệu ở đuôi vào chỗ trống phía trước.</param>
/// <param name="Max">Lớn nhất nếu nới bảng FAT (chưa xét chỗ trống trên disk).</param>
/// <param name="MinInPlace">Nhỏ nhất mà không phải dời dữ liệu.</param>
/// <param name="MaxInPlace">Lớn nhất mà bảng FAT hiện có còn chứa được.</param>
public sealed record FatLimits(
    string Kind, ulong Current, ulong Min, ulong Max, ulong MinInPlace, ulong MaxInPlace, ulong ClusterSize)
{
    /// <summary>Kích thước này làm được mà không dời dữ liệu (khớp FatLimits::in_place trong core).</summary>
    public bool InPlace(ulong size) => size >= MinInPlace && size <= Math.Max(MaxInPlace, Current) + ClusterSize;
}

public sealed record CopyResult(uint Slot, ulong Offset, ulong Length, string? FileSystem);

/// <summary>Thao tác dở dang. <paramref name="Kind"/> = "move" (di chuyển) hoặc "fat" (resize FAT có dời dữ liệu).</summary>
/// <param name="OldOffset">move: vị trí cũ.</param>
/// <param name="NewOffset">move: vị trí mới.</param>
/// <param name="Offset">fat: vị trí partition (không đổi).</param>
public sealed record JournalInfo(
    string Kind,
    string DevicePath,
    string DiskId,
    ulong OldOffset = 0,
    ulong NewOffset = 0,
    ulong Length = 0,
    ulong Done = 0,
    ulong Offset = 0,
    ulong OldLength = 0,
    ulong NewLength = 0)
{
    public bool IsFat => Kind == "fat";

    /// <summary>Các vị trí partition có thể đang nằm (bảng phân vùng có thể đã hoặc chưa được cập nhật).</summary>
    public ulong[] PossibleOffsets => IsFat ? [Offset] : [OldOffset, NewOffset];

    public ulong FinalOffset => IsFat ? Offset : NewOffset;

    public string Describe => IsFat
        ? $"đổi kích thước FAT ({Bytes.Format(OldLength)} → {Bytes.Format(NewLength)}), dữ liệu đã dời xong, còn cập nhật bảng FAT"
        : $"di chuyển partition ({(Length == 0 ? 100 : 100.0 * Done / Length):0.#}%)";
}
