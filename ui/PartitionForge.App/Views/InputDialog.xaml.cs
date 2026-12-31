using System.Globalization;
using System.Windows;

namespace PartitionForge.Views;

public partial class InputDialog : Window
{
    private InputDialog(string title, string prompt, string hint, string initial)
    {
        InitializeComponent();
        Title = title;
        PromptText.Text = prompt;
        HintText.Text = hint;
        HintText.Visibility = string.IsNullOrEmpty(hint) ? Visibility.Collapsed : Visibility.Visible;
        ValueBox.Text = initial;
        Loaded += (_, _) =>
        {
            ValueBox.Focus();
            ValueBox.SelectAll();
        };
    }

    private void Ok_Click(object sender, RoutedEventArgs e) => DialogResult = true;

    public static string? AskText(string title, string prompt, string initial = "", string hint = "")
    {
        var dlg = new InputDialog(title, prompt, hint, initial) { Owner = Application.Current.MainWindow };
        return dlg.ShowDialog() == true ? dlg.ValueBox.Text.Trim() : null;
    }

    /// <summary>Hỏi một số nguyên (MiB) trong khoảng [min, max]. Null nếu hủy.</summary>
    public static ulong? AskMiB(string title, string prompt, ulong initial, ulong min, ulong max)
    {
        string hint = $"Đơn vị MiB. Khoảng hợp lệ: {min:N0} – {max:N0} MiB";
        string? text = AskText(title, prompt, initial.ToString(CultureInfo.InvariantCulture), hint);
        while (text is not null)
        {
            if (ulong.TryParse(text.Replace(",", "").Replace(".", ""), NumberStyles.None, CultureInfo.InvariantCulture, out var v)
                && v >= min && v <= max)
                return v;
            MessageBox.Show($"Nhập số trong khoảng {min:N0} – {max:N0}.", title, MessageBoxButton.OK, MessageBoxImage.Warning);
            text = AskText(title, prompt, text, hint);
        }
        return null;
    }
}
