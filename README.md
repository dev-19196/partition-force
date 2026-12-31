# PartitionForge

Trình quản lý phân vùng cho Windows: UI **WPF (.NET 8)** + lõi **Rust** (`pforge_core.dll`).

```
PartitionForge/
├─ core/                     Rust: bảng MBR/GPT, move partition mức sector + journal, C ABI
│  └─ src/
│     ├─ device.rs           BlockDevice trait, FileDevice (image), AlignedBuf
│     ├─ win.rs              \\.\PhysicalDriveN (NO_BUFFERING + WRITE_THROUGH, IOCTL)
│     ├─ table.rs            đọc/sửa MBR + GPT (CRC, cả bản backup)
│     ├─ mover.rs            copy chunk có hướng, stage khi chồng lấn, journal atomic, resume
│     ├─ copier.rs           sao chép partition (cùng/khác disk, MBR↔GPT map type, GUID mới hoặc giữ)
│     ├─ cloner.rs           clone disk: copy theo ánh xạ offset, bảng mới ghi SAU CÙNG, giữ/đổi ID
│     ├─ converter.rs        đổi MBR ⇄ GPT tại chỗ, giữ dữ liệu (sector 0 là điểm chuyển)
│     ├─ ebr.rs              partition logical (chuỗi EBR), đổi Primary ⇄ Logical
│     ├─ surface.rs          quét bề mặt (bad sector, chỉ đọc), wipe zero / random / 3 lượt
│     ├─ fatresize.rs        resize FAT32 / exFAT (mở rộng tới sức chứa FAT, thu nhỏ khi đuôi trống)
│     ├─ lib.rs              FFI: pf_read_layout, pf_validate_move, pf_move_partition, pf_resume…
│     ├─ bin/pforge.rs       CLI cho WinPE: layout / validate / move / resume / journal / find
│     └─ tests.rs            test trên disk image (chạy được trên Linux/Windows); CLI test ở core/tests/
├─ ui/PartitionForge.App/    WPF
│  ├─ Services/StorageService.cs   WMI MSFT_Disk/Partition/Volume (create/delete/format/resize/offline)
│  ├─ Services/CoreService.cs      bọc P/Invoke Rust
│  ├─ Operations/                  hàng đợi thao tác (Validate → Apply)
│  ├─ Controls/ProportionalPanel   disk map tỉ lệ dung lượng
│  ├─ Themes/                      bảng màu sáng/tối + style control
│  └─ ViewModels/MainViewModel.cs
└─ scripts/
   ├─ run.ps1                build + mở app (gọi qua run.cmd ở thư mục gốc)
   ├─ new-test-vhd.ps1       tạo VHDX test có checksum
   └─ winpe/
      ├─ build-winpe.ps1     dựng boot.wim (ADK) + USB cứu hộ
      └─ run-plan.ps1        chạy trong WinPE: thực thi plan.json, resume khi mất điện
```

## Build

Yêu cầu: .NET SDK 8 trở lên kèm .NET 8 Desktop Runtime, Windows 10/11 x64. Rust chỉ cần khi build lõi `core/`.

```powershell
.\run.cmd               # build phần đã đổi rồi mở app (bấm đúp cũng được)
.\run.cmd -Test         # test lõi Rust trên disk image giả
.\run.cmd -BuildOnly    # chỉ build
.\run.cmd -SetupRust    # máy chưa có Rust dùng được: cài bộ riêng vào .toolchain\ (~1,7 GB)
```

`run.cmd` dùng Rust của máy nếu build được: toolchain GNU, hoặc MSVC kèm "Desktop development with C++".

Build thủ công (cần Rust dùng được trong PATH):

```powershell
cd core; cargo test; cd ..
dotnet build PartitionForge.sln -c Release   # tự chạy cargo build --release rồi copy dll
```

App yêu cầu quyền Administrator (manifest).

## Giao diện

- Màu sáng/tối theo cài đặt Windows lúc mở app. Ép một chế độ để kiểm tra: `$env:PFORGE_THEME = 'light'` (hoặc `dark`).
- Bảng màu ở `Themes/Colors.Light.xaml` và `Colors.Dark.xaml` (cùng bộ khóa), style control ở `Themes/Controls.xaml`.
- Màu cam chỉ dùng cho thay đổi đang chờ áp dụng. Ô trên disk map tô đầy theo dung lượng đã dùng, vùng trống gạch chéo.

