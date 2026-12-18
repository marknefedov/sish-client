; Inno Setup 6 installer script for sish-client (Windows x64)
; Compatible with winget (InstallerType: inno) and Chocolatey silent installs:
;   Per-user (default, no UAC): sish-client-windows-x64-setup.exe /VERYSILENT /SUPPRESSMSGBOXES /NORESTART /CURRENTUSER
;   Per-machine (admin):        sish-client-windows-x64-setup.exe /VERYSILENT /SUPPRESSMSGBOXES /NORESTART /ALLUSERS

#ifndef MyAppVersion
  #define MyAppVersion "0.1.0"
#endif

#define MyAppName "sish-client"
#define MyAppPublisher "Mark Nefedov"
#define MyAppURL "https://github.com/marknefedov/sish-client"
#define MyAppExeName "sish-client.exe"

[Setup]
AppId={{8F6A52C1-4B2E-4D1A-9E3B-7C1D2E3F4A5B}
AppName={#MyAppName}
AppVersion={#MyAppVersion}
AppVerName={#MyAppName} {#MyAppVersion}
AppPublisher={#MyAppPublisher}
AppPublisherURL={#MyAppURL}
AppSupportURL={#MyAppURL}/issues
AppUpdatesURL={#MyAppURL}/releases
; Standard Windows install path:
;   Per-user:    %LOCALAPPDATA%\Programs\sish-client
;   Per-machine: C:\Program Files\sish-client
DefaultDirName={autopf}\{#MyAppName}
DefaultGroupName={#MyAppName}
DisableProgramGroupPage=yes
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
PrivilegesRequired=lowest
PrivilegesRequiredOverridesAllowed=dialog commandline
CloseApplications=force
RestartApplications=yes
SetupIconFile=..\..\assets\icon.ico
UninstallDisplayIcon={app}\icon.ico
UninstallDisplayName={#MyAppName}
OutputDir=..\..\dist
OutputBaseFilename=sish-client-windows-x64-setup
Compression=lzma2/ultra64
SolidCompression=yes
WizardStyle=modern

[Languages]
Name: "english"; MessagesFile: "compiler:Default.isl"

[Tasks]
Name: "desktopicon"; Description: "{cm:CreateDesktopIcon}"; GroupDescription: "{cm:AdditionalIcons}"; Flags: unchecked
Name: "autostart"; Description: "Launch sish-client automatically at Windows login (minimized to tray)"; GroupDescription: "Startup:"; Flags: unchecked

[Files]
Source: "..\..\target\x86_64-pc-windows-msvc\release\{#MyAppExeName}"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\..\assets\icon.ico"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\..\README.md"; DestDir: "{app}"; Flags: ignoreversion

[Icons]
Name: "{autoprograms}\{#MyAppName}"; Filename: "{app}\{#MyAppExeName}"; IconFilename: "{app}\icon.ico"
Name: "{autodesktop}\{#MyAppName}"; Filename: "{app}\{#MyAppExeName}"; IconFilename: "{app}\icon.ico"; Tasks: desktopicon

[Registry]
Root: HKCU; Subkey: "Software\Microsoft\Windows\CurrentVersion\Run"; ValueType: string; ValueName: "sish-client"; ValueData: """{app}\{#MyAppExeName}"" --minimized"; Flags: uninsdeletevalue; Tasks: autostart

[Run]
Filename: "{app}\{#MyAppExeName}"; Description: "{cm:LaunchProgram,{#StringChange(MyAppName, '&', '&&')}}"; Flags: nowait postinstall skipifsilent
Filename: "{app}\{#MyAppExeName}"; Parameters: "--minimized"; Flags: nowait runasoriginaluser skipifnotsilent; Check: IsAppUpdate

[Code]
function IsAppUpdate: Boolean;
var
  I: Integer;
begin
  Result := ExpandConstant('{param:SISHRELAUNCH|0}') = '1';
  { Older clients quit before Setup runs, so Restart Manager cannot relaunch them. }
  if not Result and (CompareText(ExtractFileName(ExpandConstant('{src}')), 'sish-client-update') = 0) then
    for I := 1 to ParamCount do
      if CompareText(ParamStr(I), '/RESTARTAPPLICATIONS') = 0 then
        Result := True;
end;
