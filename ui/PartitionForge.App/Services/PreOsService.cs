using System.Diagnostics;
using System.IO;
using System.Runtime.InteropServices;
using System.Text;
using System.Text.Json;
using System.Text.RegularExpressions;
using PartitionForge.Models;

namespace PartitionForge.Services;

/// <summary>
/// Chế độ PreOS: ghi plan.json, tạo mục khởi động WinPE (ramdisk) trong BCD và đặt làm mặc định.
/// WinPE (scripts/winpe/run-plan.ps1) thực thi plan rồi khôi phục mục mặc định và khởi động lại.
///
/// Đặt WinPE làm MẶC ĐỊNH (không dùng bootsequence một lần) để nếu mất điện giữa chừng
/// máy vẫn boot lại vào WinPE và resume — boot vào Windows khi C: đang di chuyển dở sẽ hỏng.
/// </summary>
public sealed partial class PreOsService
{
    private static readonly JsonSerializerOptions Json = new(JsonSerializerDefaults.Web) { WriteIndented = true };

    public static string SystemRoot => Path.GetPathRoot(Environment.SystemDirectory)!;   // "C:\"
    public static char SystemLetter => char.ToUpperInvariant(SystemRoot[0]);

    /// <summary>Nơi build-winpe.ps1 xuất boot.wim / boot.sdi.</summary>
    public string BuiltPeDir => Path.Combine(SystemRoot, "PartitionForge", "pe");

    public string PreOsDir => Path.Combine(SystemRoot, "PartitionForge", "preos");
    public string PlanPath => Path.Combine(PreOsDir, "plan.json");
    public string ResultPath => Path.Combine(PreOsDir, "result.json");

    public bool IsWinPeBuilt =>
        File.Exists(Path.Combine(BuiltPeDir, "boot.wim")) && File.Exists(Path.Combine(BuiltPeDir, "boot.sdi"));

    public long WimSize => new FileInfo(Path.Combine(BuiltPeDir, "boot.wim")).Length;

    // ---------- trạng thái ----------

    public PreOsPlan? ReadPlan() => ReadJson<PreOsPlan>(PlanPath);
    public PreOsResult? ReadResult() => ReadJson<PreOsResult>(ResultPath);

    private static T? ReadJson<T>(string path)
    {
        if (!File.Exists(path)) return default;
        // File.ReadAllText bỏ BOM (PowerShell 5.1 ghi UTF-8 có BOM)
        return JsonSerializer.Deserialize<T>(File.ReadAllText(path), Json);
    }

    // ---------- chọn volume chứa WinPE ----------

    /// <summary>
    /// Volume chứa boot.wim phải đọc được lúc boot kể cả khi plan đang dở → không được nằm trong vùng bị thao tác.
    /// Ưu tiên disk khác, rồi volume còn trống nhiều nhất.
    /// </summary>
    public char? PickWimVolume(IEnumerable<DiskInfo> disks, IReadOnlyCollection<AffectedRange> affected, long needBytes)
    {
        var candidates =
            from d in disks
            where !d.IsReadOnly && !d.IsOffline
            from p in d.Partitions
            where p.DriveLetter is not null && !p.IsSystem
                  && p.FileSystem is "NTFS" or "FAT32" or "exFAT"
                  && p.SizeRemaining is { } free && (long)free > needBytes + 64L * 1024 * 1024
                  && !affected.Any(a => a.Overlaps(d.Number, p.Offset, p.End))
            orderby affected.Any(a => a.DiskNumber == d.Number), p.SizeRemaining descending
            select p.DriveLetter!.Value;
        return candidates.Cast<char?>().FirstOrDefault();
    }

    // ---------- chuẩn bị / hủy ----------