## Phân chia trách nhiệm

| Thao tác | Ai làm | Ghi chú |
|---|---|---|
| Liệt kê, tạo, xóa, format, resize (mở rộng/thu về bên phải) | WMI (Windows) | an toàn, Windows tự xử lý NTFS |
| Di chuyển partition | Rust core | Offline partition → copy sector có journal → sửa bảng → Online |
| Di chuyển partition thường trên disk hệ thống (vd D:) | Rust core, ngay trong Windows | Windows cho ghi sector của partition đã Offline |
| Sao chép partition (cùng disk / disk khác) | Rust core | nguồn Offline khi copy; bảng đích chỉ sửa khi copy xong |
| Đổi MBR ⇄ GPT giữ dữ liệu (disk dữ liệu) | Rust core | thao tác duy nhất trên disk trong hàng đợi; gán lại ký tự ổ cũ |
| Resize FAT32 / exFAT | Rust core | Windows không làm được; không dời dữ liệu (xem giới hạn bên dưới) |
| Đổi nhãn, ký tự ổ, Active (MBR), ẩn/hiện | WMI | |
| Đổi Primary ⇄ Logical (MBR) | Rust core | chỉ sửa MBR/EBR; cần 1 sector trống trước partition; logical đầu/cuối |
| Gộp partition | robocopy + WMI | chép B vào thư mục trong A → xác minh → xóa B → mở rộng A; lỗi chép thì giữ B |
| Xóa sạch partition / disk | Rust core | partition: Offline rồi ghi đè; disk: Offline cả disk; SSD nên dùng Secure Erase |
| Kiểm tra bề mặt, chkdsk | Rust core (chỉ đọc) / chkdsk.exe | chạy ngay, có nút Dừng; không qua hàng đợi |
| Clone disk (chuyển sang SSD) | Rust core (+ WMI resize) | đẩy Recovery về cuối disk mới, mở rộng C:; giữ ID → tắt máy, tháo disk cũ |
| Di chuyển / sao chép / clone ổ Windows (C:), mở rộng C: sang trái | **Chế độ PreOS** | khởi động lại vào WinPE, chạy cả hàng đợi, tự về Windows |

## Cơ chế an toàn của move

- Dời trái → copy tăng dần; dời phải → copy giảm dần → không đè dữ liệu nguồn chưa copy.
- Khoảng dời < chunk (8 MiB): chunk được ghi ra file `.stage` (có CRC, fsync) trước khi ghi đè.
- Journal ghi atomic (tmp + rename) sau mỗi chunk; mở app sẽ hỏi resume nếu còn journal.
- Journal ở `%ProgramData%\PartitionForge\journal`; bị từ chối nếu volume chứa nó nằm trong vùng bị di chuyển.
- Bảng GPT: sửa bản backup trước, primary sau, tính lại CRC; bước cập nhật bảng idempotent.

## Chế độ PreOS (ổ C:)

1. Cài Windows ADK + WinPE add-on, build core: `cargo build --release` (CRT tĩnh, chạy được trong WinPE).
2. PowerShell (Admin): `scripts\winpe\build-winpe.ps1 [-UsbDrive E:]` → `C:\PartitionForge\pe\boot.wim`.
3. Trong app, thêm thao tác di chuyển/mở rộng-trái C: → Áp dụng → app:
   - chặn nếu có volume BitLocker trên disk liên quan;
   - chọn volume **không bị thao tác chạm tới** để chứa WinPE (vd D:), copy boot.wim sang;
   - ghi `C:\PartitionForge\preos\plan.json`, tạo mục BCD ramdisk, **đặt làm mặc định**, khởi động lại.
4. Trong WinPE, `run-plan.ps1`: gán ký tự cho mọi volume (kể cả ESP), chọn volume làm việc an toàn cho
   `state.json` + journal, chạy từng bước (WMI cho resize/xóa/tạo/format, `pforge move` cho di chuyển),
   ghi `result.json` + `run.log`, khôi phục mục khởi động mặc định, reboot.
5. Mất điện giữa chừng: máy boot lại vào WinPE (vẫn là mặc định) → resume journal → chạy tiếp.
   Lỗi khi còn journal dở: giữ WinPE làm mặc định; lỗi khác: khôi phục BCD và dừng ở dòng lệnh.
