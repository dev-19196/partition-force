namespace PartitionForge.Models;

// JSON (camelCase) dùng chung với scripts/winpe/run-plan.ps1 — đổi tên trường phải sửa cả hai bên.

/// <param name="Kind">move | resize | delete | format | create | copy | clone | convert | label | active | hidden | logical
/// | merge | wipe | letter</param>
/// <param name="Value">active/hidden/logical: bật (true) hay tắt (false); wipe: xóa sạch cả disk.</param>
/// <param name="DiskId">Disk bị sửa (copy: disk ĐÍCH).</param>
/// <param name="Offset">Partition bị sửa (copy: vị trí ĐÍCH).</param>
/// <param name="Size">resize/create/merge: kích thước mới; move/copy/wipe: kích thước partition.</param>
/// <param name="SourceDiskId">copy: disk nguồn.</param>
/// <param name="SourceOffset">copy: vị trí partition nguồn; merge: partition bị gộp (sẽ bị xóa).</param>
/// <param name="Folder">merge: thư mục nhận file trong partition đích.</param>
/// <param name="Mode">wipe: zero | random | 3pass.</param>
/// <param name="Letter">letter: ký tự ổ mới, null = gỡ. WinPE sửa trong registry của Windows đang tắt.</param>
public sealed record PlanStep(
    string Kind,
    string DiskId,
    ulong Offset,
    ulong? NewOffset = null,
    ulong? Size = null,
    string? FileSystem = null,
    string? Label = null,
    string? Title = null,
    string? SourceDiskId = null,
    ulong? SourceOffset = null,
    bool? KeepGuid = null,
    string? Map = null,
    string? NewDiskId = null,
    string? Style = null,
    bool? Value = null,
    string? Folder = null,
    string? Mode = null,
    string? Letter = null);

public sealed record PlanBcd(string PeEntry, string DeviceEntry, string PreviousDefault);

public sealed record PreOsPlan(
    int Version,
    DateTime CreatedAt,
    string Firmware,
    string WimVolume,
    PlanBcd Bcd,
    IReadOnlyList<PlanStep> Steps,
    bool ShutdownAtEnd = false);

public sealed record PreOsResult(bool Ok, string Message, int Completed, int Total, DateTime? FinishedAt);

/// <summary>Khoảng byte trên một disk bị thao tác chạm tới (để chọn nơi đặt WinPE/journal an toàn).</summary>
public readonly record struct AffectedRange(uint DiskNumber, ulong Lo, ulong Hi)
{
    public bool Overlaps(uint disk, ulong lo, ulong hi) => disk == DiskNumber && lo < Hi && Lo < hi;
}
