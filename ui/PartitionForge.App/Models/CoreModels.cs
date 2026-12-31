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
    string Name);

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
public sealed record FatLimits(string Kind, ulong Current, ulong Min, ulong Max, ulong ClusterSize);

public sealed record CopyResult(uint Slot, ulong Offset, ulong Length, string? FileSystem);

public enum JournalPhase
{
    Copying,
    UpdatingTable,
}

public sealed record JournalInfo(
    uint Version,
    string DevicePath,
    string DiskId,
    CorePartitionStyle Style,
    uint Slot,
    ulong OldOffset,
    ulong NewOffset,
    ulong Length,
    ulong Chunk,
    JournalPhase Phase,
    ulong Done,
    ulong? Staged)
{
    public double Percent => Length == 0 ? 100 : 100.0 * Done / Length;
}
