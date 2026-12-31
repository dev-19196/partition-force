using System.Runtime.InteropServices;
using System.Text.Json;
using System.Text.Json.Serialization;
using PartitionForge.Models;
using PartitionForge.Native;

namespace PartitionForge.Services;

public sealed class CoreException(string message) : Exception(message);

/// <summary>Bọc pforge_core. Các hàm đều blocking — gọi từ Task.Run.</summary>
public sealed class CoreService
{
    private static readonly JsonSerializerOptions Json = new(JsonSerializerDefaults.Web)
    {
        Converters = { new JsonStringEnumConverter(JsonNamingPolicy.CamelCase) },
    };

    public string Version => TakeString(CoreNative.pf_version());

    public DiskLayout ReadLayout(string devicePath) =>
        Deserialize<DiskLayout>(TakeString(CoreNative.pf_read_layout(devicePath)));

    /// <summary>Bổ sung vị trí EBR cho disk MBR có logical. Không đọc được thì trả lại disk như cũ.</summary>
    public DiskInfo WithEbrOffsets(DiskInfo disk)
    {
        if (!disk.Partitions.Any(p => p.IsExtended)) return disk;
        try
        {
            var ebrs = ReadLayout(disk.DevicePath).Partitions.Where(p => p.EbrOffset is not null)
                .ToDictionary(p => p.Offset, p => p.EbrOffset!.Value);
            return disk with { EbrOffsets = ebrs };
        }
        catch (CoreException)
        {
            return disk;
        }
    }

    public void ValidateMove(string devicePath, uint slot, ulong newOffset) =>
        Check(CoreNative.pf_validate_move(devicePath, slot, newOffset));

    public void MovePartition(string devicePath, uint slot, ulong newOffset, string journalPath,
        IProgress<double>? progress, CancellationToken ct = default)
    {
        CoreNative.ProgressCallback cb = MakeCallback(progress, ct);
        int rc = CoreNative.pf_move_partition(devicePath, slot, newOffset, 0, journalPath, cb, IntPtr.Zero);
        GC.KeepAlive(cb);
        Check(rc);
    }

    /// <summary>Sao chép partition; bảng đích chỉ đổi khi copy xong. Hủy → OperationCanceledException.</summary>
    public CopyResult CopyPartition(string srcPath, ulong srcOffset, string dstPath, ulong dstOffset, bool keepGuid,
        IProgress<double>? progress, CancellationToken ct = default)
    {
        CoreNative.ProgressCallback cb = MakeCallback(progress, ct);
        IntPtr p = CoreNative.pf_copy_partition(srcPath, srcOffset, dstPath, dstOffset, keepGuid ? 1 : 0, cb, IntPtr.Zero);
        GC.KeepAlive(cb);
        if (p == IntPtr.Zero && ct.IsCancellationRequested) throw new OperationCanceledException(LastError());
        return Deserialize<CopyResult>(TakeString(p));
    }

    /// <summary>Clone disk theo ánh xạ (srcOffset → dstOffset). Bảng đích ghi sau cùng.</summary>
    public DiskLayout CloneDisk(string srcPath, string dstPath, IEnumerable<(ulong Src, ulong Dst)> maps,
        string newDiskId, bool keepPartIds, IProgress<double>? progress, CancellationToken ct = default)
    {
        string mapsJson = JsonSerializer.Serialize(maps.Select(m => new { srcOffset = m.Src, dstOffset = m.Dst }));
        CoreNative.ProgressCallback cb = MakeCallback(progress, ct);
        IntPtr p = CoreNative.pf_clone_disk(srcPath, dstPath, mapsJson, newDiskId, keepPartIds ? 1 : 0, cb, IntPtr.Zero);
        GC.KeepAlive(cb);
        if (p == IntPtr.Zero && ct.IsCancellationRequested) throw new OperationCanceledException(LastError());
        return Deserialize<DiskLayout>(TakeString(p));
    }

    /// <summary>Đổi kiểu bảng MBR↔GPT tại chỗ (giữ dữ liệu). <paramref name="to"/> = "gpt" | "mbr".</summary>
    public DiskLayout ConvertDisk(string devicePath, string to, string newDiskId) =>
        Deserialize<DiskLayout>(TakeString(CoreNative.pf_convert_disk(devicePath, to, newDiskId)));

