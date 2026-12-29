<a id="top"></a>

<div align="center">

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="https://raw.githubusercontent.com/Noosforge-Laboratory/.github/main/profile/assets/logo-dark.png">
  <img src="https://raw.githubusercontent.com/Noosforge-Laboratory/.github/main/profile/assets/logo-light.png" alt="Noosforge" width="96">
</picture>

<h1>Noosync</h1>

<p><b>Một không gian làm việc. Mọi thiết bị.</b></p>

<p>Không gian làm việc viết bằng Rust cho các máy tính của chính bạn: tìm thiết bị,<br>ghép nối an toàn và chuyển file mã hoá trong mạng nội bộ.</p>

<p>
<img src="https://img.shields.io/badge/Rust-1.89+-000000?style=flat-square&logo=rust&logoColor=white" alt="Rust 1.89+">
<img src="https://img.shields.io/badge/QUIC-TLS_1.3-3423A6?style=flat-square" alt="QUIC TLS 1.3">
<img src="https://img.shields.io/badge/egui-desktop_app-30302f?style=flat-square" alt="egui desktop app">
<img src="https://img.shields.io/badge/SQLite-trust_store-003B57?style=flat-square&logo=sqlite&logoColor=white" alt="SQLite trust store">
<img src="https://img.shields.io/badge/Linux-tested-FCC624?style=flat-square&logo=linux&logoColor=black" alt="Linux tested">
<a href="LICENSE-APACHE"><img src="https://img.shields.io/badge/license-MIT_or_Apache--2.0-2EAD33?style=flat-square" alt="license MIT or Apache-2.0"></a>
</p>

<p>
<a href="#cài-đặt"><b>Cài đặt</b></a> · <a href="#cách-dùng"><b>Cách dùng</b></a> · <a href="#kiến-trúc"><b>Kiến trúc</b></a> · <a href="#bảo-mật"><b>Bảo mật</b></a> · <a href="#tài-liệu"><b>Tài liệu</b></a> · <a href="README.md"><b>English</b></a>
</p>

</div>

---

> **Trạng thái:** v0.1, đang phát triển sớm. Đã làm và kiểm thử trên Linux: tìm thiết bị, ghép nối, phiên mã hoá, chuyển file và thư mục có tiếp tục, ứng dụng desktop và CLI. Bản Windows và macOS **chưa được kiểm thử**. Xem [khả năng tương thích](docs/platform/PLATFORM_COMPATIBILITY.md).

> **Tác giả:** Nguyễn Huỳnh Đăng Nhựt ([@nhdnhut](https://github.com/nhdnhut))

> **Vì sao làm**
>
> Chuyển file giữa các máy của chính mình không nên cần tài khoản đám mây hay USB. Noosync nối thẳng các máy với nhau, và không tin bất cứ thứ gì trên mạng cho tới khi hai người đối chiếu mã.

![Ứng dụng desktop Noosync](docs/assets/overview.png)

| Thiết bị | Chuyển file |
|---|---|
| ![Thiết bị](docs/assets/devices-light.png) | ![Chuyển file](docs/assets/transfers.png) |

## Tính năng

| Phần | Làm được gì |
|---|---|
| **Tìm thiết bị** | Tìm máy chạy Noosync khác trong mạng LAN (mDNS) hoặc theo `host:port` |
| **Ghép nối** | Mã 6 chữ số để hai người cùng đối chiếu. Không có gì trên mạng được tự động tin cậy |
| **Mã hoá** | Đầu cuối, xác thực hai chiều: QUIC và TLS 1.3, ghim định danh thiết bị, ưu tiên trao đổi khoá lai hậu lượng tử |
| **Chuyển file** | File và thư mục: hỏi trước khi nhận, kiểm tra toàn vẹn bằng BLAKE3, tiếp tục sau khi mất kết nối hoặc khởi động lại, tạm dừng, huỷ, hàng đợi, giới hạn tốc độ và giới hạn nhận. Không ghi đè |
| **Quyền** | Ghép nối chỉ cho phép chuyển file. Mọi yêu cầu đều được kiểm tra quyền, có thể thu hồi tin cậy bất cứ lúc nào, sự kiện bảo mật được ghi lại |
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
| IPC nội bộ | Unix socket kèm token; named pipe trên Windows (chưa kiểm thử) |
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

- Mới kiểm thử trên Linux. Xem [khả năng tương thích](docs/platform/PLATFORM_COMPATIBILITY.md).
- Dành cho mạng nội bộ. Đừng mở cổng của nó (UDP 47820) ra Internet.
- Dùng chung bàn phím, chuột, đồng bộ clipboard và điều khiển từ xa mới là kế hoạch, chưa có.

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
