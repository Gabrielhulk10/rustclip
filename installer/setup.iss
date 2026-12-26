; The installer. Do not compile it by hand: build.py passes the name, the version and the folders.
;
; It installs for the current user only, so Windows never asks for an administrator password.
; Installing over an older version updates it. For automatic updates later: the same file, run with
; /VERYSILENT /SUPPRESSMSGBOXES /NORESTART, closes the app and replaces it without questions.

#define Engine "clip-engine.exe"
#define Window "clip-ui.exe"

[Setup]
; Tells Windows that two versions are the same program. Never change it, not even with a new name.
AppId={{7C1B6E0A-3D52-4B0E-9A57-51C0E4A9D3F6}
AppName={#AppName}
AppVersion={#AppVersion}
AppVerName={#AppName} {#AppVersion}
AppPublisher={#AppName}
AppPublisherURL={#Source}
AppSupportURL={#Source}/issues
VersionInfoVersion={#AppVersion}
VersionInfoDescription={#AppName} Setup
DefaultDirName={autopf}\{#AppName}
PrivilegesRequired=lowest
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
; Windows 10 version 2004: the first one that can record the sound of a single program.
MinVersion=10.0.19041
DisableProgramGroupPage=yes
DisableDirPage=yes
DisableReadyPage=yes
SetupIconFile=app.ico
UninstallDisplayIcon={app}\app.ico
WizardStyle=modern dynamic
OutputDir={#Output}
OutputBaseFilename={#AppName}-Setup-{#AppVersion}
; Under 10 MB, so that it can be sent on Discord.
Compression=lzma2/ultra
SolidCompression=yes
; The app is closed by the code below, and started again by the last page.
RestartApplications=no

[Languages]
; The first one is used when the language of Windows is neither.
Name: "en"; MessagesFile: "compiler:Default.isl"
Name: "it"; MessagesFile: "compiler:Languages\Italian.isl"

[Messages]
en.FinishedLabel=[name] stays near the clock. While you play, Alt+C saves the last minute. You can change it in the settings.
it.FinishedLabel=[name] resta vicino all'orologio. Mentre giochi, Alt+C salva l'ultimo minuto. Puoi cambiarlo nelle impostazioni.

[CustomMessages]
en.NoMedia=Windows is missing its media components, and {#AppName} cannot record without them.%n%nIf you have an "N" edition of Windows, add "Media Feature Pack" in Settings, Optional features, restart the PC, then open this file again.
it.NoMedia=In questo Windows mancano i componenti multimediali, e senza {#AppName} non può registrare.%n%nSe hai un'edizione "N" di Windows, aggiungi "Media Feature Pack" da Impostazioni, Funzionalità facoltative, riavvia il PC, poi riapri questo file.
en.EngineOpen={#AppName} is still running. Close it with "Esci" in its menu, near the clock, then try again.
it.EngineOpen={#AppName} è ancora in funzione. Chiudilo con "Esci" dal suo menu, vicino all'orologio, poi riprova.
en.WindowOpen=The window of {#AppName} is still open. Close it, then choose Retry.
it.WindowOpen=La finestra di {#AppName} è ancora aperta. Chiudila, poi scegli Riprova.

[Tasks]
Name: "desktop"; Description: "{cm:CreateDesktopIcon}"

[Files]
Source: "{#Programs}\{#Engine}"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#Programs}\{#Window}"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#Programs}\clip-export.exe"; DestDir: "{app}"; Flags: ignoreversion
Source: "app.ico"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\LICENSE"; DestDir: "{app}"; DestName: "LICENSE.txt"; Flags: ignoreversion
Source: "..\NOTICE.md"; DestDir: "{app}"; DestName: "NOTICE.txt"; Flags: ignoreversion
Source: "{#Output}\THIRD-PARTY.txt"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#Output}\SOURCE.txt"; DestDir: "{app}"; Flags: ignoreversion

[Icons]
Name: "{autoprograms}\{#AppName}"; Filename: "{app}\{#Engine}"; Parameters: "--open"; IconFilename: "{app}\app.ico"
Name: "{autodesktop}\{#AppName}"; Filename: "{app}\{#Engine}"; Parameters: "--open"; IconFilename: "{app}\app.ico"; Tasks: desktop

[Run]
Filename: "{app}\{#Engine}"; Parameters: "--open"; Description: "{cm:LaunchProgram,{#AppName}}"; Flags: nowait postinstall skipifsilent

[UninstallRun]
; Takes back the changes to the games' settings and the start with Windows.
Filename: "{app}\{#Engine}"; Parameters: "--uninstall"; RunOnceId: "Undo"

[UninstallDelete]
; Only what the app can make again. Clips, library and settings always stay.
Type: filesandordirs; Name: "{localappdata}\{#AppName}\replay"
Type: filesandordirs; Name: "{localappdata}\{#AppName}\copies"

[Code]
{ Asks the engine that is running to close, and waits. "Engine" may be another copy of the same program. }
function QuitEngine(Engine: String): Boolean;
var
  Code: Integer;
begin
  Result := Exec(Engine, '--quit', '', SW_HIDE, ewWaitUntilTerminated, Code) and (Code = 0);
end;

{ Windows does not let anybody write to a program that is running. }
function InUse(Name: String): Boolean;
var
  Path: String;
  F: TFileStream;
begin
  Result := False;
  Path := ExpandConstant('{app}\') + Name;
  if not FileExists(Path) then
    exit;
  try
    F := TFileStream.Create(Path, fmOpenReadWrite);
    F.Free;
  except
    Result := True;
  end;
end;

{ The window closes by itself a moment after the engine, unless something is open in the editor. }
function WindowCloses: Boolean;
var
  Tries: Integer;
begin
  Tries := 0;
  while InUse('{#Window}') and (Tries < 25) do
  begin
    Sleep(200);
    Tries := Tries + 1;
  end;
  Result := not InUse('{#Window}');
end;

function InitializeSetup: Boolean;
begin
  { The programs do not even start without it. }
  Result := FileExists(ExpandConstant('{sys}\mfplat.dll'));
  if not Result then
    SuppressibleMsgBox(CustomMessage('NoMedia'), mbError, MB_OK, IDOK);
end;

function PrepareToInstall(var NeedsRestart: Boolean): String;
begin
  Result := '';
  { The new engine closes the old one, whatever its version and its folder. }
  ExtractTemporaryFile('{#Engine}');
  if not QuitEngine(ExpandConstant('{tmp}\{#Engine}')) then
    Result := CustomMessage('EngineOpen')
  else
    { A window that stays open is left to Setup, which asks before closing it. }
    WindowCloses;
end;

function InitializeUninstall: Boolean;
begin
  Result := True;
  if not FileExists(ExpandConstant('{app}\{#Engine}')) then
    exit;
  while Result and not QuitEngine(ExpandConstant('{app}\{#Engine}')) do
    Result := SuppressibleMsgBox(CustomMessage('EngineOpen'), mbError, MB_RETRYCANCEL, IDCANCEL) = IDRETRY;
  while Result and not WindowCloses do
    Result := SuppressibleMsgBox(CustomMessage('WindowOpen'), mbError, MB_RETRYCANCEL, IDCANCEL) = IDRETRY;
end;
