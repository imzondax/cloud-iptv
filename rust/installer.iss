; The Rust build's installer. Compile through build_installer.bat, which
; builds the app and passes the version from ../pubspec.yaml.
;
; Its own AppId and folder, so it installs beside the Flutter app rather than
; over it. Both read the same sources and settings.
#ifndef AppVersion
  #define AppVersion "1.0.0"
#endif

[Setup]
AppId={{B3D6A0F4-5C2E-4E87-9B1A-7D4F2C8E6A53}
AppName=Cloud IPTV (Rust preview)
AppVersion={#AppVersion}
AppPublisher=Cloud IPTV
DefaultDirName={autopf}\Cloud IPTV Rust
DefaultGroupName=Cloud IPTV
DisableProgramGroupPage=yes
OutputDir=..\build\installer
OutputBaseFilename=CloudIPTV_Rust_Setup
SetupIconFile=..\windows\runner\resources\app_icon.ico
WizardSmallImageFile=..\windows\runner\resources\installer_small.bmp
UninstallDisplayName=Cloud IPTV (Rust preview)
UninstallDisplayIcon={app}\app_icon.ico
Compression=lzma2
SolidCompression=yes
WizardStyle=modern
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible

[Files]
Source: "target\release\cloud-iptv.exe"; DestDir: "{app}"; Flags: ignoreversion
Source: "target\release\libmpv-2.dll"; DestDir: "{app}"; Flags: ignoreversion
Source: "target\release\msvcp140.dll"; DestDir: "{app}"; Flags: ignoreversion
Source: "target\release\vcruntime140.dll"; DestDir: "{app}"; Flags: ignoreversion
Source: "target\release\vcruntime140_1.dll"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\windows\runner\resources\app_icon.ico"; DestDir: "{app}"; Flags: ignoreversion

[Icons]
Name: "{group}\Cloud IPTV (Rust preview)"; Filename: "{app}\cloud-iptv.exe"; IconFilename: "{app}\app_icon.ico"
Name: "{autodesktop}\Cloud IPTV (Rust preview)"; Filename: "{app}\cloud-iptv.exe"; IconFilename: "{app}\app_icon.ico"

[Run]
Filename: "{app}\cloud-iptv.exe"; Description: "Launch Cloud IPTV"; Flags: nowait postinstall skipifsilent
