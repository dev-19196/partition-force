using System.IO;
using Microsoft.Management.Infrastructure;
using PartitionForge.Models;

namespace PartitionForge.Services;

public sealed class StorageException(string method, uint code, string? detail)
    : Exception($"{method} thất bại (mã {code}){(string.IsNullOrWhiteSpace(detail) ? "" : ": " + detail)}")
{
    public uint Code { get; } = code;
}

/// <summary>
/// Thao tác qua Windows Storage Management API (WMI: root\Microsoft\Windows\Storage).
/// Đây là các thao tác Windows tự làm an toàn: tạo/xóa/format/resize NTFS (mở rộng bên phải).
/// Mọi hàm blocking — gọi từ Task.Run.
/// </summary>
public sealed class StorageService : IDisposable
{
    private const string Ns = @"root\Microsoft\Windows\Storage";
    private readonly CimSession _session = CimSession.Create(null);

    // ---------- truy vấn ----------

    public IReadOnlyList<DiskInfo> GetDisks()
    {
        var disks = new List<DiskInfo>();
        foreach (var d in Query("SELECT * FROM MSFT_Disk"))
        {
            using (d)
            {
                uint number = Val<uint>(d, "Number");
                disks.Add(new DiskInfo(
                    number,
                    Str(d, "FriendlyName") ?? $"Disk {number}",
                    Val<ulong>(d, "Size"),
                    (DiskPartitionStyle)Val<ushort>(d, "PartitionStyle"),
                    Val<bool>(d, "IsSystem"),
                    Val<bool>(d, "IsBoot"),
                    Val<bool>(d, "IsOffline"),
                    Val<bool>(d, "IsReadOnly"),
                    Val<uint>(d, "LogicalSectorSize"),
                    GetPartitions(number),
                    DiskIdOf(d)));
            }
        }
        return disks.OrderBy(x => x.Number).ToList();
    }

    public IReadOnlyList<PartitionInfo> GetPartitions(uint diskNumber)
    {
        var list = new List<PartitionInfo>();
        foreach (var p in Query($"SELECT * FROM MSFT_Partition WHERE DiskNumber = {diskNumber}"))
        {
            using (p)
            {
                using var vol = GetVolume(p);
                char? letter = Opt<char>(p, "DriveLetter") is { } c && c != '\0' ? c : null;
                list.Add(new PartitionInfo(
                    diskNumber,
                    Val<uint>(p, "PartitionNumber"),
                    Val<ulong>(p, "Offset"),
                    Val<ulong>(p, "Size"),
                    letter,
                    Str(p, "GptType"),
                    Opt<ushort>(p, "MbrType"),
                    Val<bool>(p, "IsSystem"),
                    Val<bool>(p, "IsBoot"),
                    Val<bool>(p, "IsHidden"),
                    Val<bool>(p, "IsOffline"),
                    // WMI trả chuỗi rỗng cho volume RAW
                    vol is null ? null : Str(vol, "FileSystem") is { Length: > 0 } fs ? fs : null,
                    vol is null ? null : Str(vol, "FileSystemLabel"),
                    vol is null ? null : Opt<ulong>(vol, "SizeRemaining"),
                    Val<bool>(p, "IsActive")));
            }
        }
        return list.OrderBy(x => x.Offset).ToList();
    }

    /// <summary>GPT: Guid; MBR: Signature (8 hex). Null với disk RAW.</summary>
    private static string? DiskIdOf(CimInstance d) => (DiskPartitionStyle)Val<ushort>(d, "PartitionStyle") switch
    {
        DiskPartitionStyle.Gpt when Str(d, "Guid") is { Length: > 0 } g => DiskInfo.NormalizeId(g),
        DiskPartitionStyle.Mbr => Val<uint>(d, "Signature").ToString("X8"),
        _ => null,
    };

    /// <summary>
    /// Ký tự ổ (không có ':') của các volume đang mã hóa BitLocker (kể cả đang mã hóa/giải mã dở).
    /// WinPE không mở khóa được → không thao tác PreOS trên các volume này.
    /// </summary>
    public IReadOnlySet<char> GetBitLockerVolumes()
    {
        var result = new HashSet<char>();
        try
        {
            using var bl = CimSession.Create(null);
            foreach (var v in bl.QueryInstances(@"root\CIMV2\Security\MicrosoftVolumeEncryption", "WQL",
                         "SELECT DriveLetter, ConversionStatus FROM Win32_EncryptableVolume"))
            {
                using (v)
                {
                    if (Str(v, "DriveLetter") is { Length: > 0 } letter && Val<uint>(v, "ConversionStatus") != 0)
                        result.Add(char.ToUpperInvariant(letter[0]));
                }
            }
        }
        catch (CimException)
        {
            // Bản Windows không có BitLocker (Home) → namespace không tồn tại
        }
        return result;
    }

