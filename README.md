# TunaKey

Ứng dụng chạy ngầm dưới System Tray trên Windows (viết bằng Rust + Win32/WinHTTP thuần, ~347 KB):
- **Bộ gõ tiếng Việt Telex tích hợp** (bỏ dấu kiểu cũ `hoà, thuý, khoẻ`, hỗ trợ `Alt + Z` chuyển `V ↔ E`).
- **Dịch & sửa câu tức thì (`Space` ×3 trong 400ms):** tự lấy dòng hiện tại (`Shift+Home` → `Ctrl+C`), giữ nguyên thụt lề đầu dòng, dịch Việt → Anh (hoặc sửa ngữ pháp/chính tả tiếng Anh & dịch câu chêm Việt–Anh khi dùng AI) và dán đè tại chỗ, đồng thời bảo toàn clipboard đa định dạng cũ.

## Cấu hình (`config.toml`)
Khi chạy `tunakey.exe` lần đầu, tệp `config.toml` sẽ được tự tạo cạnh file `.exe`:
- Mặc định `provider = "google"` (miễn phí, không cần API key).
- Có thể chuyển sang `provider = "openai_compat"` (Groq, mặc định `openai/gpt-oss-20b`) hoặc `provider = "gemini"` (`gemini-2.0-flash`) và điền `api_key`.

## Build từ mã nguồn (Windows GNU toolchain)

```powershell
cargo +stable-x86_64-pc-windows-gnu test --offline
cargo +stable-x86_64-pc-windows-gnu build --release --offline
```
