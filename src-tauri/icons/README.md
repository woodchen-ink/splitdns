`icon.icns` 原样取自 [v2026.11.2](https://github.com/woodchen-ink/splitdns/releases/tag/v2026.11.2) 的
`splitdns-v2026.11.2-macos-universal.zip` → `splitdns.app/Contents/Resources/iconfile.icns`。
已用 `src-tauri/updatekey.pub` 验证该版 `SHA256SUMS.sig` 及压缩包摘要；ICNS 的 SHA-256 为
`9b090ba6302ba6796a92686869e8b413fcdf123d2aabc55901632cbd5b0ce68c`。

保留独立 ICNS：Tauri 会把没有 `@2x` 后缀的 1024×1024 PNG 当作 1× 图标，而 ICNS 的 1024 像素规格是 512@2x。最高分辨率图像与现有 `icon.png` 的 RGBA 像素相同。
