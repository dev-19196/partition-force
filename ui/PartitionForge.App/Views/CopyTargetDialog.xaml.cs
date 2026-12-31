using System.Windows;
using System.Windows.Controls;
using System.Windows.Input;
using PartitionForge.Models;

namespace PartitionForge.Views;

/// <summary>Một vùng trống có thể nhận bản sao.</summary>
public sealed record CopyTarget(DiskInfo Disk, ulong Offset, ulong Free)
{
    public string Title => $"Disk {Disk.Number} · {Disk.FriendlyName}";
    public string Subtitle => $"Trống {Bytes.Format(Free)} tại {Offset / Bytes.MiB:N0} MiB · {Disk.Style.ToString().ToUpperInvariant()}";
}

public partial class CopyTargetDialog : Window
{
    private CopyTargetDialog(string header, IReadOnlyList<CopyTarget> targets)
    {
        InitializeComponent();
        HeaderText.Text = header;
        TargetList.ItemsSource = targets;
    }

    public static (CopyTarget Target, bool KeepGuid)? Ask(string header, IReadOnlyList<CopyTarget> targets)
    {
        var dlg = new CopyTargetDialog(header, targets) { Owner = Application.Current.MainWindow };
        return dlg.ShowDialog() == true && dlg.TargetList.SelectedItem is CopyTarget t
            ? (t, dlg.KeepGuidBox.IsChecked == true)
            : null;
    }

    private void TargetList_SelectionChanged(object sender, SelectionChangedEventArgs e)
    {
        OkButton.IsEnabled = TargetList.SelectedItem is CopyTarget;
    }

    private void TargetList_MouseDoubleClick(object sender, MouseButtonEventArgs e)
    {
        if (TargetList.SelectedItem is CopyTarget) DialogResult = true;
    }

    private void Ok_Click(object sender, RoutedEventArgs e) => DialogResult = true;
}
