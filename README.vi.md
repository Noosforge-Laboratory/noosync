# Noosync

[English](README.md) · **Tiếng Việt**

**Một không gian làm việc. Mọi thiết bị.**

Noosync là không gian làm việc mã nguồn mở viết bằng Rust cho các máy tính của chính bạn: tìm thiết bị trong
mạng nội bộ, ghép nối an toàn, rồi chuyển file và thư mục giữa chúng nhanh và bảo mật. Dùng chung bàn phím,
chuột, đồng bộ clipboard và điều khiển từ xa được lên kế hoạch trên cùng nền tảng định danh, quyền và mạng này.

> **Trạng thái: v0.1, đang phát triển sớm.** Đã làm và kiểm thử trên Linux: tìm thiết bị, ghép nối, phiên mã
> hoá, chuyển file/thư mục có tiếp tục, ứng dụng desktop và CLI. Bản Windows và macOS **chưa được kiểm thử**.
> Xem [khả năng tương thích](docs/platform/PLATFORM_COMPATIBILITY.md).

![Ứng dụng desktop Noosync](docs/assets/overview.png)

| Thiết bị | Chuyển file |
|---|---|
| ![Thiết bị](docs/assets/devices-light.png) | ![Chuyển file](docs/assets/transfers.png) |

## Những gì đang chạy được

* **Tìm thiết bị** Noosync khác trong mạng LAN (mDNS) hoặc theo `host:port`.
* **Ghép nối** bằng mã 6 chữ số để hai người cùng đối chiếu; không có gì trên mạng được tự động tin cậy.
* **Mã hoá đầu cuối và xác thực hai chiều** (QUIC + TLS 1.3, ghim định danh thiết bị, ưu tiên trao đổi khoá
  lai hậu lượng tử).
* **Chuyển file và thư mục**: hỏi trước khi nhận, kiểm tra toàn vẹn bằng BLAKE3, tự kết nối lại và tiếp tục
  (kể cả sau khi khởi động lại), tạm dừng/tiếp tục/huỷ, hàng đợi, không ghi đè, xử lý đường dẫn an toàn, giới
  hạn tốc độ và giới hạn nhận (kích thước, loại file bị từ chối).
* **Quyền**: ghép nối chỉ cho phép chuyển file; mọi yêu cầu đều được kiểm tra quyền; có thể thu hồi tin cậy
  bất cứ lúc nào; sự kiện bảo mật được ghi lại.
* **Ứng dụng desktop** (egui) và **CLI**: cả hai dùng chung một tiến trình nền, nên việc chuyển file vẫn tiếp
  tục khi bạn đóng cửa sổ.

## Bắt đầu nhanh (Linux)

```sh
cargo build --release
./target/release/noosyncd &            # tiến trình nền
./target/release/noosync-desktop       # ứng dụng desktop
# hoặc dùng CLI:
./target/release/noosync devices
./target/release/noosync pair <device>
./target/release/noosync send <device> ~/Pictures/holiday
```

Chi tiết ở [INSTALLATION.md](docs/INSTALLATION.md).

## Tài liệu (tiếng Anh)

* [Kiến trúc](docs/architecture/ARCHITECTURE.md) · [Module](docs/architecture/MODULES.md) · [Quyết định kỹ thuật](docs/architecture/TECHNICAL_DECISIONS.md)
* [Giao thức](docs/protocol/PROTOCOL.md) · [Mô hình mối đe doạ](docs/security/THREAT_MODEL.md)
* [Tương thích nền tảng](docs/platform/PLATFORM_COMPATIBILITY.md) · [Cách kiểm thử trên Windows](docs/platform/WINDOWS_TEST_PROCEDURE.md)
* [Kết quả hiệu năng](docs/performance/RESULTS.md)
* [Dùng Noosync trong tổ chức](docs/admin/ENTERPRISE.md)
* [Yêu cầu sản phẩm](docs/product/PRD.md) · [Phân tích khoảng trống](docs/product/GAP_ANALYSIS.md) · [Xử lý sự cố](docs/TROUBLESHOOTING.md)
* [Phát triển](docs/development/DEVELOPMENT.md) · [Đóng góp](CONTRIBUTING.md) · [Quy tắc ứng xử](CODE_OF_CONDUCT.md) · [Chính sách bảo mật](SECURITY.md) · [Nhật ký thay đổi](CHANGELOG.md)

## Giấy phép

Bạn được chọn [Apache License 2.0](LICENSE-APACHE) hoặc [MIT](LICENSE-MIT). Trừ khi bạn nói rõ điều khác, mọi
đóng góp bạn gửi vào dự án được cấp phép theo cả hai giấy phép trên, không kèm điều khoản nào thêm.
