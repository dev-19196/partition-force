namespace PartitionForge.Models;

/// <summary>Partition trong bố cục ảo (sau khi áp dụng các thao tác đang chờ).</summary>
public sealed class VirtualPartition
{
    public required uint DiskNumber { get; init; }

    /// <summary>Null = partition sẽ được tạo bởi một thao tác trong hàng đợi.</summary>
    public uint? PartitionNumber { get; init; }

    public required ulong Offset { get; set; }
    public required ulong Size { get; set; }
    public char? DriveLetter { get; set; }
    public string? FileSystem { get; set; }
    public string? Label { get; set; }
    public ulong? SizeRemaining { get; set; }

    /// <summary>ESP / System Reserved: không bao giờ xóa, format, di chuyển.</summary>
    public bool IsSystem { get; init; }

    /// <summary>Partition Windows đang chạy (C:): di chuyển chỉ ở chế độ PreOS.</summary>
    public bool IsBoot { get; init; }

    public bool IsProtected => IsSystem || IsBoot;

    public string? GptType { get; init; }
    public ushort? MbrType { get; init; }

    /// <summary>MBR: cờ khởi động (Active).</summary>
    public bool IsActive { get; set; }

    public bool IsHidden { get; set; }

    /// <summary>MBR: nằm trong extended partition.</summary>
    public bool IsLogical { get; set; }

    /// <summary>Logical: số byte ngay trước partition phải chừa ra vì EBR của nó nằm ở đó.</summary>
    public ulong EbrGap { get; set; }

    /// <summary>Microsoft Reserved Partition (không chứa dữ liệu).</summary>
    public bool IsMsr => string.Equals(GptType?.Trim('{', '}'), "E3C9E316-0B5C-4DB8-817D-F92DF00215AE",
        StringComparison.OrdinalIgnoreCase);

    /// <summary>Đã bị thao tác trong hàng đợi thay đổi.</summary>
    public bool IsChanged { get; set; }

    public bool IsNew => PartitionNumber is null;
    public ulong End => Offset + Size;

    /// <summary>Dung lượng đang dùng (chỉ biết khi nội dung chưa bị format lại).</summary>
    public ulong? UsedBytes => SizeRemaining is { } free && free <= Size ? Size - free : null;

    public string Display
    {
        get
        {
            string letter = DriveLetter is { } c ? $"{c}: " : "";
            string name = !string.IsNullOrEmpty(Label) ? Label
                : PartitionNumber is { } n ? $"Partition {n}"
                : "Partition mới";
            return letter + name;
        }
    }

    public VirtualPartition Clone() => (VirtualPartition)MemberwiseClone();

    public static VirtualPartition From(PartitionInfo p) => new()
    {
        DiskNumber = p.DiskNumber,
        PartitionNumber = p.PartitionNumber,
        Offset = p.Offset,
        Size = p.Size,
        DriveLetter = p.DriveLetter,
        FileSystem = p.FileSystem,
        Label = p.Label,
        SizeRemaining = p.SizeRemaining,
        IsSystem = p.IsSystem,
        IsBoot = p.IsBoot,
        GptType = p.GptType,
        MbrType = p.MbrType,
        IsActive = p.IsActive,
        IsHidden = p.IsHidden,
    };
}

/// <summary>Bố cục ảo của một disk, dùng để xem trước và validate hàng đợi.</summary>
public sealed class VirtualDisk
{
    private VirtualDisk(DiskInfo disk, List<VirtualPartition> partitions, List<(ulong Lo, ulong Hi)> extended)
    {
        Disk = disk;
        Partitions = partitions;
        Extended = extended;
    }

    public DiskInfo Disk { get; }

    /// <summary>Partition chứa dữ liệu (không gồm vỏ extended).</summary>
    public List<VirtualPartition> Partitions { get; }

    /// <summary>Vùng extended (MBR). Partition primary không được nằm trong đó, logical không được ra ngoài.</summary>
    public List<(ulong Lo, ulong Hi)> Extended { get; }

    public ulong UsableStart => Bytes.MiB;

    /// <summary>Windows đặt EBR cách dữ liệu 1 MiB (64 KB trên disk nhỏ); khi dời, core không đặt xa hơn mức này.</summary>
    public const ulong MaxEbrGap = Bytes.MiB;

    public ulong UsableEnd => Disk.Style == DiskPartitionStyle.Gpt
        ? Disk.Size - Bytes.MiB
        : Math.Min(Disk.Size, (ulong)uint.MaxValue * Math.Max(Disk.LogicalSectorSize, 512u));

