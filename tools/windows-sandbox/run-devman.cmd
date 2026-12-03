@echo off
rem Launch devman from the mapped folder and keep logs next to it.
setlocal
cd /d "%~dp0"
if not exist logs mkdir logs
echo [%date% %time%] start>> logs\run.log
rem Write devman.log (every SDK tool call) next to the other logs.
set DEVMAN_LOG_DIR=%~dp0logs
rem Optional: pass --sdk <path> as arguments to this script.
devman.exe %* 1>> logs\stdout.log 2>> logs\stderr.log
echo [%date% %time%] exit code %errorlevel%>> logs\run.log
if not "%errorlevel%"=="0" (
  echo devman exited with code %errorlevel%. See logs\stderr.log
  pause
)
