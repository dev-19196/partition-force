using System.Windows;
using System.Windows.Controls;
using PartitionForge.Models;

namespace PartitionForge.Controls;

/// <summary>Xếp con theo chiều ngang, rộng tỉ lệ với IWeighted.Weight của DataContext (có độ rộng tối thiểu).</summary>
public sealed class ProportionalPanel : Panel
{
    public static readonly DependencyProperty MinItemWidthProperty = DependencyProperty.Register(
        nameof(MinItemWidth), typeof(double), typeof(ProportionalPanel),
        new FrameworkPropertyMetadata(48.0, FrameworkPropertyMetadataOptions.AffectsMeasure));

    public double MinItemWidth
    {
        get => (double)GetValue(MinItemWidthProperty);
        set => SetValue(MinItemWidthProperty, value);
    }

    /// <summary>Độ rộng tối thiểu của phần tử phụ (<see cref="IWeighted.IsMinor"/>).</summary>
    public double MinorItemWidth { get; set; } = 20;

    private double MinWidthOf(UIElement e) =>
        e is FrameworkElement { DataContext: IWeighted { IsMinor: true } } ? MinorItemWidth : MinItemWidth;

    private static double WeightOf(UIElement e) =>
        e is FrameworkElement { DataContext: IWeighted w } ? Math.Max(w.Weight, 0) : 1;

    private double[] ComputeWidths(double total)
    {
        int n = InternalChildren.Count;
        var widths = new double[n];
        if (n == 0) return widths;

        double sum = 0, minTotal = 0;
        for (int i = 0; i < n; i++)
        {
            sum += WeightOf(InternalChildren[i]);
            minTotal += MinWidthOf(InternalChildren[i]);
        }
        // Không đủ chỗ cho mọi độ rộng tối thiểu → co đều
        double shrink = minTotal > total ? total / minTotal : 1;
        double remaining = Math.Max(0, total - minTotal);

        for (int i = 0; i < n; i++)
        {
            double share = sum > 0 ? WeightOf(InternalChildren[i]) / sum : 1.0 / n;
            widths[i] = MinWidthOf(InternalChildren[i]) * shrink + remaining * share;
        }
        return widths;
    }

    protected override Size MeasureOverride(Size availableSize)
    {
        double total = double.IsInfinity(availableSize.Width) ? 800 : availableSize.Width;
        var widths = ComputeWidths(total);
        double height = 0;
        for (int i = 0; i < InternalChildren.Count; i++)
        {
            InternalChildren[i].Measure(new Size(widths[i], availableSize.Height));
            height = Math.Max(height, InternalChildren[i].DesiredSize.Height);
        }
        return new Size(total, double.IsInfinity(availableSize.Height) ? height : availableSize.Height);
    }

    protected override Size ArrangeOverride(Size finalSize)
    {
        var widths = ComputeWidths(finalSize.Width);
        double x = 0;
        for (int i = 0; i < InternalChildren.Count; i++)
        {
            InternalChildren[i].Arrange(new Rect(x, 0, widths[i], finalSize.Height));
            x += widths[i];
        }
        return finalSize;
    }
}
