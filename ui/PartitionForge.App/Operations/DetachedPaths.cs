using PartitionForge.Models;

namespace PartitionForge.Operations;

/// <summary>
/// Ký tự ổ / thư mục mount của partition được gỡ trong lúc core ghi sector, và trả lại khi xong.
/// Core tự khóa volume khi đang chạy; gỡ ký tự để nếu app bị ngắt, partition dở dang không hiện ra như một ổ hỏng mà
/// Windows sẽ gợi ý format.
/// </summary>
internal sealed class DetachedPaths
{
    private readonly OperationContext _ctx;
    private readonly uint _disk;
    private readonly ulong _offset;
    private readonly IReadOnlyList<string> _paths;

    private DetachedPaths(OperationContext ctx, uint disk, ulong offset, IReadOnlyList<string> paths) =>
        (_ctx, _disk, _offset, _paths) = (ctx, disk, offset, paths);

    /// <param name="journal">
    /// Thao tác có journal: ghi lại các đường dẫn cạnh journal trước khi gỡ, để trả lại được nếu app bị ngắt giữa chừng.
    /// </param>
    public static DetachedPaths Take(OperationContext ctx, uint disk, PartitionInfo p, string? journal = null, ulong? newOffset = null)
    {
        var paths = ctx.Storage.GetAccessPaths(disk, p.PartitionNumber);
        if (journal is not null) Journals.SavePaths(ctx, journal, disk, [p.Offset, newOffset ?? p.Offset], paths);
        var removed = new List<string>();
        try
        {
            foreach (string path in paths)
            {
                ctx.Storage.RemoveAccessPath(disk, p.PartitionNumber, path);
                removed.Add(path);
            }
            return new DetachedPaths(ctx, disk, p.Offset, paths);
        }
        catch
        {
            Restore(ctx, disk, p.Offset, removed);
            if (journal is not null) Journals.ForgetPaths(journal);
            throw;
        }
    }

    /// <summary>Chờ Windows nhận partition (ở vị trí mới nếu đã dời) và trả lại các đường dẫn.</summary>
    public void Release(ulong? newOffset = null)
    {
        ulong at = newOffset ?? _offset;
        MovePartitionOperation.BringOnline(_ctx, _disk, at);
        Restore(_ctx, _disk, at, _paths);
    }

    /// <summary>
    /// Trả lại ký tự ổ / thư mục mount. MBR: partition đã dời là volume mới với Windows nên có thể bị cấp ký tự khác, khi đó
    /// gỡ ký tự ấy ra. Thất bại chỉ ghi nhật ký vì dữ liệu đã an toàn.
    /// </summary>
    public static void Restore(OperationContext ctx, uint disk, ulong offset, IReadOnlyList<string> paths)
    {
        foreach (string path in paths)
        {
            for (int attempt = 0; ; attempt++)
            {
                try
                {
                    if (ctx.Storage.FindPartitionNumberByOffset(disk, offset) is not { } number)
                        throw new InvalidOperationException("chưa thấy partition");
                    var now = ctx.Storage.GetAccessPaths(disk, number);
                    if (now.Contains(path, StringComparer.OrdinalIgnoreCase)) break;
                    if (IsLetter(path))
                        foreach (string other in now.Where(IsLetter))
                            ctx.Storage.RemoveAccessPath(disk, number, other);
                    ctx.Storage.AddAccessPath(disk, number, path);
                    break;
                }
                catch (Exception) when (attempt < 9)
                {
                    Thread.Sleep(500); // Windows nhận volume mới không đồng bộ
                }
                catch (Exception ex)
                {
                    ctx.Log($"Không gán lại được {path} — {ex.Message}");
                    break;
                }
            }
        }
    }

    private static bool IsLetter(string path) => path.Length is 2 or 3 && path[1] == ':';
}
