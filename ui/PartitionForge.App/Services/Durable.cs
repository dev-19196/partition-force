using System.IO;
using System.Text;

namespace PartitionForge.Services;

/// <summary>
/// Ghi xuống tận disk, không dừng ở cache của Windows. Cần cho những gì phải còn đó sau khi mất điện: Windows có thể đã
/// ghi tên và độ dài file mà chưa ghi nội dung, khi đó file đọc lại toàn byte 0.
/// </summary>
internal static class Durable
{
    /// <summary>Ghi file: sau khi mất điện chỉ có thể còn bản cũ hoặc bản mới, không có bản dở dang.</summary>
    public static void WriteAllText(string path, string text, Encoding encoding)
    {
        string tmp = path + ".tmp";
        using (var file = new FileStream(tmp, FileMode.Create, FileAccess.Write, FileShare.None, 4096, FileOptions.WriteThrough))
        {
            file.Write(encoding.GetPreamble());
            file.Write(encoding.GetBytes(text));
            file.Flush(flushToDisk: true);
        }
        File.Move(tmp, path, overwrite: true);
        // Việc đổi tên cũng chỉ mới nằm trong cache
        using var moved = new FileStream(path, FileMode.Open, FileAccess.Write, FileShare.Read);
        moved.Flush(flushToDisk: true);
    }

    /// <summary>Ép mọi thứ còn trong cache của một volume xuống disk. Cần quyền Administrator.</summary>
    public static void FlushVolume(char letter)
    {
        using var volume = File.OpenHandle($@"\\.\{letter}:", FileMode.Open, FileAccess.ReadWrite, FileShare.ReadWrite);
        RandomAccess.FlushToDisk(volume);
    }
}