6. Về Windows: app đọc `result.json`, báo kết quả, dọn mục BCD, lưu plan/log vào `preos\history`.
   Nếu lỗi: chọn chạy tiếp (đặt lại WinPE mặc định) hoặc hủy phần còn lại.

Không bao giờ chọn Windows ở menu khởi động khi C: đang di chuyển dở. USB cứu hộ dùng khi không boot được ramdisk.

## Test an toàn

Không bao giờ test trên disk thật:

```powershell
.\scripts\new-test-vhd.ps1 -Path D:\pf-test.vhdx      # tạo + ghi dữ liệu + checksum
# ... thao tác bằng PartitionForge trên disk ảo vừa gắn ...
.\scripts\new-test-vhd.ps1 -Path D:\pf-test.vhdx -Verify
.\scripts\new-test-vhd.ps1 -Path D:\pf-test.vhdx -Detach
```

Test crash thật: đang move thì kill process (Task Manager) → mở lại app → resume → `-Verify`.

## Lộ trình

1. ✅ Khung UI, WMI ops, hàng đợi, move partition (disk không phải hệ thống) có journal.
2. ✅ Disk map ảo: preview bố cục sau khi áp dụng hàng đợi (ô cam ✱ = thay đổi), validate theo bố cục ảo,
   bỏ/hoàn tác một thao tác thì tự kiểm tra lại cả hàng đợi. Thao tác nhận diện partition theo offset dự kiến
   nên chuỗi "xóa → tạo → format" hoặc "resize → di chuyển" trên cùng partition chạy đúng.
3. ✅ Hộp thoại Resize / Di chuyển kéo thả (double-click ô trên disk map). Tự tách thành các bước:
   - lớn lên: di chuyển (Rust) → mở rộng (Windows) — gồm cả **mở rộng sang trái**;
   - nhỏ đi: thu nhỏ (Windows) → di chuyển (Rust) — gồm cả **thu nhỏ từ bên trái**.
   Các bước được thêm nguyên khối (all-or-nothing) sau khi validate trên bố cục ảo.
4. ✅ Chế độ PreOS qua WinPE ramdisk (xem trên). Test trên máy ảo Hyper-V Gen2 (UEFI) có snapshot.
5. ✅ Sao chép partition (`pforge copy`, nút "Sao chép"); bước PreOS chạy lại an toàn (idempotent) sau mất điện.
6. ✅ Clone disk (nút "Clone disk"): disk đích RAW được khởi tạo; các partition sau partition mở rộng
   (Recovery) được dời về cuối; giữ ID (thay disk boot, PreOS tắt máy khi xong) hoặc ID mới (+ tự Resize).
7. ✅ Đổi MBR ⇄ GPT giữ dữ liệu (nút "MBR ⇄ GPT"; disk Windows → hướng dẫn mbr2gpt).
   GPT → MBR: ≤ 4 partition, ≤ 2 TiB, loại có tương đương MBR, bỏ MSR.
8. ✅ Primary ⇄ Logical, đọc/hiển thị partition logical, MBR→GPT giữ cả logical, copy từ logical;
   gộp partition; nhãn / ký tự ổ / Active / ẩn-hiện; wipe; quét bề mặt; chkdsk;
   clone sang disk nhỏ hơn (tự thu nhỏ partition trên nguồn trước, không dưới giới hạn của Windows).
9. ✅ Resize FAT32/exFAT không dời dữ liệu:
   - mở rộng tới mức bảng FAT (và allocation bitmap của exFAT) hiện có còn chứa được — thường dư nhiều vì
     Windows cấp FAT theo kích thước lúc format; vượt mức đó phải sao lưu rồi format lại;
   - thu nhỏ khi mọi cluster trong phần bị cắt đều trống (FAT32 tối thiểu 65 525 cluster);
   - thứ tự ghi bảo đảm file system không bao giờ lớn hơn partition; boot sector backup ghi trước bản chính,
     checksum exFAT được tính lại.
10. Còn lại: dời dữ liệu FAT (thu nhỏ khi đuôi có file, nới FAT), di chuyển/clone khi có logical,
    chạy thao tác chỉ-Windows (gộp, ký tự ổ, wipe) trong WinPE.
