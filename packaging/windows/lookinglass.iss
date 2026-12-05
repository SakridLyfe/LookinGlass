; LookinGlass installer for Windows (Inno Setup 6). Build it with
; packaging\windows\build.ps1, which builds the normal (stable) app first
; and passes the version. The first page offers:
;   Standard  per-user install (no admin prompt) in
;             %LOCALAPPDATA%\Programs\LookinGlass, Start-menu entry,
;             uninstaller in Settings > Apps, settings in %APPDATA%.
;   Portable  just the program in a folder of your choice plus a
;             LookinGlass-data folder that holds all its settings; no
;             shortcuts, uninstaller or registry entries.
; All-users install (Program Files): run the setup with /ALLUSERS.
; Unattended: /VERYSILENT installs Standard; add /PORTABLE=1 for Portable
; (with /DIR="..." for where).

#ifndef AppVersion
  #define AppVersion "0.0.0"
#endif
#define Repo "..\.."

[Setup]
AppId={{EECCECEA-D691-4217-953E-66D4377AA72C}
AppName=LookinGlass
AppVersion={#AppVersion}
AppVerName=LookinGlass {#AppVersion}
AppPublisher=LookinGlass
AppPublisherURL=https://github.com/SakridLyfe/LookinGlass
AppSupportURL=https://github.com/SakridLyfe/LookinGlass/issues
VersionInfoVersion={#AppVersion}
DefaultDirName={code:DefaultDir}
DisableDirPage=no
DisableProgramGroupPage=yes
PrivilegesRequired=lowest
PrivilegesRequiredOverridesAllowed=commandline
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
MinVersion=10.0
OutputDir={#Repo}\target\dist
OutputBaseFilename=LookinGlass-{#AppVersion}-setup
SetupIconFile=lookinglass.ico
UninstallDisplayIcon={app}\lookinglass.exe
UninstallDisplayName=LookinGlass
Uninstallable=not IsPortable
CreateUninstallRegKey=not IsPortable
CloseApplications=yes
Compression=lzma2/max
SolidCompression=yes
WizardStyle=modern

[Tasks]
Name: desktopicon; Description: "Create a &desktop shortcut"; Flags: unchecked; Check: not IsPortable

[Files]
Source: "{#Repo}\target\stable\release\lookinglass.exe"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#Repo}\LICENSE-MIT"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#Repo}\LICENSE-APACHE"; DestDir: "{app}"; Flags: ignoreversion
Source: "portable-data-readme.txt"; DestDir: "{app}\LookinGlass-data"; DestName: "README.txt"; Flags: ignoreversion onlyifdoesntexist; Check: IsPortable

[Icons]
Name: "{autoprograms}\LookinGlass"; Filename: "{app}\lookinglass.exe"; Check: not IsPortable
Name: "{autodesktop}\LookinGlass"; Filename: "{app}\lookinglass.exe"; Tasks: desktopicon

[Run]
Filename: "{app}\lookinglass.exe"; Description: "Start LookinGlass now"; Flags: nowait postinstall skipifsilent

[Code]
var
  ModePage: TInputOptionWizardPage;
  Portable: Boolean;

function IsPortable: Boolean;
begin
  Result := Portable;
end;

function InitializeSetup: Boolean;
begin
  Portable := ExpandConstant('{param:PORTABLE|0}') = '1';
  Result := True;
end;

function DefaultDir(Param: String): String;
begin
  if Portable then
    Result := ExpandConstant('{userdesktop}\LookinGlass Portable')
  else
    Result := ExpandConstant('{autopf}\LookinGlass');
end;

procedure InitializeWizard;
begin
  ModePage := CreateInputOptionPage(wpWelcome,
    'Installation type', 'How do you want to install LookinGlass?',
    'Both run the same program. Close Elgato''s 4K Capture Utility and OBS before using it: on Windows only one app at a time can use the capture card.',
    True, False);
  ModePage.Add('Standard: Start-menu entry and uninstaller; settings are kept in your user profile.');
  ModePage.Add('Portable: one folder you can put anywhere, e.g. a USB stick. Settings stay in that folder, and nothing else is written to this PC.');
  if Portable then
    ModePage.SelectedValueIndex := 1
  else
    ModePage.SelectedValueIndex := 0;
end;

function NextButtonClick(CurPageID: Integer): Boolean;
begin
  Result := True;
  if CurPageID = ModePage.ID then
  begin
    // Suggest the matching folder only when the choice changed, so a
    // folder from /DIR= or a previous install is kept.
    if Portable <> (ModePage.SelectedValueIndex = 1) then
    begin
      Portable := ModePage.SelectedValueIndex = 1;
      WizardForm.DirEdit.Text := DefaultDir('');
    end;
  end;
end;

procedure CurPageChanged(CurPageID: Integer);
begin
  // The capture card's driver can't come with this installer.
  if (CurPageID = wpFinished) and
     not FileExists(ExpandConstant('{sys}\drivers\SC0710.X64.SYS')) then
    WizardForm.FinishedLabel.Caption := WizardForm.FinishedLabel.Caption + #13#10#13#10 +
      'Note: the Elgato 4K60 Pro MK.2 driver isn''t installed. Get it from elgato.com > Downloads ' +
      '(4K Capture Utility), unless you use a different capture card.';
end;

procedure CurUninstallStepChanged(CurUninstallStep: TUninstallStep);
begin
  if (CurUninstallStep = usPostUninstall) and not UninstallSilent then
    if MsgBox('Also delete LookinGlass''s settings, logs and downloaded shaders?' + #13#10 +
              '(The testing build''s folders are left alone.)',
              mbConfirmation, MB_YESNO or MB_DEFBUTTON2) = IDYES then
    begin
      DelTree(ExpandConstant('{userappdata}\LookinGlass'), True, True, True);
      DelTree(ExpandConstant('{localappdata}\LookinGlass'), True, True, True);
    end;
end;
