using System.Collections.ObjectModel;
using System.IO;
using System.Windows;
using CommunityToolkit.Mvvm.ComponentModel;
using CommunityToolkit.Mvvm.Input;
using PartitionForge.Models;
using PartitionForge.Operations;
using PartitionForge.Services;
using PartitionForge.Views;

namespace PartitionForge.ViewModels;

public sealed partial class MainViewModel : ObservableObject, IDisposable
{
    private readonly StorageService _storage = new();
    private readonly CoreService _core = new();
    private readonly PreOsService _preOs = new();
    private readonly OperationContext _ctx;
    private bool _coreAvailable = true;

    public ObservableCollection<DiskInfo> Disks { get; } = [];
    public ObservableCollection<DiskSegment> Segments { get; } = [];
    public ObservableCollection<PendingOperation> Queue { get; } = [];
    public ObservableCollection<string> Log { get; } = [];

    [ObservableProperty]
    [NotifyCanExecuteChangedFor(nameof(CloneDiskCommand), nameof(ConvertDiskCommand))]
    private DiskInfo? _selectedDisk;

    [ObservableProperty]
    [NotifyCanExecuteChangedFor(nameof(ResizeMoveCommand), nameof(FormatCommand),
        nameof(DeleteCommand), nameof(CreateCommand), nameof(CopyCommand))]
    private DiskSegment? _selectedSegment;

    [ObservableProperty]
    [NotifyCanExecuteChangedFor(nameof(RefreshCommand), nameof(ResizeMoveCommand), nameof(CopyCommand), nameof(CloneDiskCommand),
        nameof(ConvertDiskCommand),
        nameof(FormatCommand), nameof(DeleteCommand), nameof(CreateCommand), nameof(ApplyCommand),
        nameof(ClearQueueCommand), nameof(UndoLastCommand))]
    private bool _isBusy;

    [ObservableProperty]
    private double _progress;

    [ObservableProperty]
    private string _status = "Sẵn sàng";

    /// <summary>Đang chờ một bước không đo được tiến độ (vd hỏi Windows giới hạn thu nhỏ).</summary>
    [ObservableProperty]
    private bool _isWaiting;

    /// <summary>Disk map đang hiện bố cục dự kiến (sau khi áp dụng hàng đợi) thay vì bố cục hiện tại.</summary>
    [ObservableProperty]
    private bool _isPreview;

    /// <summary>Dòng đang chọn trong bảng, luôn khớp với <see cref="SelectedSegment"/>.</summary>
    [ObservableProperty]
    private PartitionInfo? _selectedRow;

    /// <summary>Có plan PreOS đang chờ khởi động lại → khóa Áp dụng, hiện banner.</summary>
    [ObservableProperty]
    [NotifyCanExecuteChangedFor(nameof(ApplyCommand), nameof(CancelPreOsCommand), nameof(RebootNowCommand))]
    private bool _isPreOsArmed;

    [ObservableProperty]
    private string _preOsBanner = "";

    public MainViewModel()
    {
        string journalDir = Path.Combine(
            Environment.GetFolderPath(Environment.SpecialFolder.CommonApplicationData), "PartitionForge", "journal");
        _ctx = new OperationContext(_storage, _core, journalDir,
            msg => Application.Current.Dispatcher.Invoke(() => AddLog(msg)));
        Queue.CollectionChanged += (_, _) =>
        {
            ApplyCommand.NotifyCanExecuteChanged();
            ClearQueueCommand.NotifyCanExecuteChanged();
            UndoLastCommand.NotifyCanExecuteChanged();
        };
    }

    public async Task InitializeAsync()
    {
        try
        {
            string version = await Task.Run(() => _core.Version);
            AddLog($"pforge_core {version}");
        }
        catch (Exception ex) when (ex is DllNotFoundException or EntryPointNotFoundException or BadImageFormatException)
        {
            _coreAvailable = false;
            AddLog("Không tải được pforge_core.dll — chức năng di chuyển partition bị tắt.");
        }

        await RefreshAsync();
        await CheckPreOsAsync();
        if (_coreAvailable) await CheckPendingJournalsAsync();
    }

    // ---------- bố cục ảo ----------

    /// <summary>Bố cục của disk sau khi áp dụng các thao tác đang chờ trên disk đó.</summary>
    private VirtualDisk Project(DiskInfo disk)
    {
        var layout = VirtualDisk.From(disk);
        foreach (var op in Queue.Where(o => o.DiskNumber == disk.Number))
        {
            op.Project(layout);
            layout.HasChanges = true;
        }
        return layout;
    }

    /// <summary>
    /// Chạy lại toàn bộ hàng đợi trên trạng thái disk thật hiện tại, bỏ các thao tác không còn hợp lệ
    /// (vd: bỏ thao tác "xóa" khiến thao tác "tạo" phía sau bị chồng lấn).
    /// </summary>
    private void Revalidate()
    {
        var layouts = new Dictionary<uint, VirtualDisk>();
        foreach (var op in Queue.ToList())
        {
            var disk = Disks.FirstOrDefault(d => d.Number == op.DiskNumber);
            if (disk is null)
            {
                Queue.Remove(op);
                AddLog($"− Bỏ \"{op.Title}\": không còn Disk {op.DiskNumber}");
                continue;
            }
            if (!layouts.TryGetValue(disk.Number, out var layout))
                layouts[disk.Number] = layout = VirtualDisk.From(disk);

            var trial = layout.Clone();
            try
            {
                op.Project(trial);
                trial.HasChanges = true;
                layouts[disk.Number] = trial;
            }
            catch (InvalidOperationException ex)
            {
                Queue.Remove(op);
                AddLog($"− Bỏ \"{op.Title}\": {ex.Message}");
            }
        }
        RebuildMap();
    }

    private void RebuildMap()
    {
        Segments.Clear();
        SelectedSegment = null;
        IsPreview = false;
        if (SelectedDisk is not { } disk) return;
        VirtualDisk layout;
        try
        {
            layout = Project(disk);
        }
        catch (InvalidOperationException)
        {
            // hàng đợi chưa được Revalidate theo disk mới — tạm hiện bố cục thật
            layout = VirtualDisk.From(disk);
        }
        foreach (var s in DiskSegment.Build(layout)) Segments.Add(s);
        IsPreview = layout.HasChanges;
    }

    partial void OnSelectedDiskChanged(DiskInfo? value)
    {
        RebuildMap();
        RefreshCommands();
    }

    partial void OnSelectedSegmentChanged(DiskSegment? value)
    {
        SelectedRow = value?.Partition?.PartitionNumber is { } n
            ? SelectedDisk?.Partitions.FirstOrDefault(p => p.PartitionNumber == n)
            : null;
        RefreshCommands();
    }

