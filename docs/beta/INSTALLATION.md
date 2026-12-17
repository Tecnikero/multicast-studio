# Instalación y desinstalación (beta 0.2.0-beta.1)

## Requisitos

| | |
|---|---|
| Sistema | Windows 10 1809 (compilación 17763) o posterior, o Windows 11; 64 bits |
| GPU | Compatible con Vulkan o DirectX 12 (wgpu). NVENC / Quick Sync / AMF opcionales |
| FFmpeg | **No incluido** en el instalador de la beta: `winget install Gyan.FFmpeg` (o indicar su ruta en Ajustes) |
| WebView2 Runtime | Viene con Windows 11 y con Edge en Windows 10. El instalador avisa si falta |
| Visual C++ Redistributable | **No hace falta**: el ejecutable enlaza el CRT de forma estática |

## Instalar

1. Ejecutar `MultiCastStudio-0.2.0-beta.1-Setup.exe`.
2. No pide administrador: instala **solo para el usuario actual** en
   `%LOCALAPPDATA%\Programs\MultiCast Studio`.
3. Crea un acceso en el menú Inicio; el del escritorio es opcional.
4. Al terminar avisa si falta WebView2.

Sin asistente (pruebas o despliegue):

```powershell
.\MultiCastStudio-0.2.0-beta.1-Setup.exe /VERYSILENT /SUPPRESSMSGBOXES /CURRENTUSER /NORESTART
```

Aparece en «Aplicaciones instaladas» como **MultiCast Studio 0.2.0-beta.1**, editor **TecniStudio**.

## Actualizar

- Ejecutar el instalador nuevo encima (o «Instalar al cerrar» desde la app, ver UPDATES.md).
- Detecta la instalación anterior (mismo `AppId`) y usa la misma carpeta; queda una sola entrada en
  «Aplicaciones instaladas».
- Si MultiCast está abierto, **no** reemplaza el ejecutable: el instalador lo detecta (mutex
  `MultiCastStudioApp`) y pide cerrarlo; en modo silencioso termina con error sin tocar nada.
- La configuración no está en la carpeta del programa y no se toca.

## Desinstalar

«Configuración → Aplicaciones → MultiCast Studio → Desinstalar» (o el acceso del menú Inicio).
Se borran el programa y los accesos directos. **Se conservan** los datos del usuario:

| Carpeta | Contenido |
|---|---|
| `%APPDATA%\MultiCastStudio\config.json` | escenas, ajustes, claves cifradas con DPAPI |
| `%APPDATA%\MultiCastStudio\logs\` | registros (10 días) y mediciones de rendimiento |
| `%APPDATA%\MultiCastStudio\informes\` | paquetes de diagnóstico generados |
| `%APPDATA%\MultiCastStudio\actualizaciones\` | instaladores descargados |
| Carpeta de grabaciones | las grabaciones (por defecto, Vídeos) |

Para borrarlo todo, eliminar además `%APPDATA%\MultiCastStudio` a mano.

## Versión portable

`MultiCastStudio-0.2.0-beta.1-portable.exe`: el mismo ejecutable, sin instalar. Usa la misma
configuración en `%APPDATA%\MultiCastStudio`. Si hay un `ffmpeg.exe` junto al ejecutable, lo usa.

## Decisión: Inno Setup en vez de WiX

| | Inno Setup 6 | WiX (MSI) |
|---|---|---|
| Instalación por usuario sin admin | sí (`PrivilegesRequired=lowest`) | posible, pero los MSI por usuario tienen limitaciones |
| Detectar app abierta | `AppMutex` integrado | requiere acciones personalizadas |
| Avisos (WebView2) | script Pascal sencillo | acciones personalizadas (C#/C++) |
| Herramienta disponible en el equipo | sí (6.x) | no |
| Despliegue empresarial (GPO, Intune) | aceptable (EXE silencioso) | mejor (MSI) |

Para 5–10 testers, Inno Setup es más simple y suficiente. Si más adelante se necesita
despliegue empresarial, se puede añadir un MSI.

## Generar el instalador

```powershell
cargo build --release
& "C:\Program Files (x86)\Inno Setup 6\ISCC.exe" "/DAppVersion=0.2.0-beta.1" "/DSourceExe=<carpeta de compilación>\release\multicast-studio.exe" installer\MultiCastStudio.iss
```

Sale en `dist\MultiCastStudio-0.2.0-beta.1-Setup.exe`.

## FFmpeg y licencias

- La compilación de FFmpeg de este equipo (gyan.dev 9.0.2 «full») está configurada con
  `--enable-gpl --enable-version3` y **sin** `--enable-nonfree`: es redistribuible bajo **GPLv3**,
  siempre que se entregue su licencia y se ofrezca el código fuente correspondiente.
- MultiCast lo ejecuta como **programa aparte** (no lo enlaza), así que MultiCast sigue siendo MIT.
- **Decisión para la beta: no incluirlo** (son ~228 MB y la oferta de código fuente debe quedar
  resuelta). El script lo admite con `/DFFmpegExe=<ruta>`; antes de usarlo hay que añadir
  `FFMPEG_LICENCIA.txt` (licencia GPLv3 + enlace exacto al código fuente de esa versión) y
  revisar la opción de una compilación LGPL más pequeña.
- No se descarga nada durante la instalación.
