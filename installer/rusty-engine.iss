; RustyEngine — Windows Installer Script (Inno Setup 6)
; Builds RustyEngine-<version>-win-x64-setup.exe with EN / PL / UK UI,
; optional autostart, optional official PawnIO driver install, and clean upgrades.

#ifndef AppVersion
  #define AppVersion "2.1.0"
#endif

#ifndef StageDir
  #define StageDir AddBackslash(SourcePath) + "..\publish\stage"
#endif

#ifndef OutDir
  #define OutDir AddBackslash(SourcePath) + "..\publish\dist"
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
PrivilegesRequiredOverridesAllowed=dialog commandline
CloseApplications=yes
RestartApplications=no

[Languages]
Name: "english"; MessagesFile: "compiler:Default.isl"
Name: "polish"; MessagesFile: "compiler:Languages\Polish.isl"
Name: "ukrainian"; MessagesFile: "compiler:Languages\Ukrainian.isl"

[CustomMessages]
english.GroupAutostart=Windows Startup:
polish.GroupAutostart=Autostart systemu Windows:
ukrainian.GroupAutostart=Автозапуск Windows:

english.TaskAutostartGroup=Start RustyEngine automatically with Windows (minimized to tray)
polish.TaskAutostartGroup=Uruchamiaj RustyEngine automatycznie z Windows (w zasobniku)
ukrainian.TaskAutostartGroup=Запускати RustyEngine автоматично з Windows (у треї)

english.TaskAutostart=Standard user (HKCU Run)
polish.TaskAutostart=Zwykły użytkownik (HKCU Run)
ukrainian.TaskAutostart=Звичайний користувач (HKCU Run)

english.TaskAutostartAdmin=As Administrator via Task Scheduler (no UAC prompt, full CPU sensors)
polish.TaskAutostartAdmin=Jako Administrator przez Harmonogram Zadań (bez UAC, pełne sensory CPU)
ukrainian.TaskAutostartAdmin=Як Адміністратор через Планувальник завдань (без UAC, повні сенсори CPU)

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
Name: "autostart"; Description: "{cm:TaskAutostartGroup}"; GroupDescription: "{cm:GroupAutostart}"; Check: not IsInAppUpdate
Name: "autostart\standard"; Description: "{cm:TaskAutostart}"; GroupDescription: "{cm:GroupAutostart}"; Flags: exclusive; Check: not IsInAppUpdate
Name: "autostart\admin"; Description: "{cm:TaskAutostartAdmin}"; GroupDescription: "{cm:GroupAutostart}"; Flags: exclusive unchecked; Check: IsAdminInstallMode and (not IsInAppUpdate)
Name: "desktopicon"; Description: "{cm:TaskDesktopIcon}"; GroupDescription: "{cm:AdditionalIcons}"; Flags: unchecked; Check: not IsInAppUpdate
#if FileExists(StageDir + "\PawnIO_setup.exe")
Name: "pawnio"; Description: "{cm:TaskPawnIo}"; GroupDescription: "Optional Hardware Driver"; Check: NeedsPawnIo and (not IsInAppUpdate)
#endif

[Files]
Source: "{#StageDir}\RustyEngine.exe"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#StageDir}\rusty-engine-probe.exe"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#StageDir}\LICENSE.txt"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#StageDir}\THIRD_PARTY_NOTICES.md"; DestDir: "{app}"; Flags: ignoreversion
#if FileExists(StageDir + "\PawnIO_setup.exe")
Source: "{#StageDir}\PawnIO_setup.exe"; DestDir: "{app}"; Flags: ignoreversion
#endif
#if FileExists(StageDir + "\PawnIO-NOTICE.txt")
Source: "{#StageDir}\PawnIO-NOTICE.txt"; DestDir: "{app}"; Flags: ignoreversion
#endif
#if FileExists(StageDir + "\pawnio\AMDFamily17.bin")
Source: "{#StageDir}\pawnio\AMDFamily17.bin"; DestDir: "{app}\pawnio"; Flags: ignoreversion
#endif
#if FileExists(StageDir + "\pawnio\COPYING.txt")
Source: "{#StageDir}\pawnio\COPYING.txt"; DestDir: "{app}\pawnio"; Flags: ignoreversion
#endif

[Icons]
Name: "{group}\RustyEngine"; Filename: "{app}\RustyEngine.exe"
Name: "{group}\{cm:UninstallProgram,RustyEngine}"; Filename: "{uninstallexe}"
Name: "{autodesktop}\RustyEngine"; Filename: "{app}\RustyEngine.exe"; Tasks: desktopicon; Check: not IsInAppUpdate