    public ulong SectorSize => Math.Max(Disk.LogicalSectorSize, 512u);

    public bool HasChanges { get; set; }

    public static VirtualDisk From(DiskInfo disk)
    {
        var ext = disk.Partitions.Where(p => p.IsExtended).Select(p => (p.Offset, p.End)).ToList();
        var parts = disk.Partitions.Where(p => !p.IsExtended).Select(p =>
        {
            var v = VirtualPartition.From(p);
            v.IsLogical = ext.Any(e => p.Offset >= e.Offset && p.End <= e.End);
            return v;
        }).ToList();
        foreach (var p in parts.Where(p => p.IsLogical))
        {
            if (disk.EbrOffsets.TryGetValue(p.Offset, out ulong ebr) && ebr < p.Offset)
            {
                p.EbrGap = p.Offset - ebr;
                continue;
            }
            // Không đọc được: EBR chắc chắn nằm trong khe trống ngay trước partition
            ulong before = parts.Select(o => o.End).Concat(ext.Select(e => e.Offset)).Where(end => end <= p.Offset)
                .DefaultIfEmpty(0UL).Max();
            p.EbrGap = Math.Min(p.Offset - before, MaxEbrGap);
        }
        return new VirtualDisk(disk, parts, ext);
    }

    public VirtualDisk Clone() =>
        new(Disk, Partitions.Select(p => p.Clone()).ToList(), [.. Extended]) { HasChanges = HasChanges };

    public IEnumerable<VirtualPartition> Ordered => Partitions.OrderBy(p => p.Offset);

    public VirtualPartition Find(ulong offset) =>
        Partitions.FirstOrDefault(p => p.Offset == offset)
        ?? throw new InvalidOperationException(
            $"Disk {Disk.Number}: không còn partition tại {offset / Bytes.MiB:N0} MiB (đã bị xóa/di chuyển bởi thao tác trước?)");

    private (ulong Lo, ulong Hi)? ExtendedContaining(ulong offset) =>
        Extended.Cast<(ulong Lo, ulong Hi)?>().FirstOrDefault(e => offset >= e!.Value.Lo && offset < e.Value.Hi);

    /// <summary>
    /// Khoảng trống liền kề bao quanh p: [lo, hi). Primary không vào extended. Logical: sang trái được tới sát partition trước
    /// (extended tự nới, chừa chỗ cho EBR), sang phải tới cuối extended (Windows không mở rộng logical ra ngoài đó).
    /// </summary>
    public (ulong Lo, ulong Hi) FreeAround(VirtualPartition p)
    {
        if (p.IsLogical)
        {
            var others = Partitions.Where(x => !ReferenceEquals(x, p)).ToList();
            ulong prev = others.Where(x => x.End <= p.Offset).Select(x => x.End).DefaultIfEmpty(UsableStart).Max();
            ulong next = others.Where(x => x.Offset >= p.End).Select(x => x.Offset - x.EbrGap).DefaultIfEmpty(UsableEnd).Min();
            ulong extEnd = ExtendedContaining(p.Offset)?.Hi ?? p.End;
            return (Math.Min(prev + SectorSize, p.Offset), Math.Max(p.End, Math.Min(next, extEnd)));
        }
        var obstacles = Partitions.Where(x => !ReferenceEquals(x, p)).Select(x => (Lo: x.Offset, Hi: x.End)).ToList();
        ulong start = UsableStart, end = UsableEnd;
        obstacles.AddRange(Extended);
        ulong lo = obstacles.Where(x => x.Hi <= p.Offset).Select(x => x.Hi).DefaultIfEmpty(start).Max();
        ulong hi = obstacles.Where(x => x.Lo >= p.End).Select(x => x.Lo).DefaultIfEmpty(end).Min();
        return (Math.Max(lo, start), Math.Min(hi, end));
    }