    /// <summary>
    /// Bấm một dòng trong bảng = chọn ô tương ứng trên disk map. Partition không còn trên map (đã xóa trong hàng đợi,
    /// vỏ extended) thì bỏ chọn cả hai, để lệnh không bao giờ chạy trên partition khác với dòng đang sáng.
    /// </summary>
    partial void OnSelectedRowChanged(PartitionInfo? value)
    {
        if (value is null) return;
        SelectedSegment = Segments.FirstOrDefault(s => s.Partition?.PartitionNumber == value.PartitionNumber);
        if (SelectedSegment is null) SelectedRow = null;
    }

    partial void OnIsBusyChanged(bool value) => RefreshCommands();

    /// <summary>Cập nhật CanExecute của mọi lệnh (nhiều lệnh phụ thuộc disk/partition đang chọn và trạng thái bận).</summary>
    private void RefreshCommands()
    {
        foreach (var prop in GetType().GetProperties())
            if (typeof(IRelayCommand).IsAssignableFrom(prop.PropertyType) && prop.GetValue(this) is IRelayCommand cmd)
                cmd.NotifyCanExecuteChanged();
    }

    // ---------- lệnh ----------

    private bool NotBusy() => !IsBusy;
    private bool HasPartition() => !IsBusy && SelectedSegment?.Partition is not null;
    private bool HasUnallocated() => !IsBusy && SelectedSegment is { IsUnallocated: true };
    private bool CanApply() => !IsBusy && Queue.Count > 0 && !IsPreOsArmed;
    private bool CanEditQueue() => !IsBusy && Queue.Count > 0;

    [RelayCommand(CanExecute = nameof(NotBusy))]
    private async Task RefreshAsync()
    {
        uint? keep = SelectedDisk?.Number;
        try
        {
            var disks = await Task.Run(() => _storage.GetDisks().Select(d => _coreAvailable ? _core.WithEbrOffsets(d) : d).ToList());
            Disks.Clear();
            foreach (var d in disks) Disks.Add(d);
            SelectedDisk = Disks.FirstOrDefault(d => d.Number == keep) ?? Disks.FirstOrDefault();
            Revalidate(); // disk thật đã đổi → kiểm tra lại hàng đợi, dựng lại preview
            Status = $"{Disks.Count} disk";
        }
        catch (Exception ex)
        {
            AddLog($"✗ Đọc danh sách disk: {ex.Message}");
        }
    }

    [RelayCommand(CanExecute = nameof(HasPartition))]
    private async Task ResizeMoveAsync()
    {
        var seg = SelectedSegment!;
        var p = seg.Partition!;
        var (lo, hi) = seg.Layout.FreeAround(p);
        ulong minBytes = p.UsedBytes ?? Bytes.MiB;
        FatLimits? fat = null;

        if (ResizePartitionOperation.IsFat(p.FileSystem))
        {
            // FAT32/exFAT: giới hạn do Rust core tính (Windows không resize được FAT)
            if (!_coreAvailable || p.IsChanged || p.IsNew)
            {
                MessageBox.Show(p.IsChanged || p.IsNew
                        ? "Partition FAT này đã có thao tác khác trong hàng đợi — áp dụng trước rồi mới đổi kích thước."
                        : "Thiếu pforge_core.dll — không đổi kích thước FAT32/exFAT được.",
                    "Resize", MessageBoxButton.OK, MessageBoxImage.Information);
                return;
            }
            try
            {
                string dev = seg.Disk.DevicePath;
                fat = await Task.Run(() => _core.GetFatLimits(dev, p.Offset));
                minBytes = Math.Max(minBytes, fat.Min);
                hi = Math.Min(hi, p.Offset + fat.Max);
                AddLog($"{p.FileSystem} {p.Display}: thu nhỏ được tới {Bytes.Format(fat.Min)} " +
                       $"(không dời file: {Bytes.Format(fat.MinInPlace)})");
            }
            catch (Exception ex)
            {
                ShowError("Resize FAT", ex);
                return;
            }
        }
        // NTFS chưa bị đụng tới: hỏi Windows giới hạn thu nhỏ thật (phụ thuộc vị trí file trên NTFS)
        else if (!p.IsChanged && p.PartitionNumber is { } number)
        {
            // Volume lớn có thể mất hơn nửa phút → phải cho thấy app đang chờ
            IsBusy = IsWaiting = true;
            Status = $"Đang hỏi Windows {p.Display} thu nhỏ được tới đâu. Ổ lớn có thể mất khoảng một phút…";
            try
            {
                var (min, _) = await Task.Run(() => _storage.GetSupportedSize(p.DiskNumber, number));
                minBytes = Math.Max(minBytes, min);
            }
            catch (Exception ex)
            {
                AddLog($"GetSupportedSize: {ex.Message}");
            }
            finally
            {
                IsBusy = IsWaiting = false;
                Status = "Sẵn sàng";
            }
        }

        string? blocked =
            !_coreAvailable ? "Thiếu pforge_core.dll."
            : seg.Disk.IsReadOnly ? "Disk read-only."
            : p.IsSystem ? MovePartitionOperation.SystemReason(p)
            : null;
        string? note = p.IsBoot
            ? "Đây là ổ Windows: di chuyển (kể cả mở rộng sang trái) sẽ chạy ở chế độ PreOS — máy khởi động lại vào WinPE."
            : null;

        if (ResizeMoveDialog.Ask(p.Display, lo, hi, p.Offset, p.Size, minBytes, blocked is null, blocked, note, fat) is not { } r)
            return;

        bool moving = r.Offset != p.Offset;
        bool resizing = r.Size != p.Size;
        var steps = new List<PendingOperation>();

        // Nhỏ đi: thu nhỏ trước (giữ điểm đầu) rồi di chuyển.
        // Lớn lên: di chuyển trước (giữ kích thước) rồi mở rộng sang phần trống vừa có.
        if (resizing && r.Size < p.Size)
        {
            steps.Add(new ResizePartitionOperation(p.DiskNumber, p.Offset, p.Display, r.Size, fat));
            if (moving) steps.Add(new MovePartitionOperation(seg.Disk, p.Offset, p.Display, r.Offset, p.IsBoot));
        }
        else
        {
            if (moving) steps.Add(new MovePartitionOperation(seg.Disk, p.Offset, p.Display, r.Offset, p.IsBoot));
            if (resizing) steps.Add(new ResizePartitionOperation(p.DiskNumber, r.Offset, p.Display, r.Size, fat));
        }
        Enqueue(steps);
    }

