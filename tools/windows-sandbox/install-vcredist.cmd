@echo off
rem Windows Sandbox has no Visual C++ runtime; the Android SDK tools (adb, emulator, ...) need it.
rem Downloads Microsoft's official redistributable and installs it silently.
setlocal
cd /d "%~dp0"
if not exist logs mkdir logs
echo Downloading Visual C++ Redistributable (x64)...
curl.exe --proto "=https" --proto-redir "=https" -f -L -sS -o "%TEMP%\vc_redist.x64.exe" https://aka.ms/vs/17/release/vc_redist.x64.exe
if errorlevel 1 (
  echo download failed
  pause
  exit /b 1
)
powershell.exe -NoProfile -NonInteractive -Command "$ErrorActionPreference='Stop'; $s=Get-AuthenticodeSignature -LiteralPath (Join-Path $env:TEMP 'vc_redist.x64.exe'); if ($s.Status -ne 'Valid' -or $s.SignerCertificate.GetNameInfo('SimpleName',$false) -ne 'Microsoft Corporation') { exit 1 }"
if errorlevel 1 (
  echo Microsoft signature verification failed
  pause
  exit /b 1
)
"%TEMP%\vc_redist.x64.exe" /install /quiet /norestart
echo installer exit code: %errorlevel%>> logs\vcredist.log
echo done (exit code %errorlevel%)
pause
