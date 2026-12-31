using System.Runtime.InteropServices;
using System.Windows;
using System.Windows.Interop;
using Microsoft.Win32;

namespace PartitionForge.Services;

/// <summary>
/// Chọn bảng màu sáng/tối theo cài đặt "app mode" của Windows, áp dụng một lần lúc khởi động.
/// Ghi đè khi cần kiểm tra giao diện: đặt biến môi trường PFORGE_THEME=light|dark.
/// </summary>
internal static class Theme
{
    private const int DwmUseImmersiveDarkMode = 20;       // Windows 10 2004 trở lên
    private const int DwmUseImmersiveDarkModeLegacy = 19; // Windows 10 1809–1909, Server 2019

    public static bool IsDark { get; private set; }

    /// <summary>Gọi trước khi tạo cửa sổ đầu tiên. App.xaml phải đặt bảng màu ở MergedDictionaries[0].</summary>
    public static void Initialize(Application app)
    {
        IsDark = Environment.GetEnvironmentVariable("PFORGE_THEME")?.ToLowerInvariant() switch
        {
            "dark" => true,
            "light" => false,
            _ => WindowsUsesDark(),
        };
        if (IsDark)
            app.Resources.MergedDictionaries[0] = new ResourceDictionary
            {
                Source = new Uri("pack://application:,,,/PartitionForge;component/Themes/Colors.Dark.xaml"),
            };
        EventManager.RegisterClassHandler(typeof(Window), FrameworkElement.LoadedEvent,
            new RoutedEventHandler((sender, _) => ApplyTitleBar((Window)sender)));
    }

    private static bool WindowsUsesDark() =>
        Registry.GetValue(@"HKEY_CURRENT_USER\Software\Microsoft\Windows\CurrentVersion\Themes\Personalize",
            "AppsUseLightTheme", 1) is 0;

    /// <summary>
    /// Thanh tiêu đề do Windows vẽ; bản Windows không hỗ trợ thì giữ màu mặc định. Hộp thoại được gọi tự động khi Loaded;
    /// cửa sổ chính phải tự gọi ở SourceInitialized, vì đặt sau khi đã hiện thì thanh tiêu đề vẫn trắng tới lần vẽ lại sau.
    /// </summary>
    public static void ApplyTitleBar(Window window)
    {
        if (!IsDark) return;
        IntPtr hwnd = new WindowInteropHelper(window).Handle;
        if (hwnd == IntPtr.Zero) return;
        int on = 1;
        if (DwmSetWindowAttribute(hwnd, DwmUseImmersiveDarkMode, ref on, sizeof(int)) != 0)
            DwmSetWindowAttribute(hwnd, DwmUseImmersiveDarkModeLegacy, ref on, sizeof(int));
    }

    [DllImport("dwmapi.dll")]
    private static extern int DwmSetWindowAttribute(IntPtr hwnd, int attribute, ref int value, int size);
}
