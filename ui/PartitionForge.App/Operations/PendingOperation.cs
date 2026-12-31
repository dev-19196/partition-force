using PartitionForge.Models;
using PartitionForge.Services;

namespace PartitionForge.Operations;

public sealed record OperationContext(
    StorageService Storage,
    CoreService Core,
    string JournalDirectory,
    Action<string> Log);

/// <summary>
/// Thao tác trong hàng đợi.
/// - <see cref="Project"/>: kiểm tra và áp lên bố cục ảo (chạy khi thêm vào hàng đợi và mỗi lần dựng lại preview).
/// - <see cref="Execute"/>: thực thi thật, kiểm tra lại với trạng thái disk thật ngay trước khi ghi.
/// Partition được nhận diện bằng offset dự kiến (không dùng PartitionNumber vì số này có thể đổi
/// sau khi thao tác trước tạo/xóa/di chuyển partition).
/// </summary>
public abstract class PendingOperation
{
    public abstract string Title { get; }

    /// <summary>Thao tác ghi sector trực tiếp, Windows không hoàn tác được.</summary>
    public virtual bool IsRawWrite => false;

    public abstract uint DiskNumber { get; }

    /// <summary>Phải chạy ngoài Windows (WinPE), vd di chuyển partition C:.</summary>
    public virtual bool RequiresPreOS => false;

    /// <summary>Vùng disk bị chạm tới, tính ở lần Project gần nhất.</summary>
    public AffectedRange? Affected { get; protected set; }

    /// <summary>Id disk dùng trong plan khi id đã đổi do thao tác trước (vd resize sau khi clone với id mới).</summary>
    public string? PlanDiskIdOverride { get; init; }

    /// <summary>Thao tác phải đứng cuối hàng đợi (vd clone giữ nguyên id: hai disk trùng id, không nhận diện được nữa).</summary>
    public virtual bool MustBeLast => false;

    /// <summary>Thực thi được trong WinPE (run-plan.ps1 có bước tương ứng).</summary>
    public virtual bool SupportsPreOS => false;

    /// <summary>Phải là thao tác duy nhất trên disk của nó trong hàng đợi (vd đổi kiểu bảng).</summary>
    public virtual bool ExclusiveOnDisk => false;

    /// <summary>Bước tương ứng trong plan.json cho chế độ PreOS.</summary>
    public abstract PlanStep ToPlanStep(string diskId);

    /// <summary>Validate + sửa <paramref name="layout"/>. Ném InvalidOperationException nếu không hợp lệ.</summary>
    public abstract void Project(VirtualDisk layout);

    protected abstract void Execute(OperationContext ctx, IProgress<double> progress, CancellationToken ct);

    public Task RunAsync(OperationContext ctx, IProgress<double> progress, CancellationToken ct) =>
        Task.Run(() => Execute(ctx, progress, ct), ct);

    public override string ToString() => Title;

    protected static void Require(bool condition, string message)
    {
        if (!condition) throw new InvalidOperationException(message);
    }

    /// <summary>Tìm PartitionNumber hiện tại trên disk thật theo offset.</summary>
    protected uint Resolve(OperationContext ctx, ulong offset) =>
        ctx.Storage.FindPartitionNumberByOffset(DiskNumber, offset)
        ?? throw new InvalidOperationException(
            $"Disk {DiskNumber}: không thấy partition tại {offset / Bytes.MiB:N0} MiB trên disk thật.");

    protected static string At(ulong offset) => $"@{offset / Bytes.MiB:N0} MiB";
}
