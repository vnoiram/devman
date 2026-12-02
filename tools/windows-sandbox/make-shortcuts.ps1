# Host-side: create double-clickable shortcuts that point at the scripts as seen
# from inside Windows Sandbox. Usage: make-shortcuts.ps1 -Folder <host folder>
param([Parameter(Mandatory = $true)][string]$Folder)
$sandboxDir = 'C:\Users\WDAGUtilityAccount\Desktop\devman-sandbox'
$shell = New-Object -ComObject WScript.Shell
foreach ($name in 'run-devman', 'collect-info', 'reset-data', 'install-vcredist') {
    $lnk = $shell.CreateShortcut((Join-Path $Folder "$name.lnk"))
    $lnk.TargetPath = "$sandboxDir\$name.cmd"
    $lnk.WorkingDirectory = $sandboxDir
    $lnk.Save()
}
