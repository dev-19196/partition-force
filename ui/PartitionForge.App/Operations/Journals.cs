using System.IO;
using System.Text;
using System.Text.Json;
using PartitionForge.Models;
using PartitionForge.Services;

namespace PartitionForge.Operations;

/// <summary>
/// File journal của các thao tác ghi sector: mỗi disk tối đa một thao tác dở dang. Cạnh journal có file .paths giữ các
/// đường dẫn truy cập (ký tự ổ) đã gỡ, để trả lại nếu app bị ngắt.
/// </summary>
internal static class Journals
{
    private sealed record PathsNote(string? DiskId, ulong[] Offsets, string[] Paths);

    private static readonly string[] Kinds = ["move", "fat"];

    private static string PathOf(OperationContext ctx, string kind, uint diskNumber) =>
        Path.Combine(ctx.JournalDirectory, $"{kind}-disk{diskNumber}.json");

    private static string NoteOf(string journal) => journal + ".paths";

    public static IReadOnlyList<string> FindAll(OperationContext ctx) =>
        Directory.Exists(ctx.JournalDirectory)
            ? Kinds.SelectMany(kind => Directory.GetFiles(ctx.JournalDirectory, $"{kind}-disk*.json")).ToList()
            : [];

    /// <summary>
    /// Trả đường dẫn journal cho thao tác sắp chạy. Ném lỗi nếu disk còn thao tác dở, hoặc thư mục journal nằm trong
    /// vùng [lo, hi) sắp bị ghi đè.
    /// </summary>
    public static string Prepare(OperationContext ctx, string kind, uint diskNumber,
        IReadOnlyList<PartitionInfo> partitions, ulong lo, ulong hi)
    {
        if (Kinds.Any(k => File.Exists(PathOf(ctx, k, diskNumber))))
            throw new InvalidOperationException("Disk này còn thao tác dở dang, hãy chạy tiếp nó trước (mở lại PartitionForge).");

        string root = Path.GetPathRoot(Path.GetFullPath(ctx.JournalDirectory)) ?? "";
        char letter = root.Length > 0 ? char.ToUpperInvariant(root[0]) : '\0';
        var home = partitions.FirstOrDefault(p => p.DriveLetter is { } l && char.ToUpperInvariant(l) == letter);
        if (home is not null && home.Offset < hi && lo < home.End)
            throw new InvalidOperationException($"Thư mục journal ({root}) nằm trong vùng sắp bị ghi đè.");

        Directory.CreateDirectory(ctx.JournalDirectory);
        return PathOf(ctx, kind, diskNumber);
    }

    /// <summary>Còn journal = thao tác đã bắt đầu ghi và chưa xong: chưa được trả lại ký tự ổ.</summary>
    public static bool IsPending(string journal) => File.Exists(journal);

    // ---------- đường dẫn truy cập đã gỡ ----------

    public static void SavePaths(OperationContext ctx, string journal, uint diskNumber, ulong[] offsets, IReadOnlyList<string> paths)
    {
        string? id = ctx.Storage.GetDisks().FirstOrDefault(d => d.Number == diskNumber)?.DiskId;
        Durable.WriteAllText(NoteOf(journal), JsonSerializer.Serialize(new PathsNote(id, offsets, [.. paths])), new UTF8Encoding(false));
    }

    public static void ForgetPaths(string journal) => File.Delete(NoteOf(journal));

    /// <summary>
    /// Trả lại ký tự ổ cho các thao tác không còn dở dang (journal đã hết nhưng app bị ngắt trước khi kịp gán lại).
    /// Disk được nhận diện bằng ID vì số thứ tự có thể đổi sau khi khởi động lại.
    /// </summary>
    public static void RestorePending(OperationContext ctx)
    {
        if (!Directory.Exists(ctx.JournalDirectory)) return;
        foreach (string note in Directory.GetFiles(ctx.JournalDirectory, "*.json.paths"))
        {
            if (File.Exists(note[..^".paths".Length])) continue; // còn journal: thao tác chưa xong
            try
            {
                if (JsonSerializer.Deserialize<PathsNote>(File.ReadAllText(note)) is not { } n) continue;
                var disk = ctx.Storage.GetDisks().FirstOrDefault(d => d.DiskId is not null && d.DiskId == n.DiskId);
                var part = disk?.Partitions.LastOrDefault(p => n.Offsets.Contains(p.Offset));
                if (disk is null || part is null)
                {
                    ctx.Log($"Chưa trả lại được {string.Join(" ", n.Paths)}: không thấy partition");
                    continue;
                }
                if (part.IsOffline) MovePartitionOperation.BringOnline(ctx, disk.Number, part.Offset);
                DetachedPaths.Restore(ctx, disk.Number, part.Offset, n.Paths);
                File.Delete(note);
            }
            catch (Exception ex) when (ex is IOException or JsonException or InvalidOperationException)
            {
                ctx.Log($"Không trả lại được ký tự ổ từ {Path.GetFileName(note)}: {ex.Message}");
            }
        }
    }
}
