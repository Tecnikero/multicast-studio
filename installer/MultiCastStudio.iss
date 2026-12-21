; Instalador de MultiCast Studio (Inno Setup 6). Ver docs/beta/INSTALLATION.md.
; Compilar:  ISCC.exe /DAppVersion=0.2.0-beta.1 /DSourceExe=<ruta>\multicast-studio.exe ^
;            /DFFmpegLibs=<build de FFmpeg>\bin  (obligatorio: las DLL de FFmpeg n9.1 GPL con las que se
;            compiló; MultiCast no funciona sin ellas. Build GPL: ver TERCEROS.txt)

#ifndef AppVersion
  #define AppVersion "0.2.0-beta.6"
#endif
#ifndef SourceExe
  #error "Falta /DSourceExe=<ruta al ejecutable de producción>"
#endif
#ifndef FFmpegLibs
  #error "Falta /DFFmpegLibs=<carpeta bin del build de FFmpeg con las DLL>"
#endif
#define NumericVersion "0.2.0.6"

[Setup]
AppId={{8C4A6E2B-5D1F-4B7A-9E3C-2F6D8A1B4C70}
AppName=MultiCast Studio
AppVersion={#AppVersion}
AppVerName=MultiCast Studio {#AppVersion}
AppPublisher=TecniStudio
AppPublisherURL=https://github.com/Tecnikero/multicast-studio
AppSupportURL=https://github.com/Tecnikero/multicast-studio/issues
VersionInfoVersion={#NumericVersion}
VersionInfoProductVersion={#NumericVersion}
VersionInfoProductTextVersion={#AppVersion}
VersionInfoDescription=Instalador de MultiCast Studio {#AppVersion}
; instalación por usuario: sin administrador, en %LOCALAPPDATA%\Programs
PrivilegesRequired=lowest
PrivilegesRequiredOverridesAllowed=dialog
DefaultDirName={autopf}\MultiCast Studio
DefaultGroupName=MultiCast Studio
DisableProgramGroupPage=yes
DisableDirPage=auto
UsePreviousAppDir=yes
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
MinVersion=10.0.17763
; no reemplazar el ejecutable mientras MultiCast está abierto (mutex creado por la app)
AppMutex=MultiCastStudioApp
CloseApplications=yes
RestartApplications=no
UninstallDisplayIcon={app}\MultiCastStudio.exe
UninstallDisplayName=MultiCast Studio {#AppVersion}
SetupIconFile=..\assets\icon.ico
WizardStyle=modern
Compression=lzma2/max
SolidCompression=yes
OutputDir=..\dist
OutputBaseFilename=MultiCastStudio-{#AppVersion}-Setup
LicenseFile=..\LICENSE
InfoBeforeFile=beta_aviso.txt

[Languages]
Name: "es"; MessagesFile: "compiler:Languages\Spanish.isl"

[Tasks]
Name: "desktopicon"; Description: "Crear un acceso directo en el escritorio"; GroupDescription: "Accesos directos:"; Flags: unchecked

[Files]
Source: "{#SourceExe}"; DestDir: "{app}"; DestName: "MultiCastStudio.exe"; Flags: ignoreversion
Source: "..\LICENSE"; DestDir: "{app}"; DestName: "LICENSE.txt"; Flags: ignoreversion
Source: "..\docs\beta\CHANGELOG_BETA.md"; DestDir: "{app}"; DestName: "NOTAS_DE_VERSION.md"; Flags: ignoreversion
Source: "TERCEROS.txt"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#FFmpegLibs}\avcodec-63.dll"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#FFmpegLibs}\avformat-63.dll"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#FFmpegLibs}\avutil-61.dll"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#FFmpegLibs}\swresample-7.dll"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#FFmpegLibs}\swscale-10.dll"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#FFmpegLibs}\avdevice-63.dll"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#FFmpegLibs}\avfilter-12.dll"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#FFmpegLibs}\..\LICENSE.txt"; DestDir: "{app}"; DestName: "FFMPEG_LICENCIA.txt"; Flags: ignoreversion

[Icons]
Name: "{group}\MultiCast Studio"; Filename: "{app}\MultiCastStudio.exe"
Name: "{group}\Desinstalar MultiCast Studio"; Filename: "{uninstallexe}"
Name: "{autodesktop}\MultiCast Studio"; Filename: "{app}\MultiCastStudio.exe"; Tasks: desktopicon

[Run]
Filename: "{app}\MultiCastStudio.exe"; Description: "Abrir MultiCast Studio"; Flags: nowait postinstall skipifsilent

; La configuración del usuario (%APPDATA%\MultiCastStudio: escenas, claves cifradas, registros)
; NO se borra al desinstalar ni al actualizar.

[Code]
function WebView2Installed(): Boolean;
var v: String;
begin
  Result :=
    (RegQueryStringValue(HKLM, 'SOFTWARE\WOW6432Node\Microsoft\EdgeUpdate\Clients\{F3017226-FE2A-4295-8BDF-00C3A9A7E4C5}', 'pv', v) and (v <> '') and (v <> '0.0.0.0')) or
    (RegQueryStringValue(HKLM, 'SOFTWARE\Microsoft\EdgeUpdate\Clients\{F3017226-FE2A-4295-8BDF-00C3A9A7E4C5}', 'pv', v) and (v <> '') and (v <> '0.0.0.0')) or
    (RegQueryStringValue(HKCU, 'Software\Microsoft\EdgeUpdate\Clients\{F3017226-FE2A-4295-8BDF-00C3A9A7E4C5}', 'pv', v) and (v <> '') and (v <> '0.0.0.0'));
end;

procedure CurStepChanged(CurStep: TSetupStep);
begin
  if (CurStep = ssPostInstall) and (not WizardSilent()) and (not WebView2Installed()) then
    MsgBox('No se encontró Microsoft Edge WebView2 Runtime. Las fuentes de navegador y el chat lo necesitan.' + #13#10 +
           'Instálalo desde la web oficial de Microsoft (busca "WebView2 Runtime").', mbInformation, MB_OK);
end;
