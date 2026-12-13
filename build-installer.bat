@echo off
setlocal
cd /d "%~dp0"
cd web
call npm ci || exit /b 1
call npm run build || exit /b 1
cd ..
cargo build --locked --release --target x86_64-pc-windows-msvc --manifest-path src-tauri/Cargo.toml || exit /b 1
where pwsh >nul 2>nul
if errorlevel 1 (
    powershell.exe -NoProfile -ExecutionPolicy Bypass -File packaging/windows/build-installer.ps1 -App src-tauri/target/x86_64-pc-windows-msvc/release/splitdns.exe -Output dist/splitdns-amd64-installer.exe
) else (
    pwsh -NoProfile -ExecutionPolicy Bypass -File packaging/windows/build-installer.ps1 -App src-tauri/target/x86_64-pc-windows-msvc/release/splitdns.exe -Output dist/splitdns-amd64-installer.exe
)
exit /b %errorlevel%
