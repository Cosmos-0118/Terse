; Inno Setup script for Terse. Built by installer/build.ps1 from a staged release folder.
; Written for Inno Setup 6.3 or later. CI installs 6.7.1 from Chocolatey; keep that pin
; (in .github/workflows) in step with this script.

#define MyAppName "Terse"
#ifndef MyAppVersion
  #define MyAppVersion "0.0.0"
#endif
#define MyAppPublisher "Cosmos-0118"
#define MyAppExeName "terse.exe"
#ifndef BuildOutput
  #define BuildOutput "..\artifacts\publish"
#endif
#ifndef WebView2Bootstrapper
  #define WebView2Bootstrapper "..\artifacts\deps\MicrosoftEdgeWebview2Setup.exe"
#endif

[Setup]
AppId={{AD18670F-A162-4F99-8F5D-A84E06C40707}
AppName={#MyAppName}
AppVersion={#MyAppVersion}
AppVerName={#MyAppName} {#MyAppVersion}
AppPublisher={#MyAppPublisher}
AppPublisherURL=https://github.com/Cosmos-0118/Terse
AppSupportURL=https://github.com/Cosmos-0118/Terse/issues
AppUpdatesURL=https://github.com/Cosmos-0118/Terse/releases
; Version resource of Setup itself so Properties > Details shows the release version.
; installer/build.ps1 enforces a three-part version; the fourth part is always 0.
VersionInfoVersion={#MyAppVersion}.0
VersionInfoProductVersion={#MyAppVersion}.0
VersionInfoTextVersion={#MyAppVersion}
VersionInfoProductTextVersion={#MyAppVersion}
VersionInfoCompany={#MyAppPublisher}
VersionInfoCopyright=Copyright (c) 2026 Dhanush S
VersionInfoProductName={#MyAppName}
VersionInfoDescription={#MyAppName} Setup
LicenseFile=..\LICENSE
DefaultDirName={autopf}\{#MyAppName}
DefaultGroupName={#MyAppName}
DisableProgramGroupPage=yes
OutputBaseFilename=Terse-Setup-{#MyAppVersion}
SetupIconFile=..\assets\icons\terse.ico
UninstallDisplayIcon={app}\{#MyAppExeName}
UninstallDisplayName={#MyAppName}
Compression=lzma2/ultra64
SolidCompression=yes
WizardStyle=modern
; Per-user install by default (no UAC prompt, like Chrome's per-user install).
; Users or admins can still choose an all-users install from the dialog or with /ALLUSERS.
PrivilegesRequired=lowest
PrivilegesRequiredOverridesAllowed=dialog commandline
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
; Windows 10 2004 or later: the oldest release the WebView2 Runtime and the Direct2D
; features Terse uses are tested on.
MinVersion=10.0.19041
; Terse holds terse.exe open; let Setup close it (Restart Manager) before replacing files.
CloseApplications=yes
RestartApplications=no

[Languages]
Name: "english"; MessagesFile: "compiler:Default.isl"

[Tasks]
Name: "desktopicon"; Description: "Create a &desktop shortcut"; GroupDescription: "Additional shortcuts:"; Flags: unchecked

[Files]
Source: "{#BuildOutput}\*"; DestDir: "{app}"; Flags: recursesubdirs ignoreversion
; Microsoft's WebView2 Runtime bootstrapper, extracted and run only when the runtime is missing.
Source: "{#WebView2Bootstrapper}"; Flags: dontcopy noencryption

[Icons]
Name: "{autoprograms}\{#MyAppName}"; Filename: "{app}\{#MyAppExeName}"; WorkingDir: "{app}"
Name: "{autodesktop}\{#MyAppName}"; Filename: "{app}\{#MyAppExeName}"; Tasks: desktopicon; WorkingDir: "{app}"

[Run]
Filename: "{app}\{#MyAppExeName}"; Description: "Launch {#MyAppName}"; Flags: postinstall skipifsilent nowait
; In-app updates (Settings > About) run Setup with /VERYSILENT /relaunch=1 after Terse closes:
; start it again, un-elevated even if Setup asked for admin rights.
Filename: "{app}\{#MyAppExeName}"; WorkingDir: "{app}"; Flags: nowait runasoriginaluser skipifnotsilent; Check: RelaunchRequested

[InstallDelete]
; Remove files from an earlier build only when the chosen folder was registered by a
; previous Terse Setup, so an unrelated folder picked by mistake is never emptied.
Type: filesandordirs; Name: "{app}\*"; Check: AppFolderIsOurs

[Code]
const
  WebView2ClientKey = 'Software\Microsoft\EdgeUpdate\Clients\{F3017226-FE2A-4295-8BDF-00C3A9A7E4C5}';

function RelaunchRequested: Boolean;
begin
  Result := ExpandConstant('{param:relaunch|0}') = '1';
end;

function RegisteredInstallFolder(const Root: Integer): string;
var
  Value: string;
begin
  Result := '';
  if RegQueryStringValue(Root, ExpandConstant('Software\Microsoft\Windows\CurrentVersion\Uninstall\{#emit SetupSetting("AppId")}_is1'), 'InstallLocation', Value) then
    Result := RemoveBackslashUnlessRoot(Value);
end;

function AppFolderIsOurs: Boolean;
var
  Folder: string;
begin
  Folder := RemoveBackslashUnlessRoot(ExpandConstant('{app}'));
  Result := FileExists(AddBackslash(Folder) + '{#MyAppExeName}') and
    ((CompareText(RegisteredInstallFolder(HKLM), Folder) = 0) or (CompareText(RegisteredInstallFolder(HKCU), Folder) = 0));
end;

// The Evergreen WebView2 Runtime registers its version under EdgeUpdate (per-machine on
// 64-bit Windows under WOW6432Node, or per-user). "0.0.0.0" or empty means not installed.
function WebView2Installed: Boolean;
var
  Version: string;
begin
  Result :=
    (RegQueryStringValue(HKLM32, WebView2ClientKey, 'pv', Version) and (Version <> '') and (Version <> '0.0.0.0')) or
    (RegQueryStringValue(HKCU, WebView2ClientKey, 'pv', Version) and (Version <> '') and (Version <> '0.0.0.0'));
end;

// Windows 11 and up-to-date Windows 10 already have the runtime. Elsewhere, run the embedded
// bootstrapper: it downloads and installs the current runtime (per-user when Setup is not
// elevated, per-machine otherwise) and keeps it updated afterwards.
procedure InstallWebView2;
var
  ResultCode: Integer;
begin
  if WebView2Installed then
    Exit;
  WizardForm.StatusLabel.Caption := 'Installing Microsoft Edge WebView2 Runtime...';
  ExtractTemporaryFile('MicrosoftEdgeWebview2Setup.exe');
  if not Exec(ExpandConstant('{tmp}\MicrosoftEdgeWebview2Setup.exe'), '/silent /install', '', SW_HIDE, ewWaitUntilTerminated, ResultCode) then
    ResultCode := -1;
  if not WebView2Installed then
    SuppressibleMsgBox(
      'Terse was installed, but the Microsoft Edge WebView2 Runtime could not be installed (code ' + IntToStr(ResultCode) + ').' + #13#10#13#10 +
      'Terse needs it to show web pages. Check your internet connection and install it from:' + #13#10 +
      'https://developer.microsoft.com/microsoft-edge/webview2/',
      mbError, MB_OK, IDOK);
end;

procedure CurStepChanged(CurStep: TSetupStep);
begin
  if CurStep = ssPostInstall then
    InstallWebView2;
end;

// Browsing data (settings, session, bookmarks, history, cookies) lives outside the install
// folder and is kept by default, so reinstalling or upgrading loses nothing.
procedure CurUninstallStepChanged(CurUninstallStep: TUninstallStep);
var
  DataDir: string;
begin
  if (CurUninstallStep = usPostUninstall) and not UninstallSilent then
  begin
    DataDir := ExpandConstant('{localappdata}\terse');
    if DirExists(DataDir) and (MsgBox(
      'Also delete your Terse browsing data (bookmarks, history, cookies, settings)?' + #13#10#13#10 +
      DataDir, mbConfirmation, MB_YESNO or MB_DEFBUTTON2) = IDYES) then
      DelTree(DataDir, True, True, True);
  end;
end;