    [RelayCommand(CanExecute = nameof(HasUnallocated))]
    private void Create()
    {
        var seg = SelectedSegment!;
        ulong start = (seg.Offset + Bytes.MiB - 1) / Bytes.MiB * Bytes.MiB;
        ulong maxMiB = (seg.Offset + seg.Size - start) / Bytes.MiB;
        if (maxMiB == 0) return;
        if (InputDialog.AskMiB("Tạo partition", "Kích thước:", maxMiB, 1, maxMiB) is not { } mib) return;
        string? label = InputDialog.AskText("Tạo partition", "Nhãn volume:", "Dữ liệu");
        if (label is null) return;
        Enqueue(new CreatePartitionOperation(seg.Disk.Number, start, mib * Bytes.MiB, "NTFS", label));
    }

    [RelayCommand(CanExecute = nameof(HasPartition))]
    private void Format()
    {
        var p = SelectedSegment!.Partition!;
        string? fs = InputDialog.AskText("Format", "File system (NTFS / exFAT / FAT32 / ReFS):", "NTFS");
        if (string.IsNullOrEmpty(fs)) return;
        string? label = InputDialog.AskText("Format", "Nhãn volume:", p.Label ?? "");
        if (label is null) return;
        string normalized = fs.ToUpperInvariant() == "EXFAT" ? "exFAT" : fs.ToUpperInvariant();
        Enqueue(new FormatPartitionOperation(p.DiskNumber, p.Offset, p.Display, normalized, label));
    }

    [RelayCommand(CanExecute = nameof(HasPartition))]
    private void Delete()
    {
        var p = SelectedSegment!.Partition!;
        Enqueue(new DeletePartitionOperation(p.DiskNumber, p.Offset, p.Display));
    }

    [RelayCommand(CanExecute = nameof(HasPartition))]
    private void Copy()
    {
        if (!_coreAvailable)
        {
            ShowError("Sao chép", new InvalidOperationException("Thiếu pforge_core.dll"));
            return;
        }
        var seg = SelectedSegment!;
        var p = seg.Partition!;
        if (p.IsNew)
        {
            MessageBox.Show("Partition này chưa được tạo (đang trong hàng đợi) nên chưa có dữ liệu để sao chép.", "Sao chép");
            return;
        }

        // Vùng trống trên mọi disk (theo bố cục ảo) đủ chứa partition, cùng kích thước sector
        var targets = new List<CopyTarget>();
        foreach (var disk in Disks)
        {
            if (disk.IsReadOnly || disk.IsOffline || disk.DiskId is null) continue;
            if (disk.LogicalSectorSize != seg.Disk.LogicalSectorSize) continue;
            VirtualDisk layout;
            try
            {
                layout = Project(disk);
            }
            catch (InvalidOperationException)
            {
                continue;
            }
            if (disk.Style == DiskPartitionStyle.Mbr && layout.Partitions.Count >= 4) continue;
            foreach (var free in DiskSegment.Build(layout).Where(x => x.IsUnallocated && !layout.IsInsideExtended(x.Offset, x.Size)))
            {
                ulong start = (free.Offset + Bytes.MiB - 1) / Bytes.MiB * Bytes.MiB;
                ulong end = free.Offset + free.Size;
                if (end > start && end - start >= p.Size)
                    targets.Add(new CopyTarget(disk, start, end - start));
            }
        }
        if (targets.Count == 0)
        {
            MessageBox.Show($"Không có vùng trống nào ≥ {Bytes.Format(p.Size)} trên các disk (cùng kích thước sector).",
                "Sao chép", MessageBoxButton.OK, MessageBoxImage.Information);
            return;
        }

        string header = $"Sao chép {p.Display} ({Bytes.Format(p.Size)}, Disk {seg.Disk.Number}) tới:" +
                        (p.IsBoot ? "\nỔ Windows đang chạy → sẽ sao chép ở chế độ PreOS để dữ liệu nhất quán." : "");
        if (CopyTargetDialog.Ask(header, targets) is not { } choice) return;
        Enqueue(new CopyPartitionOperation(seg.Disk, p, choice.Target.Disk, choice.Target.Offset, choice.KeepGuid));
    }

    private bool CanClone() => !IsBusy && _coreAvailable && SelectedDisk is { Partitions.Count: > 0 };

    [RelayCommand(CanExecute = nameof(CanClone))]
    private async Task CloneDiskAsync()
    {
        var source = SelectedDisk!;
        if (source.DiskId is null) return;
        if (Queue.Any(o => o.DiskNumber == source.Number))
        {
            MessageBox.Show("Disk nguồn còn thao tác trong hàng đợi. Áp dụng hoặc bỏ chúng trước khi clone.", "Clone disk");
            return;
        }
        var targets = Disks.Where(d => d.Number != source.Number && !d.IsBoot && !d.IsSystem && !d.IsReadOnly
                                       && !d.IsOffline && d.LogicalSectorSize == source.LogicalSectorSize).ToList();
        if (targets.Count == 0)
        {
            MessageBox.Show("Không có disk đích phù hợp (khác disk nguồn, không chạy Windows, cùng kích thước sector).", "Clone disk");
            return;
        }

        var parts = VirtualDisk.From(source).Partitions;
        // Giới hạn thu nhỏ thật của Windows cho từng partition (dùng khi clone sang disk nhỏ hơn)
        var minSizes = new Dictionary<ulong, ulong>();
        IsBusy = IsWaiting = true;
        Status = "Đang hỏi Windows từng partition thu nhỏ được tới đâu…";
        try
        {
            foreach (var p in parts.Where(p => p.PartitionNumber is not null && p.FileSystem is not null && !p.IsSystem))
            {
                try
                {
                    ulong min;
                    if (ResizePartitionOperation.IsFat(p.FileSystem))
                    {
                        string dev = source.DevicePath;
                        min = (await Task.Run(() => _core.GetFatLimits(dev, p.Offset))).Min;
                    }
                    else
                    {
                        (min, _) = await Task.Run(() => _storage.GetSupportedSize(source.Number, p.PartitionNumber!.Value));
                    }
                    minSizes[p.Offset] = Math.Max(min, p.UsedBytes ?? 0);
                }
                catch (Exception ex)
                {
                    AddLog($"GetSupportedSize {p.Display}: {ex.Message}");
                }
            }
        }
        finally
        {
            IsBusy = IsWaiting = false;
            Status = "Sẵn sàng";
        }
        if (CloneDiskDialog.Ask(source, parts, targets, minSizes) is not { } choice) return;
        var target = choice.Target;

        if (target.DiskId is null)
        {
            string style = source.Style.ToString().ToUpperInvariant();
            if (MessageBox.Show($"Disk {target.Number} chưa khởi tạo (RAW). Khởi tạo {style} ngay bây giờ?\n" +
                                "Disk trống nên không mất dữ liệu; bảng này sẽ được thay khi clone.",
                    "Clone disk", MessageBoxButton.YesNo, MessageBoxImage.Question) != MessageBoxResult.Yes)
                return;
            try
            {
                await Task.Run(() => _storage.InitializeDisk(target.Number, source.Style));
                AddLog($"Khởi tạo Disk {target.Number} ({style})");
            }
            catch (Exception ex)
            {
                ShowError("Khởi tạo disk", ex);
                return;
            }
            uint n = target.Number;
            await RefreshAsync();
            if (Disks.FirstOrDefault(d => d.Number == n) is not { DiskId: not null } refreshed)
            {
                MessageBox.Show("Khởi tạo xong nhưng chưa đọc được ID disk. Bấm Làm mới rồi thử lại.", "Clone disk");
                return;
            }
            target = refreshed;
        }

        string newId = choice.KeepIds
            ? source.DiskId
            : source.Style == DiskPartitionStyle.Gpt
                ? Guid.NewGuid().ToString("D").ToUpperInvariant()
                : ((uint)Random.Shared.Next(1, int.MaxValue) << 1 | 1).ToString("X8");

        var steps = new List<PendingOperation>();
        if (choice.Plan.Extend is { } shrink && choice.Plan.ShrinkTo > 0)
            steps.Add(new ResizePartitionOperation(source.Number, shrink.Offset, shrink.Display, choice.Plan.ShrinkTo));
        steps.Add(new CloneDiskOperation(source, choice.Plan, target, newId, choice.KeepIds));
        if (!choice.KeepIds && choice.Plan.Extend is { } extend && choice.Plan.ExtendToSize > 0)
            steps.Add(new ResizePartitionOperation(target.Number, extend.Offset, extend.Display, choice.Plan.ExtendToSize)
            {
                PlanDiskIdOverride = newId,
            });
        Enqueue(steps);
    }

