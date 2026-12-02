@echo off
rem Remove SDK/JDK downloaded by devman so the setup flow can be tested again.
if exist "%LOCALAPPDATA%\devman" (
  rmdir /s /q "%LOCALAPPDATA%\devman"
  echo removed %LOCALAPPDATA%\devman
) else (
  echo nothing to remove
)
pause
