using System.Globalization;
using System.Windows;
using System.Windows.Controls;
using System.Windows.Controls.Primitives;
using System.Windows.Input;
using PartitionForge.Models;

namespace PartitionForge.Views;

public sealed record ResizeMoveResult(ulong Offset, ulong Size);

/// <summary>
/// Chọn vị trí + kích thước mới trong khoảng trống liền kề [lo, hi). Mọi tính toán theo MiB.
/// Nếu người dùng không đổi một giá trị thì trả lại đúng giá trị byte gốc (partition có thể không căn MiB).
/// </summary>
public partial class ResizeMoveDialog : Window
{
    private readonly ulong _loMiB;          // đầu khoảng trống (MiB tuyệt đối)
    private readonly ulong _totalMiB;       // độ dài khoảng [lo, hi)
    private readonly ulong _minSizeMiB;
    private readonly bool _canMove;
    private readonly ulong _origOffset, _origSize;
    private readonly ulong _initBefore, _initSize;
    private readonly FatLimits? _fat;

    private ulong _before, _size;
    private ulong _dragBefore, _dragSize;
    private double _dragX;
    private bool _updating;

    private ulong After => _totalMiB - _before - _size;

    private ResizeMoveDialog(string display, ulong lo, ulong hi, ulong offset, ulong size,
        ulong minSize, bool canMove, string? moveBlockedReason, string? note, FatLimits? fat)
    {
        InitializeComponent();
        _fat = fat;
        _origOffset = offset;
        _origSize = size;
        _canMove = canMove;

        ulong offMiB = offset / Bytes.MiB;
        ulong sizeMiB = Math.Max(1, size / Bytes.MiB);
        _loMiB = Math.Min((lo + Bytes.MiB - 1) / Bytes.MiB, offMiB);
        ulong hiMiB = Math.Max(hi / Bytes.MiB, offMiB + sizeMiB);
        _totalMiB = hiMiB - _loMiB;
        _minSizeMiB = Math.Clamp((minSize + Bytes.MiB - 1) / Bytes.MiB, 1, sizeMiB);

        _initBefore = _before = offMiB - _loMiB;
        _initSize = _size = sizeMiB;

        HeaderText.Text = $"{display} — hiện tại {Bytes.Format(size)} tại {offMiB:N0} MiB";
        LimitText.Text = $"Khoảng trống liền kề: {_loMiB:N0} – {hiMiB:N0} MiB · kích thước tối thiểu {_minSizeMiB:N0} MiB";
        if (!canMove)
        {
            LeftThumb.IsEnabled = false;
            BodyThumb.IsEnabled = false;
            BeforeBox.IsReadOnly = true;
            WarnText.Text = $"Chỉ thay đổi được mép phải. {moveBlockedReason}";
        }
        else if (!string.IsNullOrEmpty(note))
        {
            WarnText.Text = note;
        }
        Loaded += (_, _) => Refresh();
    }

    public ResizeMoveResult? Result { get; private set; }

    public static ResizeMoveResult? Ask(string display, ulong lo, ulong hi, ulong offset, ulong size,
        ulong minSize, bool canMove, string? moveBlockedReason, string? note = null, FatLimits? fat = null)
    {
        var dlg = new ResizeMoveDialog(display, lo, hi, offset, size, minSize, canMove, moveBlockedReason, note, fat)
        {
            Owner = Application.Current.MainWindow,
        };
        return dlg.ShowDialog() == true ? dlg.Result : null;
    }

    // ---------- trạng thái ----------

    private void SetBeforeKeepEnd(ulong before)
    {
        ulong end = _before + _size;
        before = Math.Min(before, end - _minSizeMiB);
        _size = end - before;
        _before = before;
    }