    private bool CanConvert() => !IsBusy && _coreAvailable
        && SelectedDisk is { DiskId: not null, Style: DiskPartitionStyle.Mbr or DiskPartitionStyle.Gpt };

    [RelayCommand(CanExecute = nameof(CanConvert))]
    private void ConvertDisk()
    {
        var disk = SelectedDisk!;
        var to = disk.Style == DiskPartitionStyle.Mbr ? DiskPartitionStyle.Gpt : DiskPartitionStyle.Mbr;
        if (disk.IsBoot || disk.IsSystem)
        {
            MessageBox.Show(
                "Đây là disk Windows. Đổi MBR → GPT cho disk khởi động cần đổi cả BIOS → UEFI; " +
                "dùng công cụ mbr2gpt của Microsoft:\n\n  mbr2gpt /validate /allowFullOS\n  mbr2gpt /convert /allowFullOS\n\n" +
                "rồi bật UEFI trong firmware.", "Đổi kiểu bảng", MessageBoxButton.OK, MessageBoxImage.Information);
            return;
        }
        string note = to == DiskPartitionStyle.Mbr
            ? "GPT → MBR: tối đa 4 partition, không vượt 2 TiB; partition MSR (không chứa dữ liệu) bị bỏ."
            : "MBR → GPT: cần ~17 KiB trống ở đầu và cuối disk (partition căn 1 MiB luôn đủ ở đầu).";
        if (MessageBox.Show(
                $"Đổi Disk {disk.Number} từ {disk.Style.ToString().ToUpperInvariant()} sang {to.ToString().ToUpperInvariant()}, giữ nguyên dữ liệu?\n\n" +
                $"{note}\nKý tự ổ sẽ được gán lại như cũ. Nên backup trước.",
                "Đổi kiểu bảng", MessageBoxButton.YesNo, MessageBoxImage.Question) != MessageBoxResult.Yes)
            return;

        string newId = to == DiskPartitionStyle.Gpt
            ? Guid.NewGuid().ToString("D").ToUpperInvariant()
            : ((uint)Random.Shared.Next(1, int.MaxValue) << 1 | 1).ToString("X8");
        Enqueue(new ConvertDiskOperation(disk, to, newId));
    }

    // ---------- thuộc tính partition ----------

    private VirtualPartition SelectedPartition => SelectedSegment!.Partition!;

    [RelayCommand(CanExecute = nameof(HasPartition))]
    private void SetLabel()
    {
        var p = SelectedPartition;
        if (InputDialog.AskText("Đổi nhãn", $"Nhãn mới cho {p.Display}:", p.Label ?? "") is not { } label) return;
        Enqueue(new SetLabelOperation(p.DiskNumber, p.Offset, p.Display, label));
    }

    [RelayCommand(CanExecute = nameof(HasPartition))]
    private void ChangeLetter()
    {
        var p = SelectedPartition;
        var used = _storage.UsedLetters();
        char suggestion = Enumerable.Range('D', 23).Select(i => (char)i).FirstOrDefault(c => !used.Contains(c), 'Z');
        string? text = InputDialog.AskText("Đổi ký tự ổ", $"Ký tự mới cho {p.Display} (D–Z). Để trống để gỡ ký tự ổ:",
            p.DriveLetter is null ? suggestion.ToString() : "", "Ký tự đang dùng: " + string.Join(" ", used.Order()));
        if (text is null) return;
        char? letter = text.Length == 0 ? null : char.ToUpperInvariant(text[0]);
        if (letter is { } l && (l < 'D' || l > 'Z' || used.Contains(l)))
        {
            MessageBox.Show($"Ký tự {l}: không hợp lệ hoặc đang được dùng.", "Đổi ký tự ổ");
            return;
        }
        if (letter is null && p.DriveLetter is null) return;
        Enqueue(new ChangeLetterOperation(p.DiskNumber, p.Offset, p.Display, p.DriveLetter, letter));
    }

    [RelayCommand(CanExecute = nameof(HasPartition))]
    private void ToggleActive()
    {
        var p = SelectedPartition;
        var disk = SelectedSegment!.Disk;
        if (!p.IsActive && disk.IsBoot && !PreOsService.IsUefi()
            && MessageBox.Show("Máy khởi động BIOS từ disk này: đổi partition Active có thể làm máy không khởi động được. Tiếp tục?",
                "Đặt Active", MessageBoxButton.YesNo, MessageBoxImage.Warning) != MessageBoxResult.Yes)
            return;
        Enqueue(new SetActiveOperation(p.DiskNumber, p.Offset, p.Display, !p.IsActive));
    }

    [RelayCommand(CanExecute = nameof(HasPartition))]
    private void ToggleHidden()
    {
        var p = SelectedPartition;
        Enqueue(new SetHiddenOperation(p.DiskNumber, p.Offset, p.Display, !p.IsHidden));
    }

    [RelayCommand(CanExecute = nameof(HasPartition))]
    private void ToggleLogical()
    {
        if (!_coreAvailable) return;
        var p = SelectedPartition;
        Enqueue(new ToggleLogicalOperation(SelectedSegment!.Disk, p.Offset, p.Display, !p.IsLogical));
    }

