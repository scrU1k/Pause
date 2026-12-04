; Inno Setup script for Pause — Windows Session Snapshot
; Per-user installation (no admin rights required; avoids portable startup path fragility)

#ifndef AppVersion
  #define AppVersion "0.1.0"
#endif

[Setup]
AppId={{8D6B5F7A-9F2A-4D2B-A9E4-0E4B8E7A2001}
AppName=Pause
AppVersion={#AppVersion}
AppPublisher=U1krSh
AppPublisherURL=https://github.com/scrU1k/Pause
AppSupportURL=https://github.com/scrU1k/Pause/issues
DefaultDirName={localappdata}\Programs\Pause
DefaultGroupName=Pause
DisableProgramGroupPage=yes
PrivilegesRequired=lowest
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
LicenseFile=..\LICENSE
SetupIconFile=..\assets\pause.ico
UninstallDisplayIcon={app}\pause.exe
Compression=lzma2/ultra64
SolidCompression=yes
WizardStyle=modern
OutputBaseFilename=Pause-v{#AppVersion}-windows-x64-Setup

[Languages]
Name: "english"; MessagesFile: "compiler:Default.isl"

[Tasks]
Name: "desktopicon"; Description: "{cm:CreateDesktopIcon}"; GroupDescription: "{cm:AdditionalIcons}"; Flags: unchecked

[Files]
Source: "..\target\release\pause.exe"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\LICENSE"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\PRIVACY.md"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\TERMS.md"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\THIRD_PARTY_NOTICES.md"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\README.md"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\CHANGELOG.md"; DestDir: "{app}"; Flags: ignoreversion

[Icons]
Name: "{group}\Pause"; Filename: "{app}\pause.exe"
Name: "{group}\Uninstall Pause"; Filename: "{uninstallexe}"
Name: "{autodesktop}\Pause"; Filename: "{app}\pause.exe"; Tasks: desktopicon

[Run]
Filename: "{app}\pause.exe"; Description: "{cm:LaunchProgram,Pause}"; Flags: nowait postinstall skipifsilent
