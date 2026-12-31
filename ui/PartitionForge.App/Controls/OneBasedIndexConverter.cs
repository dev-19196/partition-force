using System.Globalization;
using System.Windows.Data;

namespace PartitionForge.Controls;

/// <summary>Số thứ tự bước trong hàng đợi: AlternationIndex (từ 0) → hiển thị từ 1.</summary>
public sealed class OneBasedIndexConverter : IValueConverter
{
    public object Convert(object value, Type targetType, object parameter, CultureInfo culture) =>
        value is int i ? (i + 1).ToString(culture) : "";

    public object ConvertBack(object value, Type targetType, object parameter, CultureInfo culture) =>
        throw new NotSupportedException();
}
