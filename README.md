# PartitionForge

Trình quản lý phân vùng cho Windows: UI **WPF (.NET 8)** + lõi **Rust** (`pforge_core.dll`).

## Tải về

Lấy `PartitionForge-<phiên bản>-win-x64.zip` ở [trang Releases](https://github.com/dev-19196/partition-force/releases),
giải nén rồi mở `PartitionForge.exe`. Chạy trên Windows 10/11 64-bit, không cần cài .NET hay Rust.
App chưa có chữ ký số nên SmartScreen có thể cảnh báo ở lần chạy đầu. Hướng dẫn thêm nằm trong `HUONG-DAN.txt`.

## Mã nguồn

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
│     ├─ ebr.rs              partition logical (chuỗi EBR): đổi Primary ⇄ Logical, di chuyển logical
│     ├─ surface.rs          quét bề mặt (bad sector, chỉ đọc), wipe zero / random / 3 lượt
│     ├─ fatresize.rs        resize FAT32 / exFAT tại chỗ (mở rộng tới sức chứa FAT, thu nhỏ khi đuôi trống)
│     ├─ fatmove.rs          resize FAT32 / exFAT có dời dữ liệu (nới bảng FAT, thu nhỏ khi đuôi có file), file redo
│     ├─ pending.rs          journal dở dang (di chuyển / FAT): đọc và chạy tiếp
│     ├─ lib.rs              FFI: pf_read_layout, pf_validate_move, pf_move_partition, pf_resume…
│     ├─ bin/pforge.rs       CLI cho WinPE: layout / validate / move / resume / journal / find
│     ├─ tests.rs            test trên disk image (chạy được trên Linux/Windows); CLI test ở core/tests/
│     └─ tests_crash.rs      giả lập mất điện ở từng lần ghi, rồi resume và kiểm tra lại toàn bộ nội dung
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
.\run.cmd -Release      # test, build, đóng gói bản cho người dùng vào dist\
```

`run.cmd` dùng Rust của máy nếu build được: toolchain GNU, hoặc MSVC kèm "Desktop development with C++".

Build thủ công (cần Rust dùng được trong PATH):

```powershell
cd core; cargo test; cd ..
dotnet build PartitionForge.sln -c Release   # tự chạy cargo build --release rồi copy dll
```

App yêu cầu quyền Administrator (manifest).

## Phát hành bản mới

1. Sửa `<Version>` trong `ui/PartitionForge.App/PartitionForge.App.csproj`, commit rồi push.
2. Đẩy tag cùng số phiên bản: `git tag v0.1.0` rồi `git push origin v0.1.0`.

GitHub Actions (`.github/workflows/release.yml`) chạy test, build và đăng file zip kèm SHA-256 lên trang Releases.
Muốn build thử mà không đăng: Actions → release → Run workflow, file nằm trong mục Artifacts.
Không dùng Actions thì chạy `.\run.cmd -Release` rồi tự tải file trong `dist\` lên một release mới.

## Giao diện

- Màu sáng/tối theo cài đặt Windows lúc mở app. Ép một chế độ để kiểm tra: `$env:PFORGE_THEME = 'light'` (hoặc `dark`).
- Bảng màu ở `Themes/Colors.Light.xaml` và `Colors.Dark.xaml` (cùng bộ khóa), style control ở `Themes/Controls.xaml`.
- Màu cam chỉ dùng cho thay đổi đang chờ áp dụng. Ô trên disk map tô đầy theo dung lượng đã dùng, vùng trống gạch chéo.

## Phân chia trách nhiệm

| Thao tác | Ai làm | Ghi chú |
|---|---|---|
| Liệt kê, tạo, xóa, format, resize (mở rộng/thu về bên phải) | WMI (Windows) | an toàn, Windows tự xử lý NTFS |
| Di chuyển partition | Rust core | gỡ ký tự ổ → khóa volume → copy sector có journal → sửa bảng → trả ký tự ổ |
| Di chuyển partition logical (MBR) | Rust core | như trên, chuyển cả EBR; extended tự co giãn theo |
| Di chuyển partition thường trên disk hệ thống (vd D:) | Rust core, ngay trong Windows | được phép vì volume đã khóa + dismount |
| Sao chép partition (cùng disk / disk khác) | Rust core | nguồn bị khóa khi copy; bảng đích chỉ sửa khi copy xong |
| Đổi MBR ⇄ GPT giữ dữ liệu (disk dữ liệu) | Rust core | thao tác duy nhất trên disk trong hàng đợi; gán lại ký tự ổ cũ |
| Resize FAT32 / exFAT | Rust core | Windows không làm được; dời file và nới bảng FAT khi cần, có journal |
| Đổi nhãn, ký tự ổ, Active (MBR), ẩn/hiện | WMI | |
| Đổi Primary ⇄ Logical (MBR) | Rust core | chỉ sửa MBR/EBR; cần 1 sector trống trước partition; logical đầu/cuối |
| Gộp partition | robocopy + WMI | chép B vào thư mục trong A → xác minh → xóa B → mở rộng A; lỗi chép thì giữ B |
| Xóa sạch partition / disk | Rust core | partition: khóa volume rồi ghi đè; disk: Offline cả disk; SSD nên dùng Secure Erase |
| Kiểm tra bề mặt, chkdsk | Rust core (chỉ đọc) / chkdsk.exe | chạy ngay, có nút Dừng; không qua hàng đợi |
| Clone disk (chuyển sang SSD) | Rust core (+ WMI resize) | đẩy Recovery về cuối disk mới, mở rộng C:; giữ ID → tắt máy, tháo disk cũ |
| Di chuyển / sao chép / clone ổ Windows (C:), mở rộng C: sang trái | **Chế độ PreOS** | khởi động lại vào WinPE, chạy cả hàng đợi, tự về Windows |

## Ghi sector khi Windows đang chạy

Windows chặn ghi thô vào vùng của volume đang mount, và cả volume đã Offline. Core tự khóa + dismount các volume liên quan
(`FSCTL_LOCK_VOLUME`, `FSCTL_DISMOUNT_VOLUME`) và giữ khóa tới khi xong; volume đang có file mở thì bị ép dismount sau vài giây.
Với thao tác có journal, app gỡ ký tự ổ trước và ghi lại cạnh journal (`*.json.paths`) để trả về, kể cả khi bị ngắt giữa chừng.

Trong lúc dở dang, boot sector của partition bị xóa (bản gốc nằm trong journal / file redo): khởi động lại thì Windows
không mount được một file system nửa cũ nửa mới, và không ghi gì vào đó trước khi kịp chạy tiếp.

## Cơ chế an toàn của move

- Dời trái → copy tăng dần; dời phải → copy giảm dần → không đè dữ liệu nguồn chưa copy.
- Khoảng dời < chunk (8 MiB): chunk được ghi ra file `.stage` (có CRC, fsync) trước khi ghi đè.
- Journal ghi atomic (tmp + rename) sau mỗi chunk; mở app sẽ hỏi resume nếu còn journal.
- Cả việc đổi tên và xóa journal cũng được ép xuống disk. NTFS mặc định chỉ để chúng trong cache: mất điện thì journal lùi
  về bản trước, còn dữ liệu nguồn ứng với bản mới đã bị ghi đè.
- Journal ở `%ProgramData%\PartitionForge\journal`; bị từ chối nếu volume chứa nó nằm trong vùng bị di chuyển.
- Bảng GPT: sửa bản backup trước, primary sau, tính lại CRC; bước cập nhật bảng idempotent. Mất điện đúng lúc đang ghi
  bản primary thì resume chép lại từ bản backup.
- Logical: các sector MBR/EBR cần ghi được tính trước và nằm trong journal, vì chuỗi EBR có thể không đọc được khi ghi dở.
  Nếu vị trí mới đè lên EBR của chính partition thì EBR được chuyển đi trước khi copy.

## Cơ chế an toàn của resize FAT có dời dữ liệu

1. Chỉ đọc: quét toàn bộ cây thư mục, tính cluster nào đi đâu. File system không nhất quán → dừng, yêu cầu `chkdsk /f`.
2. Chép dữ liệu sang các cluster đang trống. File system cũ còn nguyên; dừng ở đây thì không có gì phải khôi phục.
3. Ghi mọi thay đổi metadata (bảng FAT, thư mục, bitmap, boot sector) ra file `.redo` có CRC, rồi mới tạo journal.
4. Phát lại file redo lên disk và sửa bảng phân vùng. Mất điện ở đây → chạy tiếp sẽ phát lại từ đầu.

Nới bảng FAT đẩy đầu vùng dữ liệu ra sau, nên số của mọi cluster đổi và mọi thư mục được viết lại. Nếu vùng dự trữ
trước bảng FAT đủ rộng (thường gặp khi Windows format FAT32) thì lấy chỗ ở đó và vùng dữ liệu đứng yên.

## Chế độ PreOS (ổ C:)

1. Cài Windows ADK + WinPE add-on, build core: `cargo build --release` (CRT tĩnh, chạy được trong WinPE).
2. Quyền Administrator: `scripts\winpe\build-winpe.cmd [-UsbDrive E:]` → `C:\PartitionForge\pe\boot.wim`.
3. Trong app, thêm thao tác di chuyển/mở rộng-trái C: → Áp dụng → app:
   - chặn nếu có volume BitLocker trên disk liên quan;
   - chọn volume **không bị thao tác chạm tới** để chứa WinPE (vd D:), copy boot.wim sang;
   - ghi `C:\PartitionForge\preos\plan.json`, tạo mục BCD ramdisk, **đặt làm mặc định**, khởi động lại.
4. Trong WinPE, `run-plan.ps1`: gán ký tự cho mọi volume (kể cả ESP), chọn volume làm việc an toàn cho
   `state.json` + journal, chạy từng bước (WMI cho resize/xóa/tạo/format, `pforge` cho thao tác ghi sector),
   ghi `result.json` + `run.log`, khôi phục mục khởi động mặc định, reboot. Mọi thao tác trong hàng đợi đều chạy được ở đây:
   - gộp: robocopy → ép xuống disk, đánh dấu đã chép xong → xóa partition nguồn → mở rộng; mất điện lúc đang chép thì chép
     lại từ đầu, vì file chép dở có thể đủ độ dài mà nội dung toàn byte 0;
   - xóa sạch cả disk: ghi lại serial trước, vì lượt ghi đầu đã xóa mất ID disk;
   - ký tự ổ: sửa `MountedDevices` trong registry của Windows đang tắt, có hiệu lực khi khởi động lại;
   - dời ổ Windows trên disk MBR: BCD ghi partition theo offset, nên mọi mục khởi động trỏ tới nó (gồm WinRE, resume) được
     sửa sang vị trí mới. Kho BCD cũ được giữ ở `Boot\BCD.pforge`. Không thấy mục nào trỏ tới ổ Windows thì dừng và báo.
5. Mất điện giữa chừng: máy boot lại vào WinPE (vẫn là mặc định) → resume journal → chạy tiếp.
   `state.json` chỉ chuyển sang bước sau khi cache của mọi volume (BCD, registry, file vừa chép) đã xuống disk.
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

`run.cmd -Test` giả lập mất điện ở từng lần ghi cho di chuyển (GPT, logical) và resize FAT32/exFAT.

Chế độ PreOS đã được chạy trọn trong VirtualBox, trên máy BIOS/MBR (có System Reserved, partition logical) và máy
UEFI/GPT, với Windows Server 2019 cài sẵn: từ app xếp 6 thao tác (dời C: sang trái, mở rộng C:, thu nhỏ exFAT, gộp,
đổi ký tự ổ, xóa sạch) → Áp dụng → WinPE → về Windows → app báo 6/6. Sau đó so SHA-256 mọi file dữ liệu và chkdsk.
Có cả các ca rút điện: BIOS lúc dời C:, lúc gộp, lúc xóa sạch; UEFI ba lần lúc dời C:, ngay khi vừa dời xong, lúc thu
nhỏ exFAT. Lần nào máy cũng tự vào lại WinPE và chạy tiếp tới khi xong.

Sửa `run-plan.ps1` hoặc cách ghi journal thì nên thử lại kiểu này, kèm rút điện thật (`VBoxManage controlvm ... poweroff`).
Có hai loại lỗi chỉ lộ ra ở đây: PowerShell trong WinPE đọc stderr khác khi có cửa sổ console, và file đã ghi nhưng còn nằm
trong cache lúc mất điện. Test giả lập coi journal đã ghi là đã xuống disk nên không bắt được loại thứ hai.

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
9. ✅ Resize FAT32/exFAT tại chỗ:
   - mở rộng tới mức bảng FAT (và allocation bitmap của exFAT) hiện có còn chứa được;
   - thu nhỏ khi mọi cluster trong phần bị cắt đều trống (FAT32 tối thiểu 65 525 cluster);
   - thứ tự ghi bảo đảm file system không bao giờ lớn hơn partition; boot sector backup ghi trước bản chính,
     checksum exFAT được tính lại.
10. ✅ Resize FAT32/exFAT có dời dữ liệu (thu nhỏ khi đuôi có file, nới bảng FAT); di chuyển partition logical;
    clone disk có logical; gộp, đổi ký tự ổ và wipe chạy được trong WinPE.
11. ✅ Chạy thử trọn chế độ PreOS trong máy ảo BIOS và UEFI, có rút điện (xem "Test an toàn").
12. Còn lại:
    - thử trên máy thật (ổ NVMe/SATA vật lý, firmware của hãng);
    - di chuyển ổ Windows trên disk MBR **không có System Reserved riêng** (C: chứa luôn file khởi động): đang bị chặn, vì
      mất điện giữa chừng thì máy không còn gì để khởi động mà chạy tiếp;
    - copy partition vào vùng trống trong extended (tạo bản sao là logical).
