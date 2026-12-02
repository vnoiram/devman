; Inno Setup script: per-user install, no administrator rights required.
#ifndef AppVersion
  #define AppVersion "0.1.0"
#endif

[Setup]
AppId={{6F0B8F5E-3B7A-4C55-9D0E-DE7A4A1C0A11}
AppName=devman
AppVersion={#AppVersion}
AppPublisher=devman contributors
DefaultDirName={localappdata}\Programs\devman
DefaultGroupName=devman
PrivilegesRequired=lowest
ArchitecturesInstallIn64BitMode=x64compatible
OutputDir=..\target\installer
OutputBaseFilename=devman-setup-{#AppVersion}
LicenseFile=..\LICENSE
SetupIconFile=..\crates\devman-ui\assets\devman.ico
Compression=lzma2
SolidCompression=yes
UninstallDisplayIcon={app}\devman.exe

[Files]
Source: "..\target\release\devman.exe"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\LICENSE"; DestDir: "{app}"; Flags: ignoreversion

[Icons]
Name: "{autoprograms}\devman"; Filename: "{app}\devman.exe"
Name: "{autodesktop}\devman"; Filename: "{app}\devman.exe"; Tasks: desktopicon

[Tasks]
Name: "desktopicon"; Description: "デスクトップにアイコンを作成"; Flags: unchecked

[Run]
Filename: "{app}\devman.exe"; Description: "devman を起動"; Flags: nowait postinstall skipifsilent

; Data downloaded by devman itself (SDK, JDK, logs). AVDs in ~/.android are never touched.
[UninstallDelete]
Type: filesandordirs; Name: "{localappdata}\devman"
