; Progression Updater installer for Windows (Inno Setup 6). Built by package.ps1,
; which passes /DVersion. Per-user, no admin rights; run it again to update.

#ifndef Version
  #define Version "0.0"
#endif

[Setup]
AppId={{6E0C4F7B-2F55-4C1B-9B8E-5A1D4B7C0F21}
AppName=Progression Updater
AppVersion={#Version}
AppPublisher=Gerard L.
DefaultDirName={localappdata}\Programs\Progression Updater
DefaultGroupName=Progression Updater
DisableProgramGroupPage=yes
DisableDirPage=yes
PrivilegesRequired=lowest
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
MinVersion=10.0
SetupIconFile=assets\progressionupdticon.ico
UninstallDisplayIcon={app}\progressionupdt.exe
OutputDir=dist
OutputBaseFilename=progressionupdt-{#Version}-windows-x86_64-setup
Compression=lzma2
SolidCompression=yes
CloseApplications=yes

[Files]
Source: "target\release\progressionupdt.exe"; DestDir: "{app}"; Flags: ignoreversion

[Icons]
Name: "{userprograms}\Progression Updater"; Filename: "{app}\progressionupdt.exe"
Name: "{userdesktop}\Progression Updater"; Filename: "{app}\progressionupdt.exe"; Tasks: desktopicon

[Tasks]
Name: "desktopicon"; Description: "Create a desktop shortcut"; Flags: unchecked

[Run]
Filename: "{app}\progressionupdt.exe"; Description: "Open Progression Updater"; Flags: nowait postinstall skipifsilent
