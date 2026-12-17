; RTools Windows Installer Script (Inno Setup 6)
; Build example:
;   iscc /DAppVersion=0.1.0 /DExePath=..\target\release\RTools.exe /DIconFile=..\dist\RTools.ico packaging\rtools.iss

#ifndef AppVersion
  #define AppVersion "0.1.0"
#endif

#ifndef ExePath
  #define ExePath "..\target\release\RTools.exe"
#endif

#ifndef OutputDir
  #define OutputDir "..\dist"
#endif

#ifndef OutputBaseFilename
  #define OutputBaseFilename "RTools-v" + AppVersion + "-windows-x64-setup"
#endif

[Setup]
AppId={{7D5B4B3E-2F1A-4D8C-9A6E-8C2F1E4B9D01}
AppName=RTools
AppVersion={#AppVersion}
AppVerName=RTools {#AppVersion}
AppPublisher=kevinh458
AppPublisherURL=https://github.com/kevinh458/rtools
AppSupportURL=https://github.com/kevinh458/rtools/issues
AppUpdatesURL=https://github.com/kevinh458/rtools/releases
DefaultDirName={autopf}\RTools
DefaultGroupName=RTools
DisableProgramGroupPage=yes
; Per-user install by default (no UAC admin prompt required, same as VS Code)
PrivilegesRequired=lowest
PrivilegesRequiredOverridesAllowed=dialog
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
OutputDir={#OutputDir}
OutputBaseFilename={#OutputBaseFilename}
Compression=lzma2/ultra64
SolidCompression=yes
WizardStyle=modern
UninstallDisplayIcon={app}\RTools.exe
CloseApplications=force
RestartApplications=no
#ifdef IconFile
SetupIconFile={#IconFile}
#endif

[Languages]
Name: "english"; MessagesFile: "compiler:Default.isl"

[Tasks]
Name: "desktopicon"; Description: "Create a desktop shortcut / 创建桌面快捷方式"; GroupDescription: "Additional tasks / 附加选项:"
Name: "autostart"; Description: "Launch RTools automatically at Windows startup / 开机自动启动 RTools"; GroupDescription: "Additional tasks / 附加选项:"

[Files]
Source: "{#ExePath}"; DestDir: "{app}"; Flags: ignoreversion

[Icons]
Name: "{autoprograms}\RTools"; Filename: "{app}\RTools.exe"
Name: "{autodesktop}\RTools"; Filename: "{app}\RTools.exe"; Tasks: desktopicon

[Registry]
Root: HKCU; Subkey: "Software\Microsoft\Windows\CurrentVersion\Run"; ValueType: string; ValueName: "RTools"; ValueData: """{app}\RTools.exe"""; Tasks: autostart; Flags: uninsdeletevalue

[Run]
Filename: "{app}\RTools.exe"; Description: "Launch RTools now / 立即启动 RTools"; Flags: nowait postinstall skipifsilent

[Code]
function PrepareToInstall(var NeedsRestart: Boolean): String;
var
  ResultCode: Integer;
begin
  // Ensure any running tray instance of RTools is closed cleanly before overwriting RTools.exe
  Exec('taskkill.exe', '/F /IM RTools.exe', '', SW_HIDE, ewWaitUntilTerminated, ResultCode);
  Sleep(250);
  Result := '';
end;