    /// <summary>Copy WinPE, ghi plan, tạo mục BCD và đặt mặc định. Lỗi giữa chừng → hoàn tác BCD.</summary>
    public PreOsPlan Prepare(IReadOnlyList<PlanStep> steps, char wimVolume, bool shutdownAtEnd)
    {
        if (!IsWinPeBuilt)
            throw new InvalidOperationException($"Chưa có WinPE trong {BuiltPeDir}. Chạy scripts\\winpe\\build-winpe.ps1 trước.");
        if (File.Exists(PlanPath))
            throw new InvalidOperationException("Đã có một plan PreOS đang chờ. Hủy nó trước.");

        // 1) copy WinPE sang volume an toàn
        string peDir = $@"{wimVolume}:\PartitionForge\pe";
        if (!string.Equals(Path.GetFullPath(peDir).TrimEnd('\\'), Path.GetFullPath(BuiltPeDir).TrimEnd('\\'),
                StringComparison.OrdinalIgnoreCase))
        {
            Directory.CreateDirectory(peDir);
            File.Copy(Path.Combine(BuiltPeDir, "boot.wim"), Path.Combine(peDir, "boot.wim"), overwrite: true);
            File.Copy(Path.Combine(BuiltPeDir, "boot.sdi"), Path.Combine(peDir, "boot.sdi"), overwrite: true);
            Durable.FlushVolume(wimVolume); // mục khởi động mặc định sắp trỏ vào đây
        }

        bool uefi = IsUefi();
        string previousDefault = FirstGuid(Bcd("/enum {default} /v"));
        string? device = null, entry = null;
        try
        {
            // 2) device object cho ramdisk (không dùng {ramdiskoptions} chung để khỏi đụng công cụ khác).
            //    Menu khởi động hiện tên của object này chứ không phải tên mục osloader → đặt giống nhau
            device = FirstGuid(Bcd("/create /d \"PartitionForge PreOS\" /device"));
            Bcd($"/set {device} ramdisksdidevice partition={wimVolume}:");
            Bcd($@"/set {device} ramdisksdipath \PartitionForge\pe\boot.sdi");

            // 3) mục khởi động WinPE
            entry = FirstGuid(Bcd("/create /d \"PartitionForge PreOS\" /application osloader"));
            string ram = $@"ramdisk=[{wimVolume}:]\PartitionForge\pe\boot.wim,{device}";
            Bcd($"/set {entry} device {ram}");
            Bcd($"/set {entry} osdevice {ram}");
            Bcd($@"/set {entry} path \windows\system32\boot\{(uefi ? "winload.efi" : "winload.exe")}");
            Bcd($@"/set {entry} systemroot \windows");
            Bcd($"/set {entry} winpe yes");
            Bcd($"/set {entry} detecthal yes");
            Bcd($"/displayorder {entry} /addlast");

            // 4) plan (UTF-8 có BOM để PowerShell 5.1 trong WinPE đọc đúng tiếng Việt)
            var plan = new PreOsPlan(1, DateTime.Now, uefi ? "uefi" : "bios", $"{wimVolume}:",
                new PlanBcd(entry, device, previousDefault), steps, shutdownAtEnd);
            Directory.CreateDirectory(PreOsDir);
            File.Delete(ResultPath);
            Durable.WriteAllText(PlanPath, JsonSerializer.Serialize(plan, Json), new UTF8Encoding(true));

            // 5) cuối cùng mới đặt mặc định
            Bcd($"/default {entry}");
            return plan;
        }
        catch
        {
            TryBcd($"/default {previousDefault}");
            if (entry is not null) TryBcd($"/delete {entry} /f");
            if (device is not null) TryBcd($"/delete {device} /f");
            TryDelete(PlanPath);
            throw;
        }
    }

    /// <summary>Lần chạy WinPE trước bị lỗi: đặt lại WinPE làm mặc định để khởi động lại và chạy tiếp
    /// (run-plan.ps1 tiếp tục từ state.json/journal trên volume làm việc).</summary>
    public void Rearm(PreOsPlan plan)
    {
        TryDelete(ResultPath);
        Bcd($"/default {plan.Bcd.PeEntry}");
    }

