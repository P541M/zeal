; Installer of Zeal for one user, without administrator rights.
; Built by packaging\windows\build.ps1, which passes AppVersion and SourceExe.

#ifndef AppVersion
  #error Pass /DAppVersion=x.y.z
#endif
#ifndef SourceExe
  #error Pass /DSourceExe=path\to\zeal.exe
#endif

[Setup]
; Never change the AppId: it is how an update finds the installed copy.
AppId={{8E1C4B57-3A6F-4D2B-9C1E-5F7A0D4B2E96}
AppName=Zeal
AppVersion={#AppVersion}
AppPublisher=Zeal contributors
AppPublisherURL=https://github.com/P541M/zeal
PrivilegesRequired=lowest
DefaultDirName={localappdata}\Programs\Zeal
DisableProgramGroupPage=yes
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
MinVersion=10.0
ChangesEnvironment=yes
SetupIconFile=..\..\assets\brand\zeal.ico
UninstallDisplayIcon={app}\zeal.exe
OutputBaseFilename=zeal-{#AppVersion}-setup
Compression=lzma2
SolidCompression=yes
WizardStyle=modern

[Tasks]
Name: "addtopath"; Description: "Add Zeal to the PATH of my user, to run zeal in a terminal"

[Files]
Source: "{#SourceExe}"; DestDir: "{app}"; DestName: "zeal.exe"; Flags: ignoreversion

[Icons]
Name: "{autoprograms}\Zeal"; Filename: "{app}\zeal.exe"; Parameters: "gui --launcher"

[UninstallDelete]
; Left behind by `zeal update` and package-manager tracking.
Type: files; Name: "{app}\zeal.exe.old-*"
Type: files; Name: "{app}\.zeal-update-*.tmp"
Type: files; Name: "{app}\zeal-update.lock"
Type: files; Name: "{app}\.install-source"

[Messages]
FinishedLabel=Zeal is installed. Your settings, sessions and keys are kept when you uninstall it: settings in .config\zeal and sessions in .local\state\zeal in your user folder, keys in the Windows Credential Manager.
FinishedLabelNoIcons=Zeal is installed. Your settings, sessions and keys are kept when you uninstall it: settings in .config\zeal and sessions in .local\state\zeal in your user folder, keys in the Windows Credential Manager.
UninstalledAll=%1 was removed. Your settings, sessions and keys were kept: settings in .config\zeal and sessions in .local\state\zeal in your user folder, keys in the Windows Credential Manager.

[Code]
const
  EnvironmentKey = 'Environment';
  MarkerKey = 'Software\Zeal';
  MarkerValue = 'AddedToPath';
  InstallSourceFile = '.install-source';
  BusyExitCode = 3;

{ Stops the daemon of the installed program. False if it keeps running. }
function StopDaemon(): Boolean;
var
  Exe: String;
  Code: Integer;
begin
  Result := True;
  Exe := ExpandConstant('{app}\zeal.exe');
  if not FileExists(Exe) then
    exit;
  { A program that cannot start has no daemon to stop. The command ends by itself. }
  if not Exec(Exe, 'daemon stop', '', SW_HIDE, ewWaitUntilTerminated, Code) then
    exit;
  if Code = 0 then
    exit;
  if Code = BusyExitCode then
  begin
    Result := False;
    if SuppressibleMsgBox('Zeal is still working. Stop it now? Running turns, tasks and terminals are interrupted.',
      mbConfirmation, MB_YESNO, IDNO) = IDYES then
      Result := Exec(Exe, 'daemon stop --force', '', SW_HIDE, ewWaitUntilTerminated, Code) and (Code = 0);
  end
  else
    Result := SuppressibleMsgBox('Zeal could not be stopped. Continue anyway?',
      mbConfirmation, MB_YESNO, IDNO) = IDYES;
end;

function PrepareToInstall(var NeedsRestart: Boolean): String;
begin
  Result := '';
  if not StopDaemon() then
    Result := 'Zeal is still running. Close it, or run "zeal daemon stop", and try again.';
end;

function InitializeUninstall(): Boolean;
begin
  Result := StopDaemon();
end;

procedure AddToPath(Dir: String);
var
  Path: String;
begin
  Path := '';
  { A value that cannot be read must not be replaced. }
  if RegValueExists(HKCU, EnvironmentKey, 'Path') and
    not RegQueryStringValue(HKCU, EnvironmentKey, 'Path', Path) then
    exit;
  if Pos(';' + Uppercase(Dir) + ';', ';' + Uppercase(Path) + ';') > 0 then
    exit;
  if (Path <> '') and (Path[Length(Path)] <> ';') then
    Path := Path + ';';
  if RegWriteExpandStringValue(HKCU, EnvironmentKey, 'Path', Path + Dir) then
    RegWriteDWordValue(HKCU, MarkerKey, MarkerValue, 1);
end;

{ Removes the entry only if this installer added it. }
procedure RemoveFromPath(Dir: String);
var
  Path, Wrapped: String;
  Start: Integer;
begin
  if not RegValueExists(HKCU, MarkerKey, MarkerValue) then
    exit;
  if RegQueryStringValue(HKCU, EnvironmentKey, 'Path', Path) then
  begin
    Wrapped := ';' + Path + ';';
    Start := Pos(';' + Uppercase(Dir) + ';', Uppercase(Wrapped));
    if Start > 0 then
    begin
      Delete(Wrapped, Start, Length(Dir) + 1);
      Path := Copy(Wrapped, 2, Length(Wrapped) - 2);
      RegWriteExpandStringValue(HKCU, EnvironmentKey, 'Path', Path);
    end;
  end;
  RegDeleteValue(HKCU, MarkerKey, MarkerValue);
  RegDeleteKeyIfEmpty(HKCU, MarkerKey);
end;

{ Checks that an /INSTALLSOURCE= value is a simple lowercase identifier. }
function IsValidInstallSource(Source: String): Boolean;
var
  I: Integer;
  Ch: Char;
begin
  Result := (Length(Source) > 0) and (Length(Source) <= 32);
  if not Result then
    exit;
  for I := 1 to Length(Source) do
  begin
    Ch := Source[I];
    if not (((Ch >= 'a') and (Ch <= 'z')) or ((Ch >= '0') and (Ch <= '9')) or (Ch = '-') or (Ch = '_')) then
    begin
      Result := False;
      exit;
    end;
  end;
end;

{ Persists the install source next to zeal.exe so `zeal update` avoids fighting package managers.
  Explicit /INSTALLSOURCE=<source> overrides any existing value; otherwise fresh installs default
  to `manual` and upgrades preserve the existing marker. }
procedure WriteInstallSource();
var
  MarkerPath, Requested: String;
  Marker: AnsiString;
begin
  MarkerPath := ExpandConstant('{app}\' + InstallSourceFile);
  Requested := Trim(Lowercase(ExpandConstant('{param:INSTALLSOURCE|}')));
  if (Requested <> '') and IsValidInstallSource(Requested) then
  begin
    Marker := AnsiString(Requested) + #10;
    SaveStringToFile(MarkerPath, Marker, False);
    exit;
  end;
  if not FileExists(MarkerPath) then
  begin
    Marker := 'manual' + #10;
    SaveStringToFile(MarkerPath, Marker, False);
  end;
end;

procedure CurStepChanged(CurStep: TSetupStep);
begin
  if CurStep = ssPostInstall then
  begin
    WriteInstallSource();
    if WizardIsTaskSelected('addtopath') then
      AddToPath(ExpandConstant('{app}'));
  end;
end;

procedure CurUninstallStepChanged(CurUninstallStep: TUninstallStep);
begin
  if CurUninstallStep = usPostUninstall then
    RemoveFromPath(ExpandConstant('{app}'));
end;
