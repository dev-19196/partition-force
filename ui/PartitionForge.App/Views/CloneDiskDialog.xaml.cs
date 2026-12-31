using System.Text;
using System.Windows;
using System.Windows.Controls;
using PartitionForge.Models;
using PartitionForge.Operations;

namespace PartitionForge.Views;

public sealed record CloneChoice(DiskInfo Target, bool KeepIds, ClonePlan Plan);

public partial class CloneDiskDialog : Window
{
    private sealed record ExtendOption(string Text, VirtualPartition? Partition);

    private readonly DiskInfo _source;
    private readonly IReadOnlyList<VirtualPartition> _parts;
    private readonly IReadOnlyDictionary<ulong, ulong> _minSizes;
    private ClonePlan? _plan;

    private CloneDiskDialog(DiskInfo source, IReadOnlyList<VirtualPartition> parts, IReadOnlyList<DiskInfo> targets,
        IReadOnlyDictionary<ulong, ulong> minSizes)
    {
        InitializeComponent();
        _source = source;
        _parts = parts;
        _minSizes = minSizes;
        HeaderText.Text = $"Clone {source.Header} · {source.FriendlyName}";

        var options = new List<ExtendOption> { new("(Không mở rộng — giữ nguyên vị trí)", null) };
        options.AddRange(parts.Where(p => !p.IsSystem && !p.IsMsr)
            .Select(p => new ExtendOption($"{p.Display} — {Bytes.Format(p.Size)} @ {p.Offset / Bytes.MiB:N0} MiB", p)));
        ExtendBox.ItemsSource = options;
        // mặc định: ổ Windows, nếu không có thì partition lớn nhất
        var preferred = parts.FirstOrDefault(p => p.IsBoot)
                        ?? parts.Where(p => !p.IsSystem && !p.IsMsr).MaxBy(p => p.Size);
        ExtendBox.SelectedItem = options.FirstOrDefault(o => ReferenceEquals(o.Partition, preferred)) ?? options[0];

        TargetList.ItemsSource = targets;
        if (targets.Count == 1) TargetList.SelectedIndex = 0;
        Recompute();
    }

    public static CloneChoice? Ask(DiskInfo source, IReadOnlyList<VirtualPartition> parts, IReadOnlyList<DiskInfo> targets,
        IReadOnlyDictionary<ulong, ulong> minSizes)
    {
        var dlg = new CloneDiskDialog(source, parts, targets, minSizes) { Owner = Application.Current.MainWindow };
        return dlg.ShowDialog() == true && dlg.TargetList.SelectedItem is DiskInfo t && dlg._plan is { } plan
            ? new CloneChoice(t, dlg.KeepIdsBox.IsChecked == true, plan)
            : null;
    }

    private void Option_Changed(object sender, RoutedEventArgs e) => Recompute();

    private void Recompute()
    {
        // Sự kiện có thể bắn trong InitializeComponent trước khi các field được gán
        if (_source is null || PreviewBox is null || WarnText is null || OkButton is null) return;

        _plan = null;
        OkButton.IsEnabled = false;
        WarnText.Text = "";
        if (TargetList.SelectedItem is not DiskInfo target)
        {
            PreviewBox.Text = "Chọn disk đích.";
            return;
        }

        try
        {
            var extend = (ExtendBox.SelectedItem as ExtendOption)?.Partition;
            var plan = ClonePlan.Compute(_source, _parts, target, extend, _minSizes);
            var sb = new StringBuilder();
            sb.AppendLine($"{"Partition",-28} {"Nguồn (MiB)",12} {"Đích (MiB)",12} {"Dung lượng",12}");
            foreach (var it in plan.Items)
                sb.AppendLine($"{Trunc(it.Source.Display, 28),-28} {it.Source.Offset / Bytes.MiB,12:N0} {it.DstOffset / Bytes.MiB,12:N0} {Bytes.Format(it.Source.Size),12}");
            if (plan.Extend is { } ex && plan.ExtendToSize > 0)
                sb.AppendLine($"→ {ex.Display} có thể mở rộng tới {Bytes.Format(plan.ExtendToSize)}");
            if (plan.Extend is { } sh && plan.ShrinkTo > 0)
                sb.AppendLine($"→ {sh.Display} sẽ được THU NHỎ trên disk nguồn: {Bytes.Format(sh.Size)} → {Bytes.Format(plan.ShrinkTo)} (trước khi clone)");
            PreviewBox.Text = sb.ToString();

            var warns = new List<string>();
            if (target.Partitions.Any(p => !VirtualPartition.From(p).IsMsr))
                warns.Add($"Disk {target.Number} còn partition: thêm thao tác Xóa chúng vào hàng đợi trước.");
            if (KeepIdsBox.IsChecked == true && plan.ExtendToSize > 0)
                warns.Add("Giữ ID: phần mở rộng làm sau khi đã tháo disk cũ và khởi động từ disk mới (Resize ngay trong Windows).");
            if (_source.IsBoot)
                warns.Add("Nguồn là disk Windows đang chạy → clone ở chế độ PreOS (khởi động lại vào WinPE).");
            WarnText.Text = string.Join("\n", warns);

            _plan = plan;
            OkButton.IsEnabled = true;
        }
        catch (InvalidOperationException ex)
        {
            PreviewBox.Text = "";
            WarnText.Text = ex.Message;
        }
    }

    private static string Trunc(string s, int n) => s.Length <= n ? s : s[..(n - 1)] + "…";

    private void Ok_Click(object sender, RoutedEventArgs e) => DialogResult = true;
}
