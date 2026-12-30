; ISCC /DAppVersion=0.1.0 /DBinDir=target\release installer\yoink.iss
#ifndef AppVersion
  #error pass /DAppVersion=x.y.z
#endif
#ifndef BinDir
  #define BinDir "target\release"
#endif
#define Repo "https://github.com/nagaoo0/yoink"

[Setup]
AppId={{D02B7465-B81D-4BBB-A815-0F7CFC48CF5E}
AppName=Yoink
AppVersion={#AppVersion}
AppPublisher=Mihajlo Ciric
AppPublisherURL=https://mihajlociric.com
AppSupportURL={#Repo}
AppUpdatesURL={#Repo}
AppCopyright=Copyright (C) 2026 Mihajlo Ciric
PrivilegesRequired=lowest
DefaultDirName={autopf}\Yoink
DisableDirPage=yes
DisableProgramGroupPage=yes
SetupArchitecture=x64
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
MinVersion=10.0.17763
; yoink is asked to quit in the code below, never killed
CloseApplications=no
RestartApplications=no
SourceDir=..
InfoBeforeFile=NOTICE
SetupIconFile=assets\yoink.ico
UninstallDisplayIcon={app}\yoink.exe
WizardStyle=modern
Compression=lzma2
; wide enough to find that the two programs hold the same search model
LZMADictionarySize=262144
SolidCompression=yes
OutputDir=target\installer
OutputBaseFilename=Yoink-{#AppVersion}-setup

[Tasks]
Name: desktopicon; Description: "{cm:CreateDesktopIcon}"; Flags: unchecked

[Files]
Source: "{#BinDir}\yoink.exe"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#BinDir}\yoink-cli.exe"; DestDir: "{app}"; Flags: ignoreversion
Source: "LICENSE"; DestDir: "{app}"
Source: "NOTICE"; DestDir: "{app}"
Source: "THIRD-PARTY-NOTICES.txt"; DestDir: "{app}"
Source: "ABOUT.txt"; DestDir: "{app}"
Source: "README.md"; DestDir: "{app}"
Source: "scripts\*.txt"; DestDir: "{app}\scripts"
Source: "scripts\tag_library.py"; DestDir: "{app}\scripts"

[Icons]
Name: "{autoprograms}\Yoink"; Filename: "{app}\yoink.exe"
Name: "{autodesktop}\Yoink"; Filename: "{app}\yoink.exe"; Tasks: desktopicon

[Run]
Filename: "{app}\yoink.exe"; Description: "Open Yoink"; Flags: postinstall nowait skipifsilent
Filename: "{app}\yoink.exe"; Flags: nowait; Check: IsUpdate

[UninstallDelete]
Type: files; Name: "{app}\yoink-cli.exe.old*"
Type: filesandordirs; Name: "{%TEMP}\yoink-blender-bridge"
Type: filesandordirs; Name: "{%TEMP}\yoink-update"

[Code]
const
  EVENT_MODIFY_STATE = $0002;
  StillOpen = 'Yoink is still running. Quit it from its icon in the tray, then try again.';

function OpenEvent(Access: LongWord; Inherit: BOOL; Name: String): THandle;
  external 'OpenEventW@kernel32.dll stdcall';
function SetEvent(Event: THandle): BOOL;
  external 'SetEvent@kernel32.dll stdcall';
function CloseHandle(Handle: THandle): BOOL;
  external 'CloseHandle@kernel32.dll stdcall';

// a running program cannot be opened for writing
function Locked(Path: String): Boolean;
var
  Stream: TFileStream;
begin
  Result := False;
  if FileExists(Path) then
    try
      Stream := TFileStream.Create(Path, fmOpenReadWrite or fmShareDenyNone);
      Stream.Free;
    except
      Result := True;
    end;
end;

// helper processes run yoink.exe too, so wait until the file is free
function CloseYoink: Boolean;
var
  Path, Name: String;
  Event: THandle;
  Tries: Integer;
begin
  Path := ExpandConstant('{app}\yoink.exe');
  // the same name as in src/tray.rs
  Name := Path;
  StringChangeEx(Name, '\', '/', True);
  Name := 'Local\yoink-quit ' + Lowercase(Name);
  Tries := 0;
  while Locked(Path) and (Tries < 60) do
  begin
    Event := OpenEvent(EVENT_MODIFY_STATE, False, Name);
    if Event <> 0 then
    begin
      SetEvent(Event);
      CloseHandle(Event);
    end;
    Sleep(500);
    Tries := Tries + 1;
  end;
  Result := not Locked(Path);
end;

// a coding agent may be running yoink-cli. it can be renamed while it runs
procedure MoveCliAside;
var
  Path: String;
begin
  Path := ExpandConstant('{app}\yoink-cli.exe');
  if Locked(Path) then
    RenameFile(Path, Path + '.old' + GetDateTimeString('yyyymmddhhnnss', #0, #0));
end;

function PrepareToInstall(var NeedsRestart: Boolean): String;
begin
  Result := '';
  if CloseYoink then
    MoveCliAside
  else
    Result := StillOpen;
end;

procedure CurStepChanged(CurStep: TSetupStep);
begin
  if CurStep = ssPostInstall then
    DelTree(ExpandConstant('{app}\yoink-cli.exe.old*'), False, True, False);
end;

// yoink passes /UPDATE when it starts the installer itself
function IsUpdate: Boolean;
var
  I: Integer;
begin
  Result := False;
  for I := 1 to ParamCount do
    if CompareText(ParamStr(I), '/UPDATE') = 0 then
      Result := True;
end;

function InitializeUninstall: Boolean;
begin
  Result := CloseYoink;
  if not Result then
    SuppressibleMsgBox(StillOpen, mbError, MB_OK, IDOK);
end;

procedure RemoveBlenderBridge;
var
  Root: String;
  Version: TFindRec;
begin
  Root := ExpandConstant('{userappdata}\Blender Foundation\Blender\');
  if FindFirst(Root + '*', Version) then
    try
      repeat
        if (Version.Attributes and FILE_ATTRIBUTE_DIRECTORY <> 0) and (Version.Name <> '.') and (Version.Name <> '..') then
          DeleteFile(Root + Version.Name + '\scripts\startup\yoink_bridge.py');
      until not FindNext(Version);
    finally
      FindClose(Version);
    end;
end;

procedure CurUninstallStepChanged(CurUninstallStep: TUninstallStep);
var
  Data: String;
begin
  if CurUninstallStep = usUninstall then
  begin
    MoveCliAside;
    RemoveBlenderBridge;
  end;
  // the data folder, not {app}, which is Programs\Yoink beside it
  Data := ExpandConstant('{localappdata}\Yoink');
  if (CurUninstallStep = usPostUninstall) and DirExists(Data) and not UninstallSilent then
    if SuppressibleMsgBox('Also delete your Yoink tags, ratings, collections, settings and thumbnails? Your own files are not touched.',
      mbConfirmation, MB_YESNO or MB_DEFBUTTON2, IDNO) = IDYES then
      DelTree(Data, True, True, True);
end;