    public (ulong Min, ulong Max) GetSupportedSize(uint diskNumber, uint partitionNumber)
    {
        using var p = GetPartition(diskNumber, partitionNumber);
        var r = Invoke(p, "GetSupportedSize");
        return (Convert.ToUInt64(Out(r, "SizeMin")), Convert.ToUInt64(Out(r, "SizeMax")));
    }

    // ---------- thao tác ----------

    public void Resize(uint diskNumber, uint partitionNumber, ulong newSize)
    {
        using var p = GetPartition(diskNumber, partitionNumber);
        var args = new CimMethodParametersCollection
        {
            CimMethodParameter.Create("Size", newSize, CimType.UInt64, CimFlags.In),
        };
        Invoke(p, "Resize", args);
    }

    public void DeletePartition(uint diskNumber, uint partitionNumber)
    {
        using var p = GetPartition(diskNumber, partitionNumber);
        Invoke(p, "DeleteObject");
    }

    /// <returns>PartitionNumber của partition mới.</returns>
    public uint CreatePartition(uint diskNumber, ulong offset, ulong size, bool assignDriveLetter)
    {
        using var disk = Query($"SELECT * FROM MSFT_Disk WHERE Number = {diskNumber}").FirstOrDefault()
                         ?? throw new InvalidOperationException($"Không tìm thấy disk {diskNumber}");
        var args = new CimMethodParametersCollection
        {
            CimMethodParameter.Create("Offset", offset, CimType.UInt64, CimFlags.In),
            CimMethodParameter.Create("Size", size, CimType.UInt64, CimFlags.In),
            CimMethodParameter.Create("AssignDriveLetter", assignDriveLetter, CimType.Boolean, CimFlags.In),
        };
        var r = Invoke(disk, "CreatePartition", args);
        if (Out(r, "CreatedPartition") is CimInstance created)
        {
            using (created) return Val<uint>(created, "PartitionNumber");
        }
        // fallback: tìm theo offset
        return GetPartitions(diskNumber).First(x => x.Offset == offset).PartitionNumber;
    }

    public void Format(uint diskNumber, uint partitionNumber, string fileSystem, string label)
    {
        using var p = GetPartition(diskNumber, partitionNumber);
        using var vol = GetVolume(p) ?? throw new InvalidOperationException("Partition không có volume để format");
        var args = new CimMethodParametersCollection
        {
            CimMethodParameter.Create("FileSystem", fileSystem, CimType.String, CimFlags.In),
            CimMethodParameter.Create("FileSystemLabel", label, CimType.String, CimFlags.In),
            CimMethodParameter.Create("Full", false, CimType.Boolean, CimFlags.In),
            CimMethodParameter.Create("Force", true, CimType.Boolean, CimFlags.In),
        };
        Invoke(vol, "Format", args);
    }

    /// <summary>Đặt cờ Active (MBR) và/hoặc ẩn partition (MSFT_Partition.SetAttributes).</summary>
    public void SetAttributes(uint diskNumber, uint partitionNumber, bool? isActive = null, bool? isHidden = null)
    {
        using var p = GetPartition(diskNumber, partitionNumber);
        var args = new CimMethodParametersCollection();
        if (isActive is { } a) args.Add(CimMethodParameter.Create("IsActive", a, CimType.Boolean, CimFlags.In));
        if (isHidden is { } h) args.Add(CimMethodParameter.Create("IsHidden", h, CimType.Boolean, CimFlags.In));
        Invoke(p, "SetAttributes", args);
    }

    public void SetLabel(uint diskNumber, uint partitionNumber, string label)
    {
        using var p = GetPartition(diskNumber, partitionNumber);
        using var vol = GetVolume(p) ?? throw new InvalidOperationException("Partition không có volume.");
        var args = new CimMethodParametersCollection
        {
            CimMethodParameter.Create("FileSystemLabel", label, CimType.String, CimFlags.In),
        };
        Invoke(vol, "SetFileSystemLabel", args);
    }

    public void RemoveLetter(uint diskNumber, uint partitionNumber, char letter) =>
        RemoveAccessPath(diskNumber, partitionNumber, $"{letter}:\\");

    /// <summary>Ký tự ổ ("E:\") và thư mục mount của partition, không gồm đường dẫn \\?\Volume{…}\ luôn có sẵn.</summary>
    public IReadOnlyList<string> GetAccessPaths(uint diskNumber, uint partitionNumber)
    {
        using var p = GetPartition(diskNumber, partitionNumber);
        return (Raw(p, "AccessPaths") as string[] ?? []).Where(x => !x.StartsWith(@"\\", StringComparison.Ordinal)).ToList();
    }

    public void RemoveAccessPath(uint diskNumber, uint partitionNumber, string path)
    {
        using var p = GetPartition(diskNumber, partitionNumber);
        var args = new CimMethodParametersCollection
        {
            CimMethodParameter.Create("AccessPath", path, CimType.String, CimFlags.In),
        };
        Invoke(p, "RemoveAccessPath", args);
    }

