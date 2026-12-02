; The installer for Windows (Inno Setup 7). dev/release/build-release.ps1
; builds it and hands over the values below with /D:
;   AppVersion    the version from Cargo.toml (1.0.0)
;   NumVersion    the same as four numbers, for the file's properties (1.0.0.0)
;   SourceApp     imapbro-app.exe, signed
;   SourceCli     imapbro.exe, signed
;   NoticesFile   THIRD-PARTY-NOTICES.txt (dev/notices.py)
;   OutputDir     where the installer is written
;   LicenseFile   (optional) the licence: a page that must be accepted
;                 before installing, and LICENSE.txt beside the program.
;                 English in every language of the wizard.
; The installer and the uninstaller are signed through the SignTool
; "imapbrosign" (dev/release/sign.ps1), which the build script defines
; with /S.
;
; Installed per user, without an administrator, into
; %LOCALAPPDATA%\Programs\ImapBro. Uninstalling leaves the settings and
; every archive where they are.
;
; Languages: English, Croatian (Croatian.isl, a changed copy of the
; unofficial translation, see README.md) and German, by the language of
; Windows; the wizard asks only when Windows is in none of them.
;
; /DTestInstall: an installation for trying the installer out. Its own
; AppId and directory, no shortcuts, no signature, "Start" unticked, so it
; never mixes with a real one.

#ifndef AppVersion
  #error AppVersion is not set (run dev/release/build-release.ps1)
#endif
#ifndef NumVersion
  #error NumVersion is not set
#endif
#ifndef SourceApp
  #error SourceApp is not set
#endif
#ifndef SourceCli
  #error SourceCli is not set
#endif
#ifndef OutputDir
  #error OutputDir is not set
#endif
#ifndef NoticesFile
  #error NoticesFile is not set
#endif

#define AppName "ImapBro"
#define Publisher "Sve je dobro j.d.o.o."
#define Copyright "© 2026 Sve je dobro j.d.o.o."
#define Icon "..\..\crates\imapbro-app\assets\icon\imapbro.ico"
#define AppExe "imapbro-app.exe"
#define CliExe "imapbro.exe"

[Setup]
; The AppId never changes: Windows knows an upgrade by it.
#ifdef TestInstall
AppId={{FEBED300-B870-469A-92D3-89FE57EE966B}
#else
AppId={{ABE0EF28-AC2B-4768-AC84-C183A19989F3}
#endif
AppName={#AppName}
AppVersion={#AppVersion}
AppVerName={#AppName} {#AppVersion}
AppPublisher={#Publisher}
AppCopyright={#Copyright}
VersionInfoVersion={#NumVersion}
VersionInfoProductVersion={#NumVersion}
VersionInfoProductTextVersion={#AppVersion}
VersionInfoTextVersion={#AppVersion}
VersionInfoCompany={#Publisher}
VersionInfoCopyright={#Copyright}
VersionInfoDescription={#AppName} Setup
VersionInfoProductName={#AppName}
PrivilegesRequired=lowest
PrivilegesRequiredOverridesAllowed=
#ifdef TestInstall
DefaultDirName={autopf}\{#AppName} (test installation)
#else
DefaultDirName={autopf}\{#AppName}
#endif
DisableDirPage=yes
DisableWelcomePage=no
AlwaysShowDirOnReadyPage=yes
DefaultGroupName={#AppName}
DisableProgramGroupPage=yes
OutputDir={#OutputDir}
#ifdef TestInstall
OutputBaseFilename=imapbro-{#AppVersion}-setup-test
#else
OutputBaseFilename=imapbro-{#AppVersion}-setup
#endif
SetupIconFile={#Icon}
UninstallDisplayIcon={app}\{#AppExe}
UninstallDisplayName={#AppName} {#AppVersion}
WizardStyle=modern dynamic
; The wizard's pictures are drawn by dev/release/wizard.py from the app's
; mark, one for each scaling from 100 to 250 per cent. They are the app's
; blue, in the light and the dark wizard alike.
WizardImageFile=wizard\large-100.png,wizard\large-125.png,wizard\large-150.png,wizard\large-175.png,wizard\large-200.png,wizard\large-225.png,wizard\large-250.png
WizardImageFileDynamicDark=wizard\large-100.png,wizard\large-125.png,wizard\large-150.png,wizard\large-175.png,wizard\large-200.png,wizard\large-225.png,wizard\large-250.png
WizardSmallImageFile=wizard\small-100.png,wizard\small-125.png,wizard\small-150.png,wizard\small-175.png,wizard\small-200.png,wizard\small-225.png,wizard\small-250.png
WizardSmallImageFileDynamicDark=wizard\small-100.png,wizard\small-125.png,wizard\small-150.png,wizard\small-175.png,wizard\small-200.png,wizard\small-225.png,wizard\small-250.png
Compression=lzma2/max
SolidCompression=yes
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
MinVersion=10.0.17763
; A running ImapBro is closed through the Restart Manager and is not
; started again by the installer.
CloseApplications=yes
RestartApplications=no
#ifndef TestInstall
SignTool=imapbrosign
SignedUninstaller=yes
#endif
ShowLanguageDialog=auto
#ifdef LicenseFile
LicenseFile={#LicenseFile}
#endif
LanguageDetectionMethod=uilanguage

[Languages]
Name: "english"; MessagesFile: "compiler:Default.isl"
Name: "croatian"; MessagesFile: "Croatian.isl"
Name: "german"; MessagesFile: "compiler:Languages\German.isl"

[Messages]
; The version in the wizard's title bar (%1 is AppName).
english.SetupWindowTitle=Setup - %1 {#AppVersion}
croatian.SetupWindowTitle=Instalacija – %1 {#AppVersion}
german.SetupWindowTitle=Setup - %1 {#AppVersion}

[Tasks]
Name: "desktopicon"; Description: "{cm:CreateDesktopIcon}"; GroupDescription: "{cm:AdditionalIcons}"; Flags: unchecked

[Files]
Source: "{#SourceApp}"; DestDir: "{app}"; DestName: "{#AppExe}"; Flags: ignoreversion
; The command line, for scripts and scheduled tasks.
Source: "{#SourceCli}"; DestDir: "{app}"; DestName: "{#CliExe}"; Flags: ignoreversion
; The licences of the software of others.
Source: "{#NoticesFile}"; DestDir: "{app}"; DestName: "THIRD-PARTY-NOTICES.txt"; Flags: ignoreversion
#ifdef LicenseFile
; The licence the user accepted in the wizard.
Source: "{#LicenseFile}"; DestDir: "{app}"; DestName: "LICENSE.txt"; Flags: ignoreversion
#endif

#ifndef TestInstall
[Icons]
Name: "{autoprograms}\{#AppName}"; Filename: "{app}\{#AppExe}"
Name: "{autodesktop}\{#AppName}"; Filename: "{app}\{#AppExe}"; Tasks: desktopicon
#endif

[Registry]
; "Start with Windows" on the app's settings screen writes this value; it
; goes when the program does. Setup itself never creates it.
Root: HKCU; Subkey: "Software\Microsoft\Windows\CurrentVersion\Run"; ValueType: none; ValueName: "{#AppName}"; Flags: dontcreatekey uninsdeletevalue

[Run]
#ifdef TestInstall
Filename: "{app}\{#AppExe}"; Description: "{cm:LaunchProgram,{#AppName}}"; Flags: nowait postinstall skipifsilent unchecked
#else
Filename: "{app}\{#AppExe}"; Description: "{cm:LaunchProgram,{#AppName}}"; Flags: nowait postinstall skipifsilent
#endif