[Registry]
; Clean up legacy SteelSeriesEngine.ResourceMonitor startup entry during migration
Root: HKCU; Subkey: "Software\Microsoft\Windows\CurrentVersion\Run"; ValueName: "SteelSeriesEngine.ResourceMonitor"; Flags: deletevalue
Root: HKCU; Subkey: "Software\Microsoft\Windows\CurrentVersion\Run"; ValueName: "SteelSeries.SysMonitor"; Flags: deletevalue
; Register RustyEngine standard autostart when selected (skipped during silent in-app update to preserve user Settings)
Root: HKCU; Subkey: "Software\Microsoft\Windows\CurrentVersion\Run"; ValueType: string; ValueName: "RustyEngine"; ValueData: """{app}\RustyEngine.exe"" --minimized"; Flags: uninsdeletevalue; Tasks: autostart\standard; Check: not IsInAppUpdate

[Run]
Filename: "{app}\RustyEngine.exe"; Parameters: "--install-elevated-task"; Flags: runhidden waituntilterminated; Tasks: autostart\admin; Check: not IsInAppUpdate
#if FileExists(StageDir + "\PawnIO_setup.exe")
Filename: "{app}\PawnIO_setup.exe"; Description: "{cm:TaskPawnIo}"; StatusMsg: "Installing PawnIO driver..."; Flags: shellexec waituntilterminated; Tasks: pawnio; Check: not IsInAppUpdate
#endif
Filename: "{app}\RustyEngine.exe"; Description: "{cm:LaunchAfterInstall}"; Flags: nowait postinstall skipifsilent
Filename: "{app}\RustyEngine.exe"; Parameters: "--minimized"; Flags: nowait runasoriginaluser; Check: ShouldRelaunchUser
Filename: "{app}\RustyEngine.exe"; Parameters: "--minimized"; Flags: nowait; Check: ShouldRelaunchElevated

[UninstallRun]
Filename: "schtasks.exe"; Parameters: "/Delete /TN ""RustyEngine"" /F"; Flags: runhidden waituntilterminated; RunOnceId: "RemoveRustyEngineTask"

[Code]
function NeedsPawnIo(): Boolean;
begin
  Result := not RegKeyExists(HKLM, 'SOFTWARE\Microsoft\Windows\CurrentVersion\Uninstall\PawnIO');
end;

function HasCmdFlag(const Flag: String): Boolean;
var
  I: Integer;
begin
  Result := False;
  for I := 1 to ParamCount do
  begin
    if CompareText(ParamStr(I), Flag) = 0 then
    begin
      Result := True;
      Exit;
    end;
  end;
end;

function ShouldRelaunchUser(): Boolean;
begin
  Result := HasCmdFlag('/RELAUNCHAFTERUPDATE');
end;

function ShouldRelaunchElevated(): Boolean;
begin
  Result := HasCmdFlag('/RELAUNCHELEVATED');
end;

function IsInAppUpdate(): Boolean;
begin
  Result := ShouldRelaunchUser() or ShouldRelaunchElevated();
end;

function InitializeSetup(): Boolean;
var
  WaitedMs: Integer;
begin
  Result := True;
  if IsInAppUpdate() then
  begin
    WaitedMs := 0;
    while CheckForMutexes('Local\RustyEngine') and (WaitedMs < 25000) do
    begin
      Sleep(100);
      WaitedMs := WaitedMs + 100;
    end;
    if CheckForMutexes('Local\RustyEngine') then
    begin
      Result := False;
      Exit;
    end;
    Sleep(300);
  end
  else
  begin
    while CheckForMutexes('Local\RustyEngine') do
    begin
      if WizardSilent() then
      begin
        Result := False;
        Exit;
      end;
      if MsgBox(
        FmtMessage(SetupMessage(msgSetupAppRunningError), ['RustyEngine']),
        mbError,
        MB_RETRYCANCEL
      ) = IDCANCEL then
      begin
        Result := False;
        Exit;
      end;
    end;
  end;
end;

function InitializeUninstall(): Boolean;
begin
  Result := True;
  while CheckForMutexes('Local\RustyEngine') do
  begin
    if UninstallSilent() then
    begin
      Result := False;
      Exit;
    end;
    if MsgBox(
      FmtMessage(SetupMessage(msgUninstallAppRunningError), ['RustyEngine']),
      mbError,
      MB_RETRYCANCEL
    ) = IDCANCEL then
    begin
      Result := False;
      Exit;
    end;
  end;
end;