    [RelayCommand(CanExecute = nameof(HasPartition))]
    private void Merge()
    {
        var seg = SelectedSegment!;
        var a = seg.Partition!;
        var next = seg.Layout.Ordered.FirstOrDefault(x => x.Offset > a.Offset);
        if (next is null)
        {
            MessageBox.Show("Không có partition nào phía sau để gộp vào partition này.", "Gộp partition");
            return;
        }
        string defaultFolder = "Gop_" + (next.DriveLetter is { } l ? $"{l}" : $"P{next.PartitionNumber}");
        if (InputDialog.AskText("Gộp partition",
                $"Gộp {next.Display} ({Bytes.Format(next.UsedBytes ?? next.Size)} dữ liệu) vào {a.Display}.\n" +
                $"File của {next.Display} sẽ được chép vào thư mục sau trong {a.Display}, rồi {next.Display} bị XÓA và {a.Display} được mở rộng.\n\nTên thư mục:",
                defaultFolder) is not { Length: > 0 } folder)
            return;
        if (folder.IndexOfAny(Path.GetInvalidFileNameChars()) >= 0)
        {
            MessageBox.Show("Tên thư mục có ký tự không hợp lệ.", "Gộp partition");
            return;
        }
        Enqueue(new MergePartitionOperation(seg.Disk.Number, a, next, folder));
    }

    // ---------- xóa sạch ----------

    private static string? AskWipeMode(string what)
    {
        string? mode = InputDialog.AskText("Xóa sạch", $"Chế độ ghi đè cho {what}:", "zero",
            "zero = 1 lượt ghi 0 (nhanh) · random = 1 lượt ngẫu nhiên · 3pass = 0x00, 0xFF, ngẫu nhiên.\n" +
            "SSD: ghi đè không bảo đảm xóa hết ô nhớ — dùng Secure Erase của hãng nếu cần.");
        mode = mode?.Trim().ToLowerInvariant();
        if (mode is null) return null;
        if (mode is not ("zero" or "random" or "3pass"))
        {
            MessageBox.Show("Chế độ phải là zero, random hoặc 3pass.", "Xóa sạch");
            return null;
        }
        return InputDialog.AskText("Xác nhận", $"Dữ liệu trên {what} sẽ mất VĨNH VIỄN.\nGõ XOA để xác nhận:", "")
            is "XOA" or "XÓA" ? mode : null;
    }

    [RelayCommand(CanExecute = nameof(HasPartition))]
    private void WipePartition()
    {
        if (!_coreAvailable) return;
        var seg = SelectedSegment!;
        var p = seg.Partition!;
        if (AskWipeMode(p.Display) is not { } mode) return;
        Enqueue(new WipeOperation(seg.Disk, p.Offset, p.Size, p.Display, mode));
    }

    private bool CanWipeDisk() => !IsBusy && _coreAvailable && SelectedDisk is { IsBoot: false, IsSystem: false };

    [RelayCommand(CanExecute = nameof(CanWipeDisk))]
    private void WipeDisk()
    {
        var disk = SelectedDisk!;
        if (AskWipeMode($"toàn bộ Disk {disk.Number} ({disk.FriendlyName}, {Bytes.Format(disk.Size)})") is not { } mode) return;
        Enqueue(new WipeOperation(disk, null, disk.Size, $"Disk {disk.Number}", mode));
    }

    // ---------- công cụ (chạy ngay, không qua hàng đợi) ----------

    private CancellationTokenSource? _toolCts;

    [ObservableProperty]
    private bool _isToolRunning;

    private bool CanRunTool() => !IsBusy && SelectedDisk is not null;

    [RelayCommand]
    private void CancelTool() => _toolCts?.Cancel();

    [RelayCommand(CanExecute = nameof(CanRunTool))]
    private async Task ScanSurfaceAsync()
    {
        if (!_coreAvailable) return;
        var disk = SelectedDisk!;
        var seg = SelectedSegment;
        (ulong offset, ulong length, string what) = seg is null
            ? (0UL, 0UL, $"toàn bộ Disk {disk.Number}")
            : (seg.Offset, seg.Size, seg.Partition?.Display ?? $"vùng trống @{seg.Offset / Bytes.MiB:N0} MiB");
        if (MessageBox.Show($"Quét bề mặt {what} (chỉ đọc, không thay đổi dữ liệu)?\nDisk lớn có thể mất hàng giờ; có thể dừng bất kỳ lúc nào.",
                "Kiểm tra bề mặt", MessageBoxButton.YesNo, MessageBoxImage.Question) != MessageBoxResult.Yes)
            return;

        using var cts = new CancellationTokenSource();
        _toolCts = cts;
        IsBusy = IsToolRunning = true;
        Status = $"Đang quét {what}…";
        try
        {
            var progress = new Progress<double>(v => Progress = v * 100);
            var report = await Task.Run(() => _core.Scan(disk.DevicePath, offset, length, progress, cts.Token));
            string head = $"{what}: đã quét {Bytes.Format(report.Scanned)}/{Bytes.Format(report.Length)}" +
                          (report.Cancelled ? " (đã dừng)" : "");
            if (report.BadSectors.Count == 0)
            {
                AddLog($"✓ {head} — không có sector lỗi");
                MessageBox.Show($"{head}\n\nKhông phát hiện sector đọc lỗi.", "Kiểm tra bề mặt",
                    MessageBoxButton.OK, MessageBoxImage.Information);
            }
            else
            {
                uint ss = Math.Max(disk.LogicalSectorSize, 512u);
                var list = report.BadSectors.Take(20).Select(b => $"LBA {b / ss:N0} (@{b / Bytes.MiB:N0} MiB)");
                AddLog($"✗ {head} — {report.BadSectors.Count}{(report.Truncated ? "+" : "")} sector lỗi");
                foreach (var b in report.BadSectors.Take(200)) AddLog($"   sector lỗi: LBA {b / ss}");
                MessageBox.Show(
                    $"{head}\n\nPhát hiện {report.BadSectors.Count}{(report.Truncated ? "+" : "")} sector đọc lỗi:\n" +
                    string.Join("\n", list) + (report.BadSectors.Count > 20 ? "\n…" : "") +
                    "\n\nDisk đang hỏng: sao lưu dữ liệu ngay và kiểm tra SMART.",
                    "Kiểm tra bề mặt", MessageBoxButton.OK, MessageBoxImage.Warning);
            }
        }
        catch (Exception ex)
        {
            AddLog($"✗ Quét bề mặt: {ex.Message}");
            ShowError("Kiểm tra bề mặt", ex);
        }
        finally
        {
            _toolCts = null;
            IsBusy = IsToolRunning = false;
            Progress = 0;
            Status = "Sẵn sàng";
        }
    }

    private bool CanChkdsk() => !IsBusy && SelectedSegment?.Partition is { DriveLetter: not null, IsChanged: false };

