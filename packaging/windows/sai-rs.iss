; Windows installer for sai-rs (Inno Setup 6). Built and signed by
; .github/workflows/release.yml:
;   ISCC /DAppVersion=<version> packaging\windows\sai-rs.iss
; Installs per user (no admin prompt) into %LOCALAPPDATA%\Programs\sai-rs,
; where the in-app updater can swap the exe in place later. The zip stays
; the updater's source; this is for first installs.

#ifndef AppVersion
  #error Pass /DAppVersion=<version>
#endif

[Setup]
; Never change AppId: Windows matches upgrades and the uninstaller by it.
AppId={{AF8F7F09-00E6-44E6-A00F-DF0CB0102E43}
AppName=sai-rs
AppVersion={#AppVersion}
AppVerName=sai-rs {#AppVersion}
AppPublisher=darkharasho
AppPublisherURL=https://github.com/darkharasho/sai-rs
AppSupportURL=https://github.com/darkharasho/sai-rs/issues
AppUpdatesURL=https://github.com/darkharasho/sai-rs/releases
DefaultDirName={localappdata}\Programs\sai-rs
DisableDirPage=auto
DisableProgramGroupPage=yes
PrivilegesRequired=lowest
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
OutputDir=..\..\dist
OutputBaseFilename=sai-rs-{#AppVersion}-windows-x86_64-setup
SetupIconFile=..\..\assets\icons\sai-rs.ico
UninstallDisplayIcon={app}\sai-rs.exe
UninstallDisplayName=sai-rs
Compression=lzma2/max
SolidCompression=yes
WizardStyle=modern
; Close a running sai-rs (Restart Manager) so its exe can be replaced.
CloseApplications=yes
RestartApplications=no
VersionInfoVersion={#AppVersion}
VersionInfoProductName=sai-rs
VersionInfoCompany=darkharasho

[Tasks]
Name: "desktopicon"; Description: "{cm:CreateDesktopIcon}"; GroupDescription: "{cm:AdditionalIcons}"; Flags: unchecked

[Files]
Source: "..\..\target\release\sai-rs.exe"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\..\README.md"; DestDir: "{app}"; Flags: ignoreversion

[Icons]
Name: "{autoprograms}\sai-rs"; Filename: "{app}\sai-rs.exe"
Name: "{autodesktop}\sai-rs"; Filename: "{app}\sai-rs.exe"; Tasks: desktopicon

[Run]
Filename: "{app}\sai-rs.exe"; Description: "{cm:LaunchProgram,sai-rs}"; Flags: nowait postinstall skipifsilent

[UninstallDelete]
; What the in-app updater leaves beside the exe. Settings, chats and
; projects live in the user's data folders and are kept.
Type: files; Name: "{app}\sai-rs.exe.old"
Type: files; Name: "{app}\*.update-new"
