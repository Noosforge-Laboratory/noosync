<a id="top"></a>

<div align="center">

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="https://raw.githubusercontent.com/Noosforge-Laboratory/.github/main/profile/assets/logo-dark.png">
  <img src="https://raw.githubusercontent.com/Noosforge-Laboratory/.github/main/profile/assets/logo-light.png" alt="Noosforge" width="96">
</picture>

<h1>Noosync</h1>

<p><b>Một không gian làm việc. Mọi thiết bị.</b></p>

<p>Chuyển file, dùng chung một bộ chuột, bàn phím và clipboard, xem màn hình máy khác,<br>nối thẳng giữa các máy của chính bạn trong mạng nội bộ.</p>

<p>
<img src="https://img.shields.io/badge/Rust-1.89+-000000?style=flat-square&logo=rust&logoColor=white" alt="Rust 1.89+">
<img src="https://img.shields.io/badge/QUIC-TLS_1.3-3423A6?style=flat-square" alt="QUIC TLS 1.3">
<img src="https://img.shields.io/badge/egui-desktop_app-30302f?style=flat-square" alt="egui desktop app">
<img src="https://img.shields.io/badge/SQLite-trust_store-003B57?style=flat-square&logo=sqlite&logoColor=white" alt="SQLite trust store">
<img src="https://img.shields.io/badge/Linux_and_Windows-tried-FCC624?style=flat-square&logo=linux&logoColor=black" alt="Linux and Windows tried">
<a href="LICENSE-APACHE"><img src="https://img.shields.io/badge/license-MIT_or_Apache--2.0-2EAD33?style=flat-square" alt="license MIT or Apache-2.0"></a>
</p>

<p>
<a href="#cài-đặt"><b>Cài đặt</b></a> · <a href="#cách-dùng"><b>Cách dùng</b></a> · <a href="#kiến-trúc"><b>Kiến trúc</b></a> · <a href="#bảo-mật"><b>Bảo mật</b></a> · <a href="#tài-liệu"><b>Tài liệu</b></a> · <a href="README.md"><b>English</b></a>
</p>

</div>

---

> **Trạng thái:** v0.1, đang phát triển sớm. Đang dùng trên Linux (Ubuntu, GNOME Wayland) và đã thử với một máy Windows 11 thật trong cùng Wi-Fi. macOS **chưa được thử**. [Kết quả đo](docs/performance/RESULTS.md) (tiếng Anh) ghi rõ phần nào đã thử, phần nào chưa.

