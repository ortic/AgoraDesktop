; Installer of Agora Desktop for Windows (Inno Setup 6.3+), built by .github/workflows/release.yml:
;   iscc /DVersion=0.3.0 /DArch=x64compatible /DSource=target\x86_64-pc-windows-msvc\release /DOutputName=AgoraDesktop-v0.3.0-windows-x64-setup installer\agora-desktop.iss
; (paths relative to the repository's root; the setup lands there)
;
; It installs for the person only (no administrator), into a folder of theirs: the app's self-update
; (crates/agora-core/src/update.rs) swaps the programs in that folder, which needs it writable. The
; self-update also sets DisplayVersion of the uninstall key below, which is named after AppId
; (update.rs has the same id). A newer installer simply installs over an older one.

#ifndef Version
  #error Give the version: /DVersion=x.y.z
#endif
#ifndef Arch
  #define Arch "x64compatible"
#endif
#ifndef Source
  ; relative to the repository's root (SourceDir)
  #define Source "target\release"
#endif
#ifndef OutputName
  #define OutputName "AgoraDesktop-setup"
#endif

[Setup]
AppId={{6F3B2A9E-4C1D-4E8B-9A27-5D0C8E1F7B34}
AppName=Agora Desktop
AppVersion={#Version}
AppVerName=Agora Desktop {#Version}
AppPublisher=Ortic
AppPublisherURL=https://github.com/ortic/AgoraDesktop
AppUpdatesURL=https://github.com/ortic/AgoraDesktop/releases
; without the version, which the self-update would leave behind
UninstallDisplayName=Agora Desktop
UninstallDisplayIcon={app}\agora-desktop.exe
SetupIconFile=crates\agora-desktop\assets\icon.ico
VersionInfoVersion={#Version}
PrivilegesRequired=lowest
DefaultDirName={localappdata}\Programs\Agora Desktop
DisableDirPage=auto
DisableProgramGroupPage=yes
ArchitecturesAllowed={#Arch}
ArchitecturesInstallIn64BitMode={#Arch}
; a running app (or agora-agent) is closed for the files to be replaced
CloseApplications=yes
RestartApplications=no
WizardStyle=modern
Compression=lzma2/max
SolidCompression=yes
SourceDir=..
OutputDir=.
OutputBaseFilename={#OutputName}

[Tasks]
Name: "desktopicon"; Description: "{cm:CreateDesktopIcon}"; GroupDescription: "{cm:AdditionalIcons}"; Flags: unchecked

[Files]
Source: "{#Source}\agora-desktop.exe"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#Source}\agora-agent.exe"; DestDir: "{app}"; Flags: ignoreversion
Source: "README.md"; DestDir: "{app}"; Flags: ignoreversion
Source: "LICENSE-MIT"; DestDir: "{app}"; Flags: ignoreversion
Source: "LICENSE-APACHE"; DestDir: "{app}"; Flags: ignoreversion

[Icons]
Name: "{autoprograms}\Agora Desktop"; Filename: "{app}\agora-desktop.exe"
Name: "{autodesktop}\Agora Desktop"; Filename: "{app}\agora-desktop.exe"; Tasks: desktopicon

[Run]
Filename: "{app}\agora-desktop.exe"; Description: "{cm:LaunchProgram,Agora Desktop}"; Flags: nowait postinstall skipifsilent

; what a self-update leaves (the programs before it, an interrupted download)
[InstallDelete]
Type: files; Name: "{app}\*.old"
Type: files; Name: "{app}\*.new"

[UninstallDelete]
Type: files; Name: "{app}\*.old"
Type: files; Name: "{app}\*.new"
