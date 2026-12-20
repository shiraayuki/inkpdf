; The Windows installer, built with Inno Setup 6 from the bundle that
; bundle.sh gathers (which also runs this):
;
;   ISCC /DAppVersion=0.1.0 /DBundleDir=...\target\windows\inkpdf
;        /O...\target\windows inkpdf.iss
;
; It installs for the current user by default (no administrator needed;
; into %LOCALAPPDATA%\Programs\inkpdf), or for everyone if chosen, adds
; inkpdf to the Start menu, offers it in "Open with" for PDFs, makes it
; the program for .inkpdf files, and uninstalls cleanly. Settings and
; recovered work under %APPDATA%\inkpdf are left in place.

#ifndef AppVersion
  #define AppVersion "0.0.0"
#endif
#ifndef BundleDir
  #define BundleDir "..\..\target\windows\inkpdf"
#endif
#define Exe "{app}\bin\inkpdf.exe"

[Setup]
AppId={{A128C46A-997D-4076-A41E-5EB46581A7F2}
AppName=inkpdf
AppVersion={#AppVersion}
AppVerName=inkpdf {#AppVersion}
AppPublisher=shiraayuki
AppPublisherURL=https://shiraayuki.github.io/inkpdf/
AppSupportURL=https://github.com/shiraayuki/inkpdf/issues
AppUpdatesURL=https://github.com/shiraayuki/inkpdf/releases
AppComments=Write on PDFs with a pen
VersionInfoVersion={#AppVersion}
DefaultDirName={autopf}\inkpdf
DefaultGroupName=inkpdf
DisableProgramGroupPage=yes
PrivilegesRequired=lowest
PrivilegesRequiredOverridesAllowed=dialog
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
MinVersion=10.0
OutputBaseFilename=inkpdf-setup-x86_64
SetupIconFile=inkpdf.ico
UninstallDisplayIcon={#Exe}
UninstallDisplayName=inkpdf
WizardStyle=modern
Compression=lzma2/max
SolidCompression=yes
ChangesAssociations=yes
CloseApplications=yes

[Languages]
Name: "en"; MessagesFile: "compiler:Default.isl"
Name: "de"; MessagesFile: "compiler:Languages\German.isl"

[Tasks]
Name: "desktopicon"; Description: "{cm:CreateDesktopIcon}"; GroupDescription: "{cm:AdditionalIcons}"; Flags: unchecked

[InstallDelete]
; An update replaces the program as a whole: libraries an older version
; brought and this one doesn't would otherwise stay behind.
Type: filesandordirs; Name: "{app}\bin"
Type: filesandordirs; Name: "{app}\lib"
Type: filesandordirs; Name: "{app}\share"
Type: filesandordirs; Name: "{app}\etc"

[Files]
Source: "{#BundleDir}\*"; DestDir: "{app}"; Flags: ignoreversion recursesubdirs createallsubdirs

[Icons]
Name: "{autoprograms}\inkpdf"; Filename: "{#Exe}"; AppUserModelID: "io.github.shiraayuki.inkpdf"; Comment: "Write on PDFs with a pen"
Name: "{autodesktop}\inkpdf"; Filename: "{#Exe}"; AppUserModelID: "io.github.shiraayuki.inkpdf"; Tasks: desktopicon

[Registry]
; inkpdf as a program to open PDFs with ("Open with"), without taking
; over PDFs: that stays the user's choice in Windows' settings.
Root: HKA; Subkey: "Software\Classes\.pdf\OpenWithProgids"; ValueType: string; ValueName: "inkpdf.pdf"; ValueData: ""; Flags: uninsdeletevalue
Root: HKA; Subkey: "Software\Classes\inkpdf.pdf"; ValueType: string; ValueName: ""; ValueData: "PDF document"; Flags: uninsdeletekey
Root: HKA; Subkey: "Software\Classes\inkpdf.pdf\DefaultIcon"; ValueType: string; ValueName: ""; ValueData: "{#Exe},0"
Root: HKA; Subkey: "Software\Classes\inkpdf.pdf\shell\open\command"; ValueType: string; ValueName: ""; ValueData: """{#Exe}"" ""%1"""

; .inkpdf files are inkpdf's own.
Root: HKA; Subkey: "Software\Classes\.inkpdf"; ValueType: string; ValueName: ""; ValueData: "inkpdf.document"; Flags: uninsdeletevalue
Root: HKA; Subkey: "Software\Classes\.inkpdf\OpenWithProgids"; ValueType: string; ValueName: "inkpdf.document"; ValueData: ""; Flags: uninsdeletevalue
Root: HKA; Subkey: "Software\Classes\inkpdf.document"; ValueType: string; ValueName: ""; ValueData: "inkpdf document"; Flags: uninsdeletekey
Root: HKA; Subkey: "Software\Classes\inkpdf.document\DefaultIcon"; ValueType: string; ValueName: ""; ValueData: "{#Exe},0"
Root: HKA; Subkey: "Software\Classes\inkpdf.document\shell\open\command"; ValueType: string; ValueName: ""; ValueData: """{#Exe}"" ""%1"""

; The program itself, for "Open with" and Win+R.
Root: HKA; Subkey: "Software\Classes\Applications\inkpdf.exe"; ValueType: string; ValueName: "FriendlyAppName"; ValueData: "inkpdf"; Flags: uninsdeletekey
Root: HKA; Subkey: "Software\Classes\Applications\inkpdf.exe\SupportedTypes"; ValueType: string; ValueName: ".pdf"; ValueData: ""
Root: HKA; Subkey: "Software\Classes\Applications\inkpdf.exe\SupportedTypes"; ValueType: string; ValueName: ".inkpdf"; ValueData: ""
Root: HKA; Subkey: "Software\Classes\Applications\inkpdf.exe\shell\open\command"; ValueType: string; ValueName: ""; ValueData: """{#Exe}"" ""%1"""
Root: HKA; Subkey: "Software\Microsoft\Windows\CurrentVersion\App Paths\inkpdf.exe"; ValueType: string; ValueName: ""; ValueData: "{#Exe}"; Flags: uninsdeletekey
Root: HKA; Subkey: "Software\Microsoft\Windows\CurrentVersion\App Paths\inkpdf.exe"; ValueType: string; ValueName: "Path"; ValueData: "{app}\bin"

[Run]
Filename: "{#Exe}"; Description: "{cm:LaunchProgram,inkpdf}"; Flags: nowait postinstall skipifsilent
