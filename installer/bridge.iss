; bridge.iss -- Cardboard++ Setup (bridge only, fixed location).
;
; Tiny installer: downloads bridge-files.zip (exe + sidecar + models +
; embedded Python) from the latest GitHub release, extracts it to {app}.
; Uninstall removes the shortcuts, firewall rules, unpacked bridge files,
; and the SteamVR driver directory.
; Built by scripts\compile-installer.ps1:
;   ISCC.exe bridge.iss /DAppVersion=<cargo> /DOutputDir=<abs>
; BridgeFilesUrl has a sane default so the script also compiles by hand.

#ifndef AppVersion
  #define AppVersion "0.1.0"
#endif
#ifndef OutputDir
  #define OutputDir "dist"
#endif
#ifndef BridgeFilesUrl
  #define BridgeFilesUrl "https://github.com/gabrielbosse1/cardboardplusplus/releases/latest/download/bridge-files.zip"
#endif

[Setup]
AppId={{D800F60D-7D20-46CF-9C23-2BD37AF7D650}
AppName=Cardboard++
AppVersion={#AppVersion}
AppVerName=Cardboard++
AppPublisher=Cardboard++
AppPublisherURL=https://github.com/gabrielbosse1/cardboardplusplus
DefaultDirName={autopf}\CardboardPlusPlus
DefaultGroupName=Cardboard++
DisableDirPage=yes
PrivilegesRequired=admin
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
MinVersion=10.0
LicenseFile=..\LICENSE
Compression=lzma2/max
SolidCompression=yes
OutputDir={#OutputDir}
OutputBaseFilename=CardboardPlusPlus-Setup-{#AppVersion}
WizardStyle=modern
SetupIconFile=..\bridge\crates\cardboard-bridge\ui\icons\app.ico
UninstallDisplayIcon={app}\cardboard-bridge-svc.exe

[Icons]
Name: "{group}\Cardboard++"; Filename: "{app}\cardboard-bridge-svc.exe"; IconFilename: "{app}\cardboard-bridge-svc.exe"
Name: "{userdesktop}\Cardboard++"; Filename: "{app}\cardboard-bridge-svc.exe"; IconFilename: "{app}\cardboard-bridge-svc.exe"; Tasks: desktopicon

[Tasks]
Name: desktopicon; Description: "Create a &desktop icon"; Flags: unchecked

[Run]
Filename: "powershell"; Parameters: "-NoProfile -ExecutionPolicy Bypass -Command ""Expand-Archive -LiteralPath '{tmp}\bridge-files.zip' -DestinationPath '{app}' -Force"""; StatusMsg: "Unpacking bridge files..."; Flags: runhidden; Check: ZipDownloaded
Filename: "netsh"; Parameters: "advfirewall firewall add rule name=""Cardboard++ UDP 42070"" dir=in action=allow protocol=UDP localport=42070"; Flags: runhidden; Check: not FirewallRuleExists('Cardboard++ UDP 42070')
Filename: "netsh"; Parameters: "advfirewall firewall add rule name=""Cardboard++ UDP 42071"" dir=in action=allow protocol=UDP localport=42071"; Flags: runhidden; Check: not FirewallRuleExists('Cardboard++ UDP 42071')
Filename: "netsh"; Parameters: "advfirewall firewall add rule name=""Cardboard++ UDP 42072"" dir=in action=allow protocol=UDP localport=42072"; Flags: runhidden; Check: not FirewallRuleExists('Cardboard++ UDP 42072')
Filename: "netsh"; Parameters: "advfirewall firewall add rule name=""Cardboard++ UDP 42077"" dir=in action=allow protocol=UDP localport=42077"; Flags: runhidden; Check: not FirewallRuleExists('Cardboard++ UDP 42077')
Filename: "{app}\cardboard-bridge-svc.exe"; Description: "Launch Cardboard++"; Flags: nowait postinstall skipifsilent; Check: SvcInstalled

[UninstallRun]
Filename: "netsh"; Parameters: "advfirewall firewall delete rule name=""Cardboard++ UDP 42070"""; Flags: runhidden
Filename: "netsh"; Parameters: "advfirewall firewall delete rule name=""Cardboard++ UDP 42071"""; Flags: runhidden
Filename: "netsh"; Parameters: "advfirewall firewall delete rule name=""Cardboard++ UDP 42072"""; Flags: runhidden
Filename: "netsh"; Parameters: "advfirewall firewall delete rule name=""Cardboard++ UDP 42077"""; Flags: runhidden
Filename: "netsh"; Parameters: "advfirewall firewall delete rule name=""Cardboard++ Bridge UDP 42071"""; Flags: runhidden
Filename: "netsh"; Parameters: "advfirewall firewall delete rule name=""Cardboard++ Bridge UDP 42072"""; Flags: runhidden

; Bridge files are unpacked by Expand-Archive in [Run], not tracked as
; [Files], so the uninstaller deletes them explicitly. {app} itself goes
; away automatically once empty.
[UninstallDelete]
Type: files; Name: "{app}\*"
Type: filesandordirs; Name: "{app}\models"
Type: filesandordirs; Name: "{app}\__pycache__"

[Code]
var
  DownloadPage: TDownloadWizardPage;

function OnDownloadProgress(const Url, FileName: String; const Progress, ProgressMax: Int64): Boolean;
begin
  Result := True;
end;

procedure InitializeWizard;
begin
  DownloadPage := CreateDownloadPage(SetupMessage(msgWizardPreparing), SetupMessage(msgPreparingDesc), @OnDownloadProgress);
  DownloadPage.ShowBaseNameInsteadOfUrl := True;
end;

function NextButtonClick(CurPageID: Integer): Boolean;
begin
  if CurPageID = wpReady then begin
    DownloadPage.Clear;
    DownloadPage.Add('{#BridgeFilesUrl}', 'bridge-files.zip', '');
    DownloadPage.Show;
    try
      try
        DownloadPage.Download;
        Result := True;
      except
        if DownloadPage.AbortedByUser then
          Log('Bridge download aborted by user.')
        else
          SuppressibleMsgBox(AddPeriod(GetExceptionMessage) + ' Check the connection and run Setup again.', mbCriticalError, MB_OK, IDOK);
        Result := False;
      end;
    finally
      DownloadPage.Hide;
    end;
  end else
    Result := True;
end;

function ZipDownloaded: Boolean;
begin
  Result := FileExists(ExpandConstant('{tmp}\bridge-files.zip'));
end;

function SvcInstalled: Boolean;
begin
  Result := FileExists(ExpandConstant('{app}\cardboard-bridge-svc.exe'));
end;

function FirewallRuleExists(RuleName: String): Boolean;
var
  ResultCode: Integer;
begin
  Exec('netsh', 'advfirewall firewall show rule name="' + RuleName + '"', '', SW_HIDE, ewWaitUntilTerminated, ResultCode);
  Result := ResultCode = 0;
end;

// Returns the first double-quoted string at/after `fromPos` in `s`.
// `endPos` receives the offset just past the closing quote (for scanning on).
function QuotedAt(const s: String; fromPos: Integer; var value: String;
  var endPos: Integer): Boolean;
var
  p1, p2: Integer;
begin
  Result := False;
  p1 := Pos('"', Copy(s, fromPos, 999999999));
  if p1 = 0 then Exit;
  p1 := fromPos + p1 - 1;          // position of opening quote
  p2 := Pos('"', Copy(s, p1 + 1, 999999999));
  if p2 = 0 then Exit;
  p2 := p1 + p2;                   // position of closing quote
  value := Copy(s, p1 + 1, p2 - p1 - 1);
  endPos := p2 + 1;
  Result := True;
end;

// JSON string bodies escape backslashes ("C:\\Program Files") -- unescape.
function UnescapePath(const s: String): String;
var
  T: String;
begin
  T := s;
  while Pos('\\', T) > 0 do
    StringChangeEx(T, '\\', '\', True);
  Result := T;
end;

// True when Root already appears as a line of List (newline-separated).
function RootListContains(const List, Root: String): Boolean;
var
  Remaining, Line: String;
begin
  Result := False;
  if (List = '') or (Root = '') then Exit;
  Remaining := List + #13#10;
  while Remaining <> '' do begin
    Line := Remaining;
    if Pos(#13#10, Line) > 0 then
      Line := Copy(Line, 1, Pos(#13#10, Line) - 1);
    if Line = Root then begin
      Result := True;
      Exit;
    end;
    if Pos(#13#10, Remaining) = 0 then
      Remaining := ''
    else
      Remaining := Copy(Remaining, Pos(#13#10, Remaining) + 2, 999999999);
  end;
end;

// Appends Root as a new line of List when non-empty and not already present.
procedure RootListAdd(var List: String; const Root: String);
begin
  if (Root = '') or RootListContains(List, Root) then Exit;
  if List = '' then
    List := Root
  else
    List := List + #13#10 + Root;
end;

// First SteamVR runtime root recorded in <Steam>\config\openvrpaths.vrpath,
// or '' when the file/key is missing. SteamVR's own record is the most
// authoritative location (the runtime can move without Steam moving).
function OpenVrRuntime(const SteamRoot: String): String;
var
  raw: AnsiString;
  s, value: String;
  p, brack, nextP: Integer;
begin
  Result := '';
  // LoadStringFromFile's var param is AnsiString (exact type required).
  if not LoadStringFromFile(SteamRoot + '\config\openvrpaths.vrpath', raw) then
    Exit;
  s := raw;
  p := Pos('"runtime"', s);
  if p = 0 then Exit;
  brack := Pos('[', Copy(s, p, 999999999));
  if brack = 0 then Exit;
  p := p + brack;
  if QuotedAt(s, p, value, nextP) then
    Result := UnescapePath(value);
end;

// #13#10-joined list of <lib>\steamapps\common\SteamVR candidates from
// <Steam>\steamapps\libraryfolders.vdf (Steam libraries on other drives),
// or '' when the file has no path entries.
function LibrarySteamVrs(const SteamRoot: String): String;
var
  raw: AnsiString;
  vdf, value: String;
  p, nextP: Integer;
begin
  Result := '';
  // LoadStringFromFile's var param is AnsiString (exact type required).
  if not LoadStringFromFile(SteamRoot + '\steamapps\libraryfolders.vdf', raw) then
    Exit;
  vdf := raw;
  p := 1;
  // Walk every quoted string; a "path" key is followed by its value.
  while QuotedAt(vdf, p, value, nextP) do begin
    p := nextP;
    if value = 'path' then begin
      if QuotedAt(vdf, p, value, nextP) then begin
        p := nextP;
        if Result <> '' then Result := Result + #13#10;
        // VDF escapes backslashes the same way JSON does.
        Result := Result + UnescapePath(value) + '\steamapps\common\SteamVR';
      end;
    end;
  end;
end;

procedure RemoveSteamVRDriver;
var
  Roots, Remaining, Line, SteamPath, DriverDir: String;
  Libs, LibLine: String;
begin
  // Uninstall must find the driver wherever Steam/SteamVR actually lives:
  // per-user HKCU SteamPath (the common modern install), SteamVR's own
  // openvrpaths.vrpath record, extra libraryfolders.vdf drives, then the
  // historical HKLM/PF32 fallbacks. Roots is a newline-separated list --
  // RootListAdd dedups and bounds growth by construction.
  Roots := '';
  if RegQueryStringValue(HKCU, 'Software\Valve\Steam', 'SteamPath', SteamPath) then
    RootListAdd(Roots, SteamPath);
  if RegQueryStringValue(HKLM, 'SOFTWARE\WOW6432Node\Valve\Steam', 'InstallPath', SteamPath) then
    RootListAdd(Roots, SteamPath);
  if RegQueryStringValue(HKLM, 'SOFTWARE\Valve\Steam', 'InstallPath', SteamPath) then
    RootListAdd(Roots, SteamPath);
  RootListAdd(Roots, ExpandConstant('{pf32}\Steam'));
  // First pass: expand each Steam root into its runtime/library candidates.
  Remaining := Roots;
  while Remaining <> '' do begin
    Line := Remaining;
    if Pos(#13#10, Line) > 0 then
      Line := Copy(Line, 1, Pos(#13#10, Line) - 1);
    RootListAdd(Roots, OpenVrRuntime(Line));
    // LibrarySteamVrs returns several lines; append them one by one.
    Libs := LibrarySteamVrs(Line);
    while Libs <> '' do begin
      LibLine := Libs;
      if Pos(#13#10, LibLine) > 0 then
        LibLine := Copy(LibLine, 1, Pos(#13#10, LibLine) - 1);
      RootListAdd(Roots, LibLine);
      if Pos(#13#10, Libs) = 0 then
        Libs := ''
      else
        Libs := Copy(Libs, Pos(#13#10, Libs) + 2, 999999999);
    end;
    if Pos(#13#10, Remaining) = 0 then
      Remaining := ''
    else
      Remaining := Copy(Remaining, Pos(#13#10, Remaining) + 2, 999999999);
  end;
  // Second pass: delete the driver slot under every candidate root.
  Remaining := Roots;
  while Remaining <> '' do begin
    Line := Remaining;
    if Pos(#13#10, Line) > 0 then
      Line := Copy(Line, 1, Pos(#13#10, Line) - 1);
    DriverDir := Line + '\steamapps\common\SteamVR\drivers\cardboardplusplus';
    if DirExists(DriverDir) then
      DelTree(DriverDir, True, True, True);
    // openvrpaths candidates point at SteamVR itself, not a Steam root.
    DriverDir := Line + '\drivers\cardboardplusplus';
    if DirExists(DriverDir) then
      DelTree(DriverDir, True, True, True);
    if Pos(#13#10, Remaining) = 0 then
      Remaining := ''
    else
      Remaining := Copy(Remaining, Pos(#13#10, Remaining) + 2, 999999999);
  end;
end;

procedure CurUninstallStepChanged(CurUninstallStep: TUninstallStep);
begin
  if CurUninstallStep = usPostUninstall then
    RemoveSteamVRDriver;
end;
