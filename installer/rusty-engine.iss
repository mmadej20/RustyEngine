; RustyEngine — Windows Installer Script (Inno Setup 6)
; Builds RustyEngine-<version>-win-x64-setup.exe with EN / PL / UK UI,
; optional autostart, optional official PawnIO driver install, and clean upgrades.

#ifndef AppVersion
  #define AppVersion "2.0.0"
#endif

#ifndef StageDir
  #define StageDir "..\publish\stage"
#endif

#ifndef OutDir
  #define OutDir "..\publish\dist"
#endif

[Setup]
AppId={{8E9D5B42-4A2F-4F87-9D6E-2D57F2A4C901}
AppName=RustyEngine
AppVersion={#AppVersion}
AppVerName=RustyEngine {#AppVersion}
AppPublisher=mmadej20
AppPublisherURL=https://github.com/mmadej20/RustyEngine
AppSupportURL=https://github.com/mmadej20/RustyEngine/issues
AppUpdatesURL=https://github.com/mmadej20/RustyEngine/releases
DefaultDirName={autopf}\RustyEngine
DefaultGroupName=RustyEngine
AllowNoIcons=yes
LicenseFile=..\LICENSE.txt
OutputDir={#OutDir}
OutputBaseFilename=RustyEngine-{#AppVersion}-win-x64-setup
SetupIconFile=..\assets\app-icon.ico
UninstallDisplayIcon={app}\RustyEngine.exe
Compression=lzma2/ultra64
SolidCompression=yes
WizardStyle=modern
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
PrivilegesRequired=lowest
PrivilegesRequiredOverridesAllowed=dialog
AppMutex=Local\RustyEngine
CloseApplications=yes
RestartApplications=no

[Languages]
Name: "english"; MessagesFile: "compiler:Default.isl"
Name: "polish"; MessagesFile: "compiler:Languages\Polish.isl"
Name: "ukrainian"; MessagesFile: "compiler:Languages\Ukrainian.isl"

[CustomMessages]
english.TaskAutostart=Start RustyEngine automatically with Windows (minimized to tray)
polish.TaskAutostart=Uruchamiaj RustyEngine automatycznie z Windows (w zasobniku)
ukrainian.TaskAutostart=Запускати RustyEngine автоматично з Windows (у треї)

english.TaskPawnIo=Install PawnIO driver (optional — enables CPU temperature, power & fan sensors)
polish.TaskPawnIo=Zainstaluj sterownik PawnIO (opcjonalnie — temperatury i moc CPU oraz wentylatory)
ukrainian.TaskPawnIo=Встановити драйвер PawnIO (необов'язково — температура, потужність CPU та вентилятори)

english.TaskDesktopIcon=Create a desktop shortcut
polish.TaskDesktopIcon=Utwórz skrót na pulpicie
ukrainian.TaskDesktopIcon=Створити ярлик на робочому столі

english.LaunchAfterInstall=Launch RustyEngine now
polish.LaunchAfterInstall=Uruchom RustyEngine teraz
ukrainian.LaunchAfterInstall=Запустити RustyEngine зараз

[Tasks]
Name: "autostart"; Description: "{cm:TaskAutostart}"; GroupDescription: "{cm:AdditionalIcons}"
Name: "desktopicon"; Description: "{cm:TaskDesktopIcon}"; GroupDescription: "{cm:AdditionalIcons}"; Flags: unchecked
Name: "pawnio"; Description: "{cm:TaskPawnIo}"; GroupDescription: "Optional Hardware Driver"; Check: NeedsPawnIo

[Files]
Source: "{#StageDir}\RustyEngine.exe"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#StageDir}\rusty-engine-probe.exe"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#StageDir}\LICENSE.txt"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#StageDir}\THIRD_PARTY_NOTICES.md"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#StageDir}\PawnIO_setup.exe"; DestDir: "{app}"; Flags: ignoreversion; Check: FileExists(ExpandConstant('{#StageDir}\PawnIO_setup.exe'))
Source: "{#StageDir}\PawnIO-NOTICE.txt"; DestDir: "{app}"; Flags: ignoreversion; Check: FileExists(ExpandConstant('{#StageDir}\PawnIO-NOTICE.txt'))

[Icons]
Name: "{group}\RustyEngine"; Filename: "{app}\RustyEngine.exe"
Name: "{group}\{cm:UninstallProgram,RustyEngine}"; Filename: "{uninstallexe}"
Name: "{autodesktop}\RustyEngine"; Filename: "{app}\RustyEngine.exe"; Tasks: desktopicon

[Registry]
; Clean up legacy SteelSeriesEngine.ResourceMonitor startup entry during migration
Root: HKCU; Subkey: "Software\Microsoft\Windows\CurrentVersion\Run"; ValueName: "SteelSeriesEngine.ResourceMonitor"; Flags: deletevalue
Root: HKCU; Subkey: "Software\Microsoft\Windows\CurrentVersion\Run"; ValueName: "SteelSeries.SysMonitor"; Flags: deletevalue
; Register RustyEngine autostart when selected
Root: HKCU; Subkey: "Software\Microsoft\Windows\CurrentVersion\Run"; ValueType: string; ValueName: "RustyEngine"; ValueData: """{app}\RustyEngine.exe"" --minimized"; Flags: uninsdeletevalue; Tasks: autostart

[Run]
Filename: "{app}\PawnIO_setup.exe"; Description: "{cm:TaskPawnIo}"; StatusMsg: "Installing PawnIO driver..."; Flags: shellexec waituntilterminated; Tasks: pawnio
Filename: "{app}\RustyEngine.exe"; Description: "{cm:LaunchAfterInstall}"; Flags: nowait postinstall skipifsilent

[Code]
function NeedsPawnIo(): Boolean;
begin
  Result := not RegKeyExists(HKLM, 'SOFTWARE\Microsoft\Windows\CurrentVersion\Uninstall\PawnIO');
end;