    /// <summary>Hủy plan chưa chạy: khôi phục mục mặc định, xóa mục WinPE và plan.</summary>
    public void Cancel(PreOsPlan plan)
    {
        TryBcd($"/default {plan.Bcd.PreviousDefault}");
        Cleanup(plan);
    }

    /// <summary>Sau khi WinPE chạy xong: xóa mục BCD, chuyển plan/kết quả/log vào thư mục lịch sử.</summary>
    public void Cleanup(PreOsPlan plan)
    {
        // Nếu WinPE không khôi phục được (không thấy BCD store) thì làm ở đây
        if (TryBcd("/enum {default} /v") is { } current && current.Contains(plan.Bcd.PeEntry, StringComparison.OrdinalIgnoreCase))
            TryBcd($"/default {plan.Bcd.PreviousDefault}");
        TryBcd($"/delete {plan.Bcd.PeEntry} /f");
        TryBcd($"/delete {plan.Bcd.DeviceEntry} /f");

        string history = Path.Combine(PreOsDir, "history", DateTime.Now.ToString("yyyyMMdd-HHmmss"));
        Directory.CreateDirectory(history);
        foreach (string name in new[] { "plan.json", "result.json", "run.log" })
        {
            string src = Path.Combine(PreOsDir, name);
            if (File.Exists(src)) File.Move(src, Path.Combine(history, name), overwrite: true);
        }
        // boot.wim copy trên volume khác: để lại cũng được, nhưng dọn cho sạch
        string copied = $@"{plan.WimVolume}\PartitionForge\pe";
        if (!copied.StartsWith(SystemLetter.ToString(), StringComparison.OrdinalIgnoreCase))
        {
            TryDelete(Path.Combine(copied, "boot.wim"));
            TryDelete(Path.Combine(copied, "boot.sdi"));
        }
    }

    public static void Reboot() =>
        Process.Start(new ProcessStartInfo("shutdown.exe", "/r /t 5 /c \"PartitionForge: khoi dong vao WinPE\"")
        {
            UseShellExecute = false,
            CreateNoWindow = true,
        });

    // ---------- bcdedit ----------

    [GeneratedRegex(@"\{[0-9a-fA-F]{8}-[0-9a-fA-F]{4}-[0-9a-fA-F]{4}-[0-9a-fA-F]{4}-[0-9a-fA-F]{12}\}")]
    private static partial Regex GuidRegex();

    /// <summary>bcdedit xuất theo ngôn ngữ hệ thống → chỉ dựa vào GUID đầu tiên, không dựa vào nhãn.</summary>
    private static string FirstGuid(string output) =>
        GuidRegex().Match(output) is { Success: true } m
            ? m.Value
            : throw new InvalidOperationException($"Không đọc được GUID từ bcdedit:\n{output}");

    private static string Bcd(string args)
    {
        using var proc = Process.Start(new ProcessStartInfo("bcdedit.exe", args)
        {
            UseShellExecute = false,
            CreateNoWindow = true,
            RedirectStandardOutput = true,
            RedirectStandardError = true,
        }) ?? throw new InvalidOperationException("Không chạy được bcdedit.exe");
        string stdout = proc.StandardOutput.ReadToEnd();
        string stderr = proc.StandardError.ReadToEnd();
        proc.WaitForExit();
        if (proc.ExitCode != 0)
            throw new InvalidOperationException($"bcdedit {args} lỗi ({proc.ExitCode}): {stderr}{stdout}".Trim());
        return stdout;
    }

    private static string? TryBcd(string args)
    {
        try { return Bcd(args); }
        catch (InvalidOperationException) { return null; }
    }

    private static void TryDelete(string path)
    {
        try { File.Delete(path); }
        catch (IOException) { }
        catch (UnauthorizedAccessException) { }
    }

    // ---------- firmware ----------

    [DllImport("kernel32.dll", SetLastError = true)]
    [return: MarshalAs(UnmanagedType.Bool)]
    private static extern bool GetFirmwareType(out uint firmwareType);

    public static bool IsUefi() => GetFirmwareType(out uint type) && type == 2; // FirmwareTypeUefi
}