> **Tác giả:** Nguyễn Huỳnh Đăng Nhựt ([@nhdnhut](https://github.com/nhdnhut))

> **Vì sao làm**
>
> Chuyển file giữa các máy của chính mình không nên cần tài khoản đám mây hay USB, và hai máy trên một bàn không nên cần hai bàn phím. Noosync nối thẳng các máy với nhau, và không tin bất cứ thứ gì trên mạng cho tới khi hai người đối chiếu mã.

![Một thiết bị đã ghép nối và các quyền của nó trong ứng dụng Noosync](docs/assets/devices-light.png)

![Một lần chuyển file đã xong](docs/assets/transfers.png)

Ảnh chụp từ ứng dụng thật, với hai thiết bị thử trên một máy.

## Tính năng

| Phần | Làm được gì |
|---|---|
| **Tìm thiết bị** | Tìm máy chạy Noosync khác trong mạng LAN (mDNS) hoặc theo `host:port` |
| **Ghép nối** | Mã 6 chữ số để hai người cùng đối chiếu. Không có gì trên mạng được tự động tin cậy |
| **Mã hoá** | Đầu cuối, xác thực hai chiều: QUIC và TLS 1.3, ghim định danh thiết bị, ưu tiên trao đổi khoá lai hậu lượng tử |
| **Chuyển file** | File và thư mục: hỏi trước khi nhận, kiểm tra toàn vẹn bằng BLAKE3, tiếp tục sau khi mất kết nối hoặc khởi động lại, tạm dừng, huỷ, hàng đợi, giới hạn tốc độ và giới hạn nhận. Không ghi đè |
| **Chuột và bàn phím** | Đẩy con trỏ qua mép màn hình để dùng máy bên cạnh. `Ctrl+Alt+Shift+Esc` lấy lại quyền điều khiển |
| **Clipboard** | Chữ đã sao chép đi theo bạn giữa các máy cho phép |
| **Màn hình từ xa và âm thanh** | Xem hoặc điều khiển màn hình máy khác, nghe âm thanh của nó, sau khi máy đó cho phép |
| **Quyền** | Ghép nối chỉ cho phép chuyển file. Chuột, clipboard, màn hình, điều khiển và âm thanh cần cấp quyền riêng. Mọi yêu cầu đều được kiểm tra quyền, có thể thu hồi tin cậy bất cứ lúc nào, sự kiện bảo mật được ghi lại |
| **Ứng dụng desktop và CLI** | Dùng chung một tiến trình nền, nên việc chuyển file vẫn tiếp tục khi đóng cửa sổ |

## Kiến trúc

```mermaid
flowchart LR
  desk["noosync-desktop"] -- "IPC nội bộ" --> agent["noosyncd<br/>tiến trình nền"]
  cli["noosync CLI"] -- "IPC nội bộ" --> agent
  agent --> db[("SQLite<br/>tin cậy, nhật ký")]
  agent -- "mDNS" --> lan["mạng nội bộ"]
  agent -- "QUIC · TLS 1.3" --> peer["Thiết bị khác"]
```

| Lớp | Cách làm |
|---|---|
| Ứng dụng desktop | egui và eframe |
| CLI | clap |
| Tiến trình nền | Rust và Tokio. Phần duy nhất dùng mạng |
| IPC nội bộ | Unix socket kèm token; named pipe trên Windows |
| Mạng | QUIC (quinn), TLS 1.3 hai chiều |
| Lưu trữ | SQLite |

Chi tiết ở [ARCHITECTURE.md](docs/architecture/ARCHITECTURE.md) (tiếng Anh).

## Cài đặt

Chưa có bản đóng gói, hãy build từ mã nguồn. Cần Rust bản stable mới, trình biên dịch C và CMake. Trên Debian hoặc Ubuntu: `sudo apt install build-essential cmake`.

```sh
git clone https://github.com/Noosforge-Laboratory/noosync.git
cd noosync
cargo build --release
```

Xem [INSTALLATION.md](docs/INSTALLATION.md) (tiếng Anh) cho hệ điều hành khác và cách chạy tiến trình nền khi đăng nhập.

## Cách dùng

```sh
./target/release/noosyncd &            # tiến trình nền
./target/release/noosync-desktop       # ứng dụng desktop
# hoặc dùng CLI:
./target/release/noosync devices
./target/release/noosync pair <device>
./target/release/noosync send <device> ~/Pictures/holiday
```

## Giới hạn

- Mới thử trên hai máy: một laptop Ubuntu và một máy Windows 11. Linux dùng X11 chưa chạy, macOS chưa build.
- Chưa đo tốc độ qua dây mạng và việc máy ngủ giữa lúc chuyển file.
- Dành cho mạng nội bộ. Đừng mở cổng của nó (UDP 47820) ra Internet.

## Tài liệu

Các tài liệu này viết bằng tiếng Anh.

* [Kiến trúc](docs/architecture/ARCHITECTURE.md) · [Module](docs/architecture/MODULES.md) · [Quyết định kỹ thuật](docs/architecture/TECHNICAL_DECISIONS.md)
* [Giao thức](docs/protocol/PROTOCOL.md) · [Mô hình mối đe doạ](docs/security/THREAT_MODEL.md)
* [Tương thích nền tảng](docs/platform/PLATFORM_COMPATIBILITY.md) · [Cách kiểm thử trên Windows](docs/platform/WINDOWS_TEST_PROCEDURE.md)
* [Kết quả hiệu năng](docs/performance/RESULTS.md)
* [Dùng Noosync trong tổ chức](docs/admin/ENTERPRISE.md)
* [Yêu cầu sản phẩm](docs/product/PRD.md) · [Phân tích khoảng trống](docs/product/GAP_ANALYSIS.md) · [Xử lý sự cố](docs/TROUBLESHOOTING.md)
* [Phát triển](docs/development/DEVELOPMENT.md) · [Đóng góp](CONTRIBUTING.md) · [Quy tắc ứng xử](CODE_OF_CONDUCT.md) · [Chính sách bảo mật](SECURITY.md) · [Nhật ký thay đổi](CHANGELOG.md)

## Đóng góp

Đọc [CONTRIBUTING.md](CONTRIBUTING.md) và [quy tắc ứng xử](CODE_OF_CONDUCT.md) (tiếng Anh).

## Bảo mật

Vui lòng không mở issue công khai cho lỗi bảo mật. Làm theo [SECURITY.md](SECURITY.md) (tiếng Anh).

## Giấy phép

Bạn được chọn [Apache License 2.0](LICENSE-APACHE) hoặc [MIT](LICENSE-MIT). Trừ khi bạn nói rõ điều khác, mọi
đóng góp bạn gửi vào dự án được cấp phép theo cả hai giấy phép trên, không kèm điều khoản nào thêm.

---

<p align="center"><sub>Thực hiện bởi <b><a href="https://github.com/Noosforge-Laboratory">Noosforge</a></b> · <a href="#top">Về đầu trang ↑</a></sub></p>
