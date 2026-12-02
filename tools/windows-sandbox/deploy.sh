#!/usr/bin/env bash
# Build a Windows devman.exe (cross compile) and stage a Windows Sandbox kit.
# Usage: deploy.sh <windows-host-folder-as-WSL-path> <windows-host-folder-as-Windows-path> [path/to/devman.exe]
# Example: deploy.sh /mnt/c/Users/Public/devman-sandbox 'C:\Users\Public\devman-sandbox' target/x86_64-pc-windows-gnu/release/devman.exe
set -euo pipefail
here="$(cd "$(dirname "$0")" && pwd)"
dest_wsl="${1:?WSL path of the host folder}"
dest_win="${2:?Windows path of the host folder}"
exe="${3:-}"
mkdir -p "$dest_wsl/logs"
[ -n "$exe" ] && cp "$exe" "$dest_wsl/devman.exe"
for f in "$here"/*.cmd; do sed 's/$/\r/' "$f" > "$dest_wsl/$(basename "$f")"; done  # Windows needs CRLF
# Networking is enabled (SDK/JDK download). No LogonCommand on purpose:
# start things by double-clicking the shortcuts inside the sandbox.
cat > "$dest_wsl/devman.wsb" <<WSB
<Configuration>
  <VGpu>Enable</VGpu>
  <Networking>Enable</Networking>
  <MappedFolders>
    <MappedFolder>
      <HostFolder>${dest_win}</HostFolder>
      <SandboxFolder>C:\\Users\\WDAGUtilityAccount\\Desktop\\devman-sandbox</SandboxFolder>
      <ReadOnly>false</ReadOnly>
    </MappedFolder>
  </MappedFolders>
</Configuration>
WSB
cp "$here/make-shortcuts.ps1" "$dest_wsl/make-shortcuts.ps1"
powershell.exe -NoProfile -ExecutionPolicy Bypass -File "${dest_win}\\make-shortcuts.ps1" -Folder "${dest_win}"
echo "staged: $dest_wsl"