    /// <summary>Đổi partition tại <paramref name="offset"/> giữa primary và logical (MBR).</summary>
    public void SetLogical(string devicePath, ulong offset, bool toLogical) =>
        Check(CoreNative.pf_set_logical(devicePath, offset, toLogical ? 1 : 0));

    /// <summary>Quét bề mặt (chỉ đọc). Hủy → báo cáo có Cancelled = true.</summary>
    public ScanReport Scan(string devicePath, ulong offset, ulong length, IProgress<double>? progress, CancellationToken ct)
    {
        CoreNative.ProgressCallback cb = MakeCallback(progress, ct);
        IntPtr p = CoreNative.pf_scan(devicePath, offset, length, cb, IntPtr.Zero);
        GC.KeepAlive(cb);
        return Deserialize<ScanReport>(TakeString(p));
    }

    /// <summary>Ghi đè vùng disk. <paramref name="mode"/> = zero | random | 3pass.</summary>
    public void Wipe(string devicePath, ulong offset, ulong length, string mode, IProgress<double>? progress, CancellationToken ct)
    {
        CoreNative.ProgressCallback cb = MakeCallback(progress, ct);
        int rc = CoreNative.pf_wipe(devicePath, offset, length, mode, cb, IntPtr.Zero);
        GC.KeepAlive(cb);
        Check(rc);
    }

    /// <summary>Giới hạn resize FAT32/exFAT. Ném CoreException nếu không phải FAT.</summary>
    public FatLimits GetFatLimits(string devicePath, ulong offset) =>
        Deserialize<FatLimits>(TakeString(CoreNative.pf_fat_limits(devicePath, offset)));

    /// <summary>
    /// Đổi kích thước FAT32/exFAT (giữ điểm bắt đầu), dời dữ liệu nếu cần — Windows không làm được.
    /// Lỗi mà <paramref name="journalPath"/> còn tồn tại → file system đang dở dang, phải <see cref="Resume"/>.
    /// </summary>
    public void FatResize(string devicePath, ulong offset, ulong newLength, string journalPath,
        IProgress<double>? progress, CancellationToken ct = default)
    {
        CoreNative.ProgressCallback cb = MakeCallback(progress, ct);
        int rc = CoreNative.pf_fat_resize(devicePath, offset, newLength, journalPath, cb, IntPtr.Zero);
        GC.KeepAlive(cb);
        Check(rc);
    }

    public JournalInfo? ReadJournal(string journalPath)
    {
        string json = TakeString(CoreNative.pf_read_journal(journalPath));
        return json == "null" ? null : Deserialize<JournalInfo>(json);
    }

    public void Resume(string journalPath, IProgress<double>? progress, CancellationToken ct = default)
    {
        CoreNative.ProgressCallback cb = MakeCallback(progress, ct);
        int rc = CoreNative.pf_resume(journalPath, cb, IntPtr.Zero);
        GC.KeepAlive(cb);
        Check(rc);
    }

    private static CoreNative.ProgressCallback MakeCallback(IProgress<double>? progress, CancellationToken ct) =>
        (done, total, _) =>
        {
            progress?.Report(total == 0 ? 1 : (double)done / total);
            return ct.IsCancellationRequested ? 0 : 1;
        };

    private static T Deserialize<T>(string json) =>
        JsonSerializer.Deserialize<T>(json, Json) ?? throw new CoreException($"JSON rỗng cho {typeof(T).Name}");

    private static string LastError() => TakeStringUnchecked(CoreNative.pf_last_error()) ?? "Lỗi không rõ";

    private static string TakeString(IntPtr p) => TakeStringUnchecked(p) ?? throw new CoreException(LastError());

    private static string? TakeStringUnchecked(IntPtr p)
    {
        if (p == IntPtr.Zero) return null;
        try
        {
            return Marshal.PtrToStringUTF8(p);
        }
        finally
        {
            CoreNative.pf_free_string(p);
        }
    }

    private static void Check(int rc)
    {
        switch (rc)
        {
            case 0: return;
            case 1: throw new OperationCanceledException(LastError());
            default: throw new CoreException(LastError());
        }
    }
}