    [RelayCommand(CanExecute = nameof(CanChkdsk))]
    private async Task ChkdskAsync()
    {
        var p = SelectedPartition;
        char letter = p.DriveLetter!.Value;
        var answer = MessageBox.Show(
            $"Kiểm tra file system {letter}: ({p.FileSystem})\n\n" +
            "Yes = chỉ kiểm tra (không sửa, không khóa ổ)\n" +
            "No = kiểm tra và SỬA lỗi (/f — ổ bị khóa; ổ Windows sẽ được lên lịch ở lần khởi động sau)",
            "Kiểm tra file system", MessageBoxButton.YesNoCancel, MessageBoxImage.Question);
        if (answer == MessageBoxResult.Cancel) return;
        bool fix = answer == MessageBoxResult.No;
        string args = fix ? $"{letter}: /f /x" : p.FileSystem is "NTFS" ? $"{letter}: /scan" : $"{letter}:";

        IsBusy = IsToolRunning = true;
        Status = $"chkdsk {args}…";
        AddLog($"▶ chkdsk {args}");
        try
        {
            int code = await Task.Run(() => RunChkdsk(args, line => Application.Current.Dispatcher.Invoke(() => AddLog("  " + line))));
            AddLog(code == 0 ? "✓ chkdsk: không có lỗi" : $"chkdsk kết thúc với mã {code} (xem nhật ký)");
            MessageBox.Show(code switch
            {
                0 => "Không phát hiện lỗi.",
                1 => "Đã tìm thấy và sửa lỗi.",
                2 => "Đã dọn dẹp (không lỗi) hoặc cần chạy /f.",
                _ => $"chkdsk kết thúc với mã {code}: có lỗi chưa sửa được hoặc ổ chưa được kiểm tra. Xem nhật ký.",
            }, $"chkdsk {letter}:", MessageBoxButton.OK, code <= 2 ? MessageBoxImage.Information : MessageBoxImage.Warning);
        }
        catch (Exception ex)
        {
            ShowError("chkdsk", ex);
        }
        finally
        {
            IsBusy = IsToolRunning = false;
            Status = "Sẵn sàng";
        }
    }

    /// <summary>Chạy chkdsk, đọc output theo code page OEM của console; tự trả lời "Y" khi được hỏi lên lịch/dismount.</summary>
    private static int RunChkdsk(string args, Action<string> onLine)
    {
        System.Text.Encoding.RegisterProvider(System.Text.CodePagesEncodingProvider.Instance);
        var oem = System.Text.Encoding.GetEncoding(System.Globalization.CultureInfo.CurrentCulture.TextInfo.OEMCodePage);
        var psi = new System.Diagnostics.ProcessStartInfo("chkdsk.exe", args)
        {
            UseShellExecute = false,
            CreateNoWindow = true,
            RedirectStandardOutput = true,
            RedirectStandardError = true,
            RedirectStandardInput = true,
            StandardOutputEncoding = oem,
            StandardErrorEncoding = oem,
        };
        using var proc = System.Diagnostics.Process.Start(psi) ?? throw new InvalidOperationException("Không chạy được chkdsk.exe");
        proc.OutputDataReceived += (_, e) => { if (!string.IsNullOrWhiteSpace(e.Data)) onLine(e.Data.Trim()); };
        proc.ErrorDataReceived += (_, e) => { if (!string.IsNullOrWhiteSpace(e.Data)) onLine(e.Data.Trim()); };
        proc.BeginOutputReadLine();
        proc.BeginErrorReadLine();
        proc.StandardInput.WriteLine("Y");
        proc.StandardInput.WriteLine("Y");
        proc.StandardInput.Close();
        proc.WaitForExit();
        return proc.ExitCode;
    }

    [RelayCommand]
    private void RemoveOperation(PendingOperation? op)
    {
        if (op is null || IsBusy) return;
        Queue.Remove(op);
        Revalidate();
    }

    [RelayCommand(CanExecute = nameof(CanEditQueue))]
    private void UndoLast()
    {
        Queue.RemoveAt(Queue.Count - 1);
        RebuildMap();
    }

    [RelayCommand(CanExecute = nameof(CanEditQueue))]
    private void ClearQueue()
    {
        Queue.Clear();
        RebuildMap();
    }

    [RelayCommand(CanExecute = nameof(CanApply))]
    private async Task ApplyAsync()
    {
        if (Queue.Any(o => o.RequiresPreOS))
        {
            await ApplyPreOsAsync();
            return;
        }

        string list = string.Join("\n", Queue.Select((o, i) => $"{i + 1}. {o.Title}"));
        string warn = Queue.Any(o => o.IsRawWrite)
            ? "\n\n⚠ Có thao tác ghi sector trực tiếp. KHÔNG tắt máy/rút disk khi đang chạy. Nên backup trước."
            : "";
        if (MessageBox.Show($"Thực hiện {Queue.Count} thao tác?\n\n{list}{warn}", "Áp dụng",
                MessageBoxButton.YesNo, MessageBoxImage.Warning) != MessageBoxResult.Yes)
            return;

        bool cloneKeepIds = Queue.OfType<CloneDiskOperation>().Any(c => c.KeepIds);
        bool allDone = false;
        IsBusy = true;
        try
        {
            foreach (var op in Queue.ToList())
            {
                Status = op.Title;
                Progress = 0;
                AddLog($"▶ {op.Title}");
                await op.RunAsync(_ctx, new Progress<double>(v => Progress = v * 100), CancellationToken.None);
                Queue.Remove(op);
                AddLog($"✓ {op.Title}");
            }
            Status = "Hoàn tất";
            allDone = true;
        }
        catch (Exception ex)
        {
            AddLog($"✗ {ex.Message}");
            Status = "Dừng do lỗi — các thao tác còn lại vẫn trong hàng đợi";
            ShowError("Áp dụng", ex);
        }
        finally
        {
            IsBusy = false;
            Progress = 0;
        }
        await RefreshAsync();
        if (allDone && cloneKeepIds)
            MessageBox.Show(
                "Clone giữ ID xong. Hai disk đang trùng ID nên Windows đã đưa một disk về Offline.\n\n" +
                "Tắt máy, tháo disk cũ (hoặc disk không dùng nữa) rồi mới bật lại.",
                "Clone disk", MessageBoxButton.OK, MessageBoxImage.Information);
    }

    // ---------- chế độ PreOS (WinPE) ----------

