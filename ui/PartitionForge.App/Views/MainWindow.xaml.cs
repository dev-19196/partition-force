using System.Windows;
using System.Windows.Input;
using PartitionForge.Services;
using PartitionForge.ViewModels;

namespace PartitionForge.Views;

public partial class MainWindow : Window
{
    private readonly MainViewModel _vm = new();

    public MainWindow()
    {
        InitializeComponent();
        // Màn hình nhỏ hoặc phóng chữ lớn: cửa sổ rộng hơn vùng làm việc sẽ bị khuất thanh tiêu đề
        var area = SystemParameters.WorkArea;
        (MinWidth, MinHeight) = (Math.Min(MinWidth, area.Width), Math.Min(MinHeight, area.Height));
        (Width, Height) = (Math.Min(Width, area.Width), Math.Min(Height, area.Height));
        DataContext = _vm;
        SourceInitialized += (_, _) => Theme.ApplyTitleBar(this);
        Loaded += async (_, _) => await _vm.InitializeAsync();
        Closing += (_, e) =>
        {
            // IsWaiting = chỉ đang đọc thông tin, đóng lúc này không ảnh hưởng gì tới disk
            if (_vm.IsBusy && !_vm.IsWaiting)
            {
                MessageBox.Show("Đang thực thi thao tác, không thể đóng.", "PartitionForge");
                e.Cancel = true;
            }
        };
        Closed += (_, _) => _vm.Dispose();
    }

    /// <summary>Double-click: partition → Resize/Di chuyển, vùng trống → Tạo partition.</summary>
    private void DiskMap_MouseDoubleClick(object sender, MouseButtonEventArgs e)
    {
        if (_vm.SelectedSegment is not { } seg) return;
        var cmd = seg.IsUnallocated ? _vm.CreateCommand : _vm.ResizeMoveCommand;
        if (cmd.CanExecute(null)) cmd.Execute(null);
    }
}
