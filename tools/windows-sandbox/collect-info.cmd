@echo off
rem Dump environment details useful for debugging into logs\info.txt.
setlocal
cd /d "%~dp0"
if not exist logs mkdir logs
set OUT=logs\info.txt
echo === date === > %OUT%
date /t >> %OUT% & time /t >> %OUT%
echo === ver === >> %OUT%
ver >> %OUT%
echo === env (ANDROID/JAVA) === >> %OUT%
set | findstr /i "ANDROID JAVA LOCALAPPDATA" >> %OUT%
echo === java === >> %OUT%
where java >> %OUT% 2>&1
java -version >> %OUT% 2>&1
echo === devman data dir === >> %OUT%
dir /s /b /a:d "%LOCALAPPDATA%\devman" 2>&1 | findstr /v /i "\\lib\\ \\conf\\ \\legal\\" >> %OUT%
echo === dns / adapters === >> %OUT%
ipconfig /all >> %OUT% 2>&1
powershell.exe -NoProfile -NonInteractive -Command "foreach ($name in 'dl.google.com','api.adoptium.net','github.com') { Write-Output $name; try { [System.Net.Dns]::GetHostAddresses($name) | ForEach-Object { $_.IPAddressToString } } catch { Write-Output $_.Exception.Message } }" >> %OUT% 2>&1
echo === network === >> %OUT%
curl.exe -sS -m 15 -I https://dl.google.com/android/repository/repository2-3.xml 2>&1 | findstr /i "HTTP curl" >> %OUT%
curl.exe -sS -m 15 -I https://api.adoptium.net/v3/info/available_releases 2>&1 | findstr /i "HTTP curl" >> %OUT%
echo === opengl (dxdiag skipped; check devman stderr) === >> %OUT%
echo done: %OUT%
pause