    private async Task ApplyPreOsAsync()
    {
        if (!_preOs.IsWinPeBuilt)
        {
            MessageBox.Show(
                "Hàng đợi có thao tác trên ổ Windows, cần chạy ngoài Windows (WinPE) nhưng chưa có WinPE.\n\n" +
                "1. Cài Windows ADK và WinPE add-on (tải từ Microsoft, cùng phiên bản).\n" +
                "2. Bấm chuột phải vào scripts\\winpe\\build-winpe.cmd → Run as administrator.\n" +
                $"   → tạo {_preOs.BuiltPeDir}\\boot.wim và boot.sdi\n" +
                "3. Nên tạo thêm USB cứu hộ: build-winpe.cmd -UsbDrive E:",
                "Chưa có WinPE", MessageBoxButton.OK, MessageBoxImage.Information);
            return;
        }

        Revalidate(); // bảo đảm Affected của từng thao tác khớp hàng đợi hiện tại
        if (Queue.Count == 0) return;

        var unsupported = Queue.Where(o => !o.SupportsPreOS).ToList();
        if (unsupported.Count > 0)
        {
            MessageBox.Show(
                "Hàng đợi có thao tác cần chế độ PreOS, nhưng các thao tác sau chỉ chạy được trong Windows:\n\n" +
                string.Join("\n", unsupported.Select(o => "• " + o.Title)) +
                "\n\nBỏ chúng khỏi hàng đợi, áp dụng phần PreOS trước, rồi thêm lại.",
                "Chế độ PreOS", MessageBoxButton.OK, MessageBoxImage.Information);
            return;
        }

        var diskNumbers = Queue.Select(o => o.DiskNumber).ToHashSet();
        // Disk khởi động luôn được kiểm tra BitLocker: đổi mục BCD sẽ kích hoạt màn hình recovery key
        var disks = Disks.Where(d => diskNumbers.Contains(d.Number) || d.IsBoot).ToList();
        if (disks.FirstOrDefault(d => d.DiskId is null) is { } raw)
        {
            MessageBox.Show($"Disk {raw.Number} chưa có bảng phân vùng (RAW), không dùng được ở chế độ PreOS.", "PreOS");
            return;
        }

        IsBusy = true;
        try
        {
            var locked = await Task.Run(() => _storage.GetBitLockerVolumes());
            var lockedParts = disks.SelectMany(d => d.Partitions)
                .Where(p => p.DriveLetter is { } l && locked.Contains(char.ToUpperInvariant(l)))
                .Select(p => p.Letter).ToList();
            if (lockedParts.Count > 0)
            {
                MessageBox.Show(
                    $"Volume {string.Join(", ", lockedParts)} đang mã hóa BitLocker. WinPE không mở khóa được, " +
                    "và đổi mục khởi động sẽ kích hoạt màn hình nhập recovery key.\n\n" +
                    "Tắt BitLocker (giải mã xong) rồi thử lại.",
                    "BitLocker", MessageBoxButton.OK, MessageBoxImage.Warning);
                return;
            }

            var affected = Queue.Where(o => o.Affected is not null).Select(o => o.Affected!.Value).ToList();
            char? wim = _preOs.PickWimVolume(Disks, affected, _preOs.WimSize);
            if (wim is null)
            {
                MessageBox.Show(
                    $"Cần một volume khác (trống ≥ {Bytes.Format((ulong)_preOs.WimSize + 64 * Bytes.MiB)}) " +
                    "không bị các thao tác chạm tới để chứa WinPE — vd ổ D: hoặc ổ cứng ngoài.\n" +
                    "Không thể đặt WinPE trên ổ C: đang di chuyển: mất điện giữa chừng sẽ không boot lại được để resume.",
                    "PreOS", MessageBoxButton.OK, MessageBoxImage.Warning);
                return;
            }

            var steps = Queue.Select(o => o.ToPlanStep(
                o.PlanDiskIdOverride ?? Disks.First(d => d.Number == o.DiskNumber).DiskId!)).ToList();
            bool shutdown = Queue.OfType<CloneDiskOperation>().Any(c => c.KeepIds);
            string list = string.Join("\n", Queue.Select((o, i) => $"{i + 1}. {o.Title}"));
            var confirm = MessageBox.Show(
                $"Các thao tác sau sẽ chạy trong WinPE sau khi khởi động lại:\n\n{list}\n\n" +
                $"WinPE đặt tại {wim}:\\PartitionForge\\pe.\n\n" +
                "⚠ Backup dữ liệu quan trọng trước. Laptop phải cắm sạc.\n" +
                "⚠ Nếu mất điện, máy sẽ tự vào lại WinPE và chạy tiếp — KHÔNG chọn Windows ở menu khởi động.\n" +
                (shutdown ? "⚠ Có clone giữ ID: xong máy sẽ TẮT. Tháo disk cũ rồi mới bật lại.\n" : "") + "\n" +
                "Lên lịch chạy?",
                "Chế độ PreOS", MessageBoxButton.YesNo, MessageBoxImage.Warning);
            if (confirm != MessageBoxResult.Yes) return;

            Status = "Đang chuẩn bị WinPE…";
            await Task.Run(() => _preOs.Prepare(steps, wim.Value, shutdown));
            foreach (var op in Queue) AddLog($"⏲ PreOS: {op.Title}");
            Queue.Clear();
            RebuildMap();
            SetArmed(true);

            if (MessageBox.Show("Đã lên lịch. Khởi động lại ngay?", "Chế độ PreOS",
                    MessageBoxButton.YesNo, MessageBoxImage.Question) == MessageBoxResult.Yes)
                PreOsService.Reboot();
        }
        catch (Exception ex)
        {
            AddLog($"✗ PreOS: {ex.Message}");
            ShowError("Chế độ PreOS", ex);
        }
        finally
        {
            IsBusy = false;
            Status = IsPreOsArmed ? "Chờ khởi động lại để chạy PreOS" : "Sẵn sàng";
        }
    }

    private async Task CheckPreOsAsync()
    {
        PreOsPlan? plan;
        PreOsResult? result;
        try
        {
            plan = _preOs.ReadPlan();
            result = _preOs.ReadResult();
        }
        catch (Exception ex)
        {
            AddLog($"✗ Đọc plan PreOS: {ex.Message}");
            return;
        }
        if (plan is null) return;

        if (result is null)
        {
            SetArmed(true);
            return;
        }

        string log = Path.Combine(_preOs.PreOsDir, "run.log");
        if (result.Ok)
        {
            MessageBox.Show($"Chế độ PreOS đã hoàn tất {result.Completed}/{result.Total} thao tác.", "PreOS",
                MessageBoxButton.OK, MessageBoxImage.Information);
            AddLog($"✓ PreOS hoàn tất ({result.Completed}/{result.Total})");
            await Task.Run(() => _preOs.Cleanup(plan));
        }
        else
        {
            AddLog($"✗ PreOS dừng ở bước {result.Completed + 1}/{result.Total}: {result.Message}");
            var retry = MessageBox.Show(
                $"Chế độ PreOS dừng ở bước {result.Completed + 1}/{result.Total}:\n{result.Message}\n\n" +
                $"Log: {log}\n\n" +
                "Yes = khởi động lại vào WinPE để chạy tiếp từ bước lỗi.\n" +
                "No = hủy các bước còn lại (các bước đã xong được giữ nguyên).",
                "PreOS", MessageBoxButton.YesNo, MessageBoxImage.Warning);
            try
            {
                if (retry == MessageBoxResult.Yes)
                {
                    await Task.Run(() => _preOs.Rearm(plan));
                    SetArmed(true);
                    PreOsService.Reboot();
                    return;
                }
                await Task.Run(() => _preOs.Cancel(plan));
            }
            catch (Exception ex)
            {
                ShowError("PreOS", ex);
            }
        }
        SetArmed(false);
        await RefreshAsync();
    }