    private void Refresh()
    {
        _updating = true;
        // Cùng định dạng số với phần chữ xung quanh: "315,513" trên máy tiếng Việt dễ bị đọc thành số thập phân
        BeforeBox.Text = _before.ToString("N0", CultureInfo.CurrentCulture);
        SizeBox.Text = _size.ToString("N0", CultureInfo.CurrentCulture);
        AfterBox.Text = After.ToString("N0", CultureInfo.CurrentCulture);
        _updating = false;

        double px = Track.ActualWidth;
        if (px > 0 && _totalMiB > 0)
        {
            double x = _before * px / _totalMiB;
            double w = Math.Max(_size * px / _totalMiB, 24);
            x = Math.Min(x, px - w);
            Block.Width = w;
            Canvas.SetLeft(Block, x);
            BodyThumb.Width = Math.Max(w - 20, 4);
            Canvas.SetLeft(BodyThumb, x + 10);
            Canvas.SetLeft(LeftThumb, x);
            Canvas.SetLeft(RightThumb, x + w - RightThumb.Width);
        }
        BlockText.Text = Bytes.Format(_size * Bytes.MiB);

        var (offset, size) = Compute();
        bool moving = offset != _origOffset;
        bool resizing = size != _origSize;
        string how = _fat is null ? "Windows"
            : _fat.InPlace(size) ? "sửa bảng FAT"
            : size < _origSize ? "dời file ở cuối ổ vào chỗ trống, có journal"
            : "tạo bảng FAT lớn hơn, có journal";
        PlanText.Text = (moving, resizing) switch
        {
            (false, false) => "Không có thay đổi.",
            (false, true) => size > _origSize ? $"Sẽ thực hiện: mở rộng ({how})." : $"Sẽ thực hiện: thu nhỏ ({how}).",
            (true, false) => "Sẽ thực hiện: di chuyển (ghi sector trực tiếp, có journal).",
            (true, true) when size < _origSize => $"Sẽ thực hiện: 1) thu nhỏ ({how}) → 2) di chuyển (ghi sector).",
            _ => $"Sẽ thực hiện: 1) di chuyển (ghi sector) → 2) mở rộng ({how}).",
        };
        OkButton.IsEnabled = moving || resizing;
    }

    private (ulong Offset, ulong Size) Compute() =>
        (_before == _initBefore ? _origOffset : (_loMiB + _before) * Bytes.MiB,
         _size == _initSize ? _origSize : _size * Bytes.MiB);

    // ---------- kéo thả ----------

    private double MiBPerPixel => Track.ActualWidth > 0 ? _totalMiB / Track.ActualWidth : 0;

    private long DragDeltaMiB() => (long)Math.Round((Mouse.GetPosition(Track).X - _dragX) * MiBPerPixel);

    private static ulong Clamp(long value, ulong min, ulong max) =>
        value < (long)min ? min : value > (long)max ? max : (ulong)value;

    private void Thumb_DragStarted(object sender, DragStartedEventArgs e)
    {
        _dragX = Mouse.GetPosition(Track).X;
        _dragBefore = _before;
        _dragSize = _size;
    }

    private void Body_DragDelta(object sender, DragDeltaEventArgs e)
    {
        if (!_canMove) return;
        _before = Clamp((long)_dragBefore + DragDeltaMiB(), 0, _totalMiB - _size);
        Refresh();
    }

    private void Left_DragDelta(object sender, DragDeltaEventArgs e)
    {
        if (!_canMove) return;
        ulong end = _dragBefore + _dragSize;
        _before = Clamp((long)_dragBefore + DragDeltaMiB(), 0, end - _minSizeMiB);
        _size = end - _before;
        Refresh();
    }

    private void Right_DragDelta(object sender, DragDeltaEventArgs e)
    {
        _size = Clamp((long)_dragSize + DragDeltaMiB(), _minSizeMiB, _totalMiB - _before);
        Refresh();
    }

    private void Track_SizeChanged(object sender, SizeChangedEventArgs e) => Refresh();

    // ---------- nhập số ----------

    private void Box_KeyDown(object sender, KeyEventArgs e)
    {
        if (e.Key == Key.Enter) Box_Commit(sender, e);
    }

    private void Box_Commit(object sender, RoutedEventArgs e)
    {
        if (_updating || sender is not TextBox box) return;
        // Bỏ dấu phân cách hàng nghìn của mọi ngôn ngữ: phẩy, chấm, nháy, khoảng trắng (kể cả không ngắt dòng)
        string raw = string.Concat(box.Text.Where(c => c is not (',' or '.' or '\'' or '’') && !char.IsWhiteSpace(c)));
        if (!long.TryParse(raw, NumberStyles.AllowLeadingSign, CultureInfo.InvariantCulture, out long v))
        {
            Refresh();
            return;
        }

        if (box == BeforeBox && _canMove)
        {
            SetBeforeKeepEnd(Clamp(v, 0, _totalMiB - _minSizeMiB));
        }
        else if (box == SizeBox)
        {
            _size = Clamp(v, _minSizeMiB, _totalMiB - _before);
        }
        else if (box == AfterBox)
        {
            // Đổi "trống phía sau": ưu tiên co/giãn mép phải; nếu cần thêm chỗ và được phép thì đẩy cả partition
            ulong after = Clamp(v, 0, _totalMiB - _minSizeMiB);
            ulong end = _totalMiB - after;
            if (end >= _before + _minSizeMiB) _size = end - _before;
            else if (_canMove)
            {
                _size = _minSizeMiB;
                _before = end - _size;
            }
        }
        Refresh();
    }

    private void Ok_Click(object sender, RoutedEventArgs e)
    {
        var (offset, size) = Compute();
        Result = new ResizeMoveResult(offset, size);
        DialogResult = true;
    }
}