    /// <summary>Offline cả disk: Windows gỡ mọi volume, cho phép ghi sector thô toàn disk (wipe).</summary>
    public void SetDiskOffline(uint diskNumber, bool offline)
    {
        using var disk = Query($"SELECT * FROM MSFT_Disk WHERE Number = {diskNumber}").FirstOrDefault()
                         ?? throw new InvalidOperationException($"Không tìm thấy disk {diskNumber}");
        Invoke(disk, offline ? "Offline" : "Online");
    }

    /// <summary>Ký tự ổ đang được dùng (mọi disk).</summary>
    public IReadOnlySet<char> UsedLetters() =>
        DriveInfo.GetDrives().Select(d => char.ToUpperInvariant(d.Name[0])).ToHashSet();

    /// <summary>Gán ký tự ổ cho partition (vd sau khi đổi kiểu bảng làm mất ký tự).</summary>
    public void AssignLetter(uint diskNumber, uint partitionNumber, char letter) =>
        AddAccessPath(diskNumber, partitionNumber, $"{letter}:\\");

    public void AddAccessPath(uint diskNumber, uint partitionNumber, string path)
    {
        using var p = GetPartition(diskNumber, partitionNumber);
        var args = new CimMethodParametersCollection
        {
            CimMethodParameter.Create("AccessPath", path, CimType.String, CimFlags.In),
        };
        Invoke(p, "AddAccessPath", args);
    }

    /// <summary>Khởi tạo disk RAW thành GPT/MBR (không mất dữ liệu vì disk chưa có gì).</summary>
    public void InitializeDisk(uint diskNumber, DiskPartitionStyle style)
    {
        using var disk = Query($"SELECT * FROM MSFT_Disk WHERE Number = {diskNumber}").FirstOrDefault()
                         ?? throw new InvalidOperationException($"Không tìm thấy disk {diskNumber}");
        var args = new CimMethodParametersCollection
        {
            CimMethodParameter.Create("PartitionStyle", (ushort)style, CimType.UInt16, CimFlags.In),
        };
        Invoke(disk, "Initialize", args);
    }

    /// <summary>
    /// Offline / online một partition. KHÔNG dùng Offline để ghi sector: Windows chặn cả đọc ghi thô vào vùng của volume
    /// offline, và từ chối offline khi còn ký tự ổ (mã 42014). Core tự khóa + dismount volume thay cho việc này.
    /// </summary>
    public void SetOffline(uint diskNumber, uint partitionNumber, bool offline)
    {
        using var p = GetPartition(diskNumber, partitionNumber);
        Invoke(p, offline ? "Offline" : "Online");
    }

    public uint? FindPartitionNumberByOffset(uint diskNumber, ulong offset) =>
        GetPartitions(diskNumber).FirstOrDefault(x => x.Offset == offset)?.PartitionNumber;

    // ---------- helpers ----------

    private IEnumerable<CimInstance> Query(string wql) => _session.QueryInstances(Ns, "WQL", wql);

    private CimInstance GetPartition(uint diskNumber, uint partitionNumber) =>
        Query($"SELECT * FROM MSFT_Partition WHERE DiskNumber = {diskNumber} AND PartitionNumber = {partitionNumber}")
            .FirstOrDefault()
        ?? throw new InvalidOperationException($"Không tìm thấy partition {partitionNumber} trên disk {diskNumber}");

    private CimInstance? GetVolume(CimInstance partition) =>
        _session.EnumerateAssociatedInstances(Ns, partition, "MSFT_PartitionToVolume", "MSFT_Volume", null, null)
            .FirstOrDefault();

    private CimMethodResult Invoke(CimInstance target, string method, CimMethodParametersCollection? args = null)
    {
        var r = _session.InvokeMethod(Ns, target, method, args ?? new CimMethodParametersCollection());
        uint code = Convert.ToUInt32(r.ReturnValue.Value);
        if (code != 0)
        {
            string? detail = Out(r, "ExtendedStatus") is CimInstance ext ? Str(ext, "Message") : null;
            throw new StorageException(method, code, detail);
        }
        return r;
    }

    private static object? Out(CimMethodResult r, string name) =>
        r.OutParameters.FirstOrDefault(x => x.Name == name)?.Value;

    private static object? Raw(CimInstance i, string name) =>
        i.CimInstanceProperties.FirstOrDefault(x => x.Name == name)?.Value;

    private static T Val<T>(CimInstance i, string name) where T : struct =>
        Raw(i, name) is T t ? t : default;

    private static T? Opt<T>(CimInstance i, string name) where T : struct =>
        Raw(i, name) is T t ? t : null;

    private static string? Str(CimInstance i, string name) => Raw(i, name) as string;

    public void Dispose() => _session.Dispose();
}
