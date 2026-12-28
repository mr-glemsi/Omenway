; Omenway Inno Setup 6 Installer Script
; Supports silent updates (/SILENT), UAC-free elevated Task Scheduler startup,
; and safe BIOS Auto-Fan handback before upgrade or uninstall.

#define MyAppName "Omenway"
#define MyAppVersion "0.1.0"
#define MyAppPublisher "mr-glemsi"
#define MyAppURL "https://github.com/mr-glemsi/Omenway"
#define MyAppExeName "omenway.exe"

[Setup]
AppId={{8D4F6E2A-9B3C-4E11-A8C4-5F3B7D2E9A01}
AppName={#MyAppName}
AppVersion={#MyAppVersion}
AppPublisher={#MyAppPublisher}
AppPublisherURL={#MyAppURL}
AppSupportURL={#MyAppURL}/issues
AppUpdatesURL={#MyAppURL}/releases
DefaultDirName={autopf}\{#MyAppName}
DefaultGroupName={#MyAppName}
LicenseFile=..\LICENSE
SetupIconFile=..\assets\omenway.ico
OutputDir=..\dist
OutputBaseFilename=Omenway-Setup-{#MyAppVersion}
Compression=lzma2/ultra64
SolidCompression=yes
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
PrivilegesRequired=admin
WizardStyle=modern
CloseApplications=force
RestartApplications=yes
UninstallDisplayIcon={app}\{#MyAppExeName}

[Languages]
Name: "english"; MessagesFile: "compiler:Default.isl"
Name: "turkish"; MessagesFile: "compiler:Languages\Turkish.isl"
Name: "german"; MessagesFile: "compiler:Languages\German.isl"
Name: "french"; MessagesFile: "compiler:Languages\French.isl"
Name: "spanish"; MessagesFile: "compiler:Languages\Spanish.isl"
Name: "russian"; MessagesFile: "compiler:Languages\Russian.isl"
Name: "portuguese"; MessagesFile: "compiler:Languages\Portuguese.isl"

[Tasks]
Name: "desktopicon"; Description: "{cm:CreateDesktopIcon}"; GroupDescription: "{cm:AdditionalIcons}"; Flags: unchecked
Name: "startuptask"; Description: "Start automatically with Windows via Task Scheduler (Administrator permission is required for HP BIOS hardware control)"; GroupDescription: "Startup:"

[Files]
Source: "..\target\release\{#MyAppExeName}"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\LICENSE"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\README.md"; DestDir: "{app}"; Flags: ignoreversion

[Icons]
Name: "{group}\{#MyAppName}"; Filename: "{app}\{#MyAppExeName}"
Name: "{group}\Uninstall {#MyAppName}"; Filename: "{uninstallexe}"
Name: "{autodesktop}\{#MyAppName}"; Filename: "{app}\{#MyAppExeName}"; Tasks: desktopicon

[Run]
; Register UAC-free elevated Task Scheduler logon task (battery-safe, no 72h limit)
Filename: "powershell.exe"; Parameters: "-NoProfile -ExecutionPolicy Bypass -Command ""$a = New-ScheduledTaskAction -Execute '{app}\{#MyAppExeName}' -WorkingDirectory '{app}'; $t = New-ScheduledTaskTrigger -AtLogOn; $p = New-ScheduledTaskPrincipal -UserId $env:USERNAME -LogonType Interactive -RunLevel Highest; $s = New-ScheduledTaskSettingsSet -AllowStartIfOnBatteries -DontStopIfGoingOnBatteries -ExecutionTimeLimit (New-TimeSpan -Seconds 0) -MultipleInstances IgnoreNew; Register-ScheduledTask -TaskName 'Omenway' -Action $a -Trigger $t -Principal $p -Settings $s -Force"""; Flags: runhidden waituntilterminated; Tasks: startuptask
; Launch Omenway after install/update
Filename: "{app}\{#MyAppExeName}"; Description: "{cm:LaunchProgram,{#StringChange(MyAppName, '&', '&&')}}"; Flags: nowait postinstall skipifsilent

[UninstallRun]
; Always stop running Omenway and hand fans safely back to BIOS Auto before removing
Filename: "{app}\{#MyAppExeName}"; Parameters: "--quit"; Flags: runhidden waituntilterminated; RunOnceId: "OmenwayQuit"
Filename: "{app}\{#MyAppExeName}"; Parameters: "--auto-fan"; Flags: runhidden waituntilterminated; RunOnceId: "OmenwayAutoFan"
Filename: "schtasks.exe"; Parameters: "/Delete /TN Omenway /F"; Flags: runhidden waituntilterminated; RunOnceId: "OmenwayDeleteTask"

[Code]
function PrepareToInstall(var NeedsRestart: Boolean): String;
var
  ResultCode: Integer;
  ExePath: String;
begin
  Result := '';
  ExePath := ExpandConstant('{app}\{#MyAppExeName}');
  if FileExists(ExePath) then
  begin
    Exec(ExePath, '--quit', '', SW_HIDE, ewWaitUntilTerminated, ResultCode);
    Exec(ExePath, '--auto-fan', '', SW_HIDE, ewWaitUntilTerminated, ResultCode);
  end;
end;