    [RelayCommand(CanExecute = nameof(IsPreOsArmed))]
    private async Task CancelPreOsAsync()
    {
        if (_preOs.ReadPlan() is not { } plan)
        {
            SetArmed(false);
            return;
        }
        if (MessageBox.Show("Hủy các thao tác đã lên lịch cho chế độ PreOS?", "PreOS",
                MessageBoxButton.YesNo, MessageBoxImage.Question) != MessageBoxResult.Yes)
            return;
        try
        {
            await Task.Run(() => _preOs.Cancel(plan));
            AddLog("Đã hủy plan PreOS");
            SetArmed(false);
        }
        catch (Exception ex)
        {
            ShowError("Hủy PreOS", ex);
        }
    }

    [RelayCommand(CanExecute = nameof(IsPreOsArmed))]
    private void RebootNow() => PreOsService.Reboot();

    private void SetArmed(bool armed)
    {
        IsPreOsArmed = armed;
        PreOsBanner = armed
            ? "Đã lên lịch thao tác ở chế độ PreOS: khởi động lại để thực hiện (máy vào WinPE, xong sẽ tự về Windows)."
            : "";
    }

    // ---------- journal dở dang ----------

    private async Task CheckPendingJournalsAsync()
    {
        foreach (string file in Journals.FindAll(_ctx))
        {
            JournalInfo? j;
            try
            {
                j = await Task.Run(() => _core.ReadJournal(file));
            }
            catch (Exception ex)
            {
                AddLog($"✗ Journal {Path.GetFileName(file)} hỏng: {ex.Message}");
                continue;
            }
            if (j is null) continue;

            var answer = MessageBox.Show(
                $"Có thao tác dở dang trên {j.DevicePath}: {j.Describe}.\n\n" +
                "Cần chạy tiếp để dữ liệu nhất quán. Chạy tiếp ngay?",
                "Thao tác dở dang", MessageBoxButton.YesNo, MessageBoxImage.Warning);
            if (answer != MessageBoxResult.Yes)
            {
                AddLog($"Bỏ qua resume {Path.GetFileName(file)} — partition đó có thể đang offline.");
                continue;
            }

            IsBusy = true;
            try
            {
                Status = $"Resume {j.DevicePath}";
                var progress = new Progress<double>(v => Progress = v * 100);
                await Task.Run(() =>
                {
                    uint? disk = TryParseDiskNumber(j.DevicePath);
                    // Máy đã khởi động lại thì Windows có thể đã đưa partition online: phải gỡ ra trước khi ghi sector
                    if (disk is { } d)
                        foreach (var p in _storage.GetPartitions(d).Where(p => j.PossibleOffsets.Contains(p.Offset) && !p.IsOffline))
                            DetachedPaths.Take(_ctx, d, p);
                    _core.Resume(file, progress);
                    if (disk is { } n) MovePartitionOperation.BringOnline(_ctx, n, j.FinalOffset);
                });
                AddLog($"✓ Resume xong {j.DevicePath}");
            }
            catch (Exception ex)
            {
                AddLog($"✗ Resume: {ex.Message}");
                ShowError("Resume", ex);
            }
            finally
            {
                IsBusy = false;
                Progress = 0;
            }
        }
        try
        {
            await Task.Run(() => Journals.RestorePending(_ctx));
        }
        catch (Exception ex)
        {
            AddLog($"✗ Trả lại ký tự ổ: {ex.Message}");
        }
        await RefreshAsync();
    }

    private static uint? TryParseDiskNumber(string devicePath)
    {
        const string prefix = @"\\.\PhysicalDrive";
        return devicePath.StartsWith(prefix, StringComparison.OrdinalIgnoreCase)
               && uint.TryParse(devicePath.AsSpan(prefix.Length), out uint n)
            ? n
            : null;
    }

    // ---------- tiện ích ----------

    private void Enqueue(PendingOperation op) => Enqueue([op]);

    /// <summary>Thêm nhiều bước liên tiếp: hoặc tất cả hợp lệ trên bố cục ảo, hoặc không thêm bước nào.</summary>
    private void Enqueue(IReadOnlyList<PendingOperation> steps)
    {
        if (steps.Count == 0) return;
        if (Queue.Any(o => o.MustBeLast))
        {
            MessageBox.Show("Hàng đợi đã có thao tác clone giữ ID — thao tác đó phải đứng cuối. Áp dụng trước, hoặc bỏ nó.",
                "Hàng đợi", MessageBoxButton.OK, MessageBoxImage.Information);
            return;
        }
        foreach (var step in steps)
        {
            var clash = Queue.FirstOrDefault(o => o.DiskNumber == step.DiskNumber && (o.ExclusiveOnDisk || step.ExclusiveOnDisk));
            if (clash is not null)
            {
                MessageBox.Show($"Không thể thêm \"{step.Title}\": \"{clash.Title}\" phải là thao tác duy nhất trên Disk {step.DiskNumber}. " +
                                "Áp dụng trước rồi thêm tiếp.", "Hàng đợi", MessageBoxButton.OK, MessageBoxImage.Information);
                return;
            }
        }
        // Mỗi disk một bố cục ảo (vd thu nhỏ trên nguồn + clone sang đích)
        var layouts = new Dictionary<uint, VirtualDisk>();
        foreach (var op in steps)
        {
            try
            {
                if (!layouts.TryGetValue(op.DiskNumber, out var layout))
                {
                    var disk = Disks.FirstOrDefault(d => d.Number == op.DiskNumber)
                               ?? throw new InvalidOperationException($"Không còn Disk {op.DiskNumber}.");
                    layouts[op.DiskNumber] = layout = Project(disk);
                }
                op.Project(layout);
                layout.HasChanges = true;
            }
            catch (InvalidOperationException ex)
            {
                ShowError(op.Title, ex);
                return;
            }
        }
        foreach (var op in steps)
        {
            Queue.Add(op);
            AddLog($"+ {op.Title}");
        }
        RebuildMap();
    }

    private void AddLog(string message) => Log.Insert(0, $"[{DateTime.Now:HH:mm:ss}] {message}");

    private static void ShowError(string title, Exception ex) =>
        MessageBox.Show(ex.Message, title, MessageBoxButton.OK, MessageBoxImage.Error);

    public void Dispose() => _storage.Dispose();
}
