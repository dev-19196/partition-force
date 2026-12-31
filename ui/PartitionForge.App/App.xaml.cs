using System.Windows;
using System.Windows.Threading;
using PartitionForge.Services;

namespace PartitionForge;

public partial class App : Application
{
    protected override void OnStartup(StartupEventArgs e)
    {
        Theme.Initialize(this);
        base.OnStartup(e);
    }

    private void OnUnhandledException(object sender, DispatcherUnhandledExceptionEventArgs e)
    {
        MessageBox.Show(e.Exception.ToString(), "Lỗi không mong đợi", MessageBoxButton.OK, MessageBoxImage.Error);
        e.Handled = true;
    }
}