    /// <summary>
    /// Ném lỗi nếu [offset, offset+size) ra ngoài vùng usable, chồng partition khác (trừ <paramref name="except"/>),
    /// hoặc chạm vùng extended. <paramref name="insideExtended"/> = true: vùng phải nằm TRỌN trong một extended.
    /// </summary>
    public void EnsureFree(ulong offset, ulong size, VirtualPartition? except = null, bool insideExtended = false)
    {
        if (size == 0)
            throw new InvalidOperationException("Kích thước phải > 0.");
        ulong end = offset + size;
        if (offset < UsableStart || end > UsableEnd)
            throw new InvalidOperationException(
                $"Vùng {offset / Bytes.MiB:N0}–{end / Bytes.MiB:N0} MiB nằm ngoài vùng dùng được của disk.");
        var hit = Partitions.FirstOrDefault(p => !ReferenceEquals(p, except) && offset < p.End && p.Offset < end);
        if (hit is not null)
            throw new InvalidOperationException($"Vùng chọn chồng lên {hit.Display}.");

        bool inside = Extended.Any(e => offset >= e.Lo && end <= e.Hi);
        bool touches = Extended.Any(e => offset < e.Hi && e.Lo < end);
        if (insideExtended && !inside)
            throw new InvalidOperationException("Partition logical phải nằm trọn trong vùng extended.");
        if (!insideExtended && touches)
            throw new InvalidOperationException("Vùng chọn chạm vùng extended (MBR) — dùng vùng trống bên trong extended hoặc ngoài hẳn.");
    }

    /// <summary>Dời logical tới vị trí mới và cập nhật vùng extended như core sẽ làm. Ném lỗi nếu không hợp lệ.</summary>
    public void MoveLogical(VirtualPartition p, ulong newOffset)
    {
        ulong end = newOffset + p.Size;
        if (newOffset < UsableStart + SectorSize || end > UsableEnd)
            throw new InvalidOperationException("Vị trí mới nằm ngoài vùng dùng được của disk.");
        var others = Partitions.Where(o => !ReferenceEquals(o, p)).ToList();
        if (others.FirstOrDefault(o => newOffset < o.End && o.Offset < end) is { } hit)
            throw new InvalidOperationException($"Vùng chọn chồng lên {hit.Display}.");
        if (others.Any(o => o.End <= newOffset && newOffset - o.End < SectorSize))
            throw new InvalidOperationException("Partition logical cần ít nhất 1 sector trống ngay trước nó (cho EBR).");
        if (others.FirstOrDefault(o => o.IsLogical && o.Offset >= end && o.Offset - end < o.EbrGap) is { } next)
            throw new InvalidOperationException(
                $"Phải chừa {Bytes.Format(next.EbrGap)} trống ngay trước {next.Display} (chỗ của EBR).");

        ulong oldEnd = ExtendedContaining(p.Offset)?.Hi ?? 0;
        // Như core: giữ khe EBR cũ, không đủ chỗ thì đặt EBR sát ngay trước partition
        ulong before = others.Where(o => o.End <= newOffset).Select(o => o.End).DefaultIfEmpty(0UL).Max();
        ulong wanted = Math.Min(p.EbrGap, MaxEbrGap);
        ulong gap = newOffset - before >= wanted ? wanted : SectorSize;
        var logical = others.Where(o => o.IsLogical).Select(o => (Lo: o.Offset - o.EbrGap, Hi: o.End))
            .Append((Lo: newOffset - gap, Hi: end)).ToList();
        SetExtended(logical.Min(l => l.Lo), logical.Max(l => l.Hi), oldEnd, others.Where(o => !o.IsLogical).ToList());
        p.Offset = newOffset;
        p.EbrGap = gap;
    }

    /// <summary>
    /// Extended = [<paramref name="lo"/> (EBR đầu tiên), <paramref name="last"/> (cuối logical cuối)), giữ phần trống cuối tới
    /// <paramref name="keepEnd"/> nếu không vướng primary.
    /// </summary>
    public void SetExtended(ulong lo, ulong last, ulong keepEnd, IReadOnlyCollection<VirtualPartition> primaries)
    {
        bool Blocked(ulong hi) => primaries.Any(o => o.Offset < hi && lo < o.End);
        ulong end = Math.Max(keepEnd, last);
        if (Blocked(end)) end = last;
        if (Blocked(end))
            throw new InvalidOperationException("Các partition logical phải nằm liền một khối, không có partition primary xen giữa.");
        Extended.Clear();
        Extended.Add((lo, end));
    }

    /// <summary>Tính lại vùng extended từ các partition logical (sau khi đổi Primary ⇄ Logical).</summary>
    public void RecomputeExtended()
    {
        var logical = Partitions.Where(p => p.IsLogical).ToList();
        Extended.Clear();
        if (logical.Count > 0)
            Extended.Add((logical.Min(p => p.Offset) - SectorSize, logical.Max(p => p.End)));
    }

    /// <summary>Vùng trống nằm trong extended → tạo mới sẽ là logical.</summary>
    public bool IsInsideExtended(ulong offset, ulong size) => Extended.Any(e => offset >= e.Lo && offset + size <= e.Hi);
}
