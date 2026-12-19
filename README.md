# 🎬 MultiCast Studio

### Tu transmisión. Tus plataformas. Tu espacio de trabajo.

**MultiCast Studio** es una aplicación de streaming y grabación para Windows, desarrollada en Rust.

Transmite a múltiples plataformas simultáneamente, reúne los chats de Kick y Twitch en un solo panel y organiza tu espacio de trabajo como prefieras.

Todo desde una única aplicación.

**🧪 Estado:** Beta cerrada `v0.2.0-beta.1`  
**💻 Plataforma:** Windows 10/11 (64 bits)  
**🦀 Desarrollado en:** Rust  
**🏢 Proyecto de:** TecniStudio

[🌐 Sitio web](https://tecnistudio.online/multicast-studio-beta/) · [📦 Última versión](https://github.com/Tecnikero/multicast-studio/releases/latest) · [🐛 Reportar un problema](https://github.com/Tecnikero/multicast-studio/issues)

---

## ✨ ¿Por qué MultiCast Studio?

La mayoría de los streamers necesitan varias herramientas para administrar sus transmisiones.

MultiCast Studio busca reunirlas en un mismo lugar, con una interfaz flexible y sin procesamiento innecesario.

### 📡 Multistream integrado

Transmite simultáneamente a:

- Twitch
- Kick
- YouTube
- Facebook
- TikTok
- Trovo
- Servidores RTMP/RTMPS personalizados

**Una sola codificación, múltiples destinos.**

MultiCast Studio codifica el video una vez y distribuye los paquetes a los destinos configurados.

Cada plataforma mantiene su propia conexión, con reconexión automática independiente si se interrumpe.

También puedes grabar localmente mientras transmites, reutilizando los paquetes codificados.

> La disponibilidad de transmisión depende de los requisitos y permisos de cada plataforma.

### 💬 Chat unificado

¿Transmitiendo en Kick y Twitch al mismo tiempo?

No necesitas mantener dos chats abiertos.

MultiCast Studio integra los mensajes de ambas plataformas en un único panel.

**Características:**

- Mensajes de Kick y Twitch en tiempo real.
- Identificación de la plataforma de origen.
- Colores de usuario.
- Eventos destacados.
- Integración directa, sin servicios intermediarios ni cuentas adicionales.

**Actualmente el chat es de solo lectura y admite Kick y Twitch.**

### 🖥️ Una interfaz que se adapta a ti

No todos los streamers tienen tres monitores.

MultiCast Studio permite reorganizar los paneles, ocultar herramientas que no utilizas y ajustar el espacio de trabajo.

Puedes utilizar una distribución completa o reducir la interfaz para trabajar cómodamente con pantallas secundarias pequeñas.

**Tu pantalla, tus prioridades.**

### ⚡ Rendimiento y control

MultiCast Studio está desarrollado en Rust y utiliza composición acelerada por GPU.

Incluye:

- Codificación por hardware.
- Control de frecuencia de la vista previa.
- Posibilidad de desactivar la preview.
- Pausa de fuentes web fuera de la escena activa.
- Diagnósticos de rendimiento opcionales.
- Reutilización de la codificación entre destinos compatibles y grabación.

La vista previa puede funcionar a una frecuencia inferior a la transmisión sin modificar los FPS configurados para la salida.

> El rendimiento depende del hardware, las fuentes utilizadas, la resolución y la configuración de transmisión.

---

## 🎥 Características

| Categoría | Funciones |
|---|---|
| 📡 Transmisión | Multistream RTMP/RTMPS con conexiones independientes |
| 🎬 Grabación | Grabación local simultánea |
| 💬 Chat | Kick y Twitch unificados, actualmente de solo lectura |
| 🖥️ Captura | Pantalla, ventanas y juegos mediante DXGI |
| 📷 Fuentes | Cámara, imágenes, texto, color y multimedia |
| 🌐 Web | Fuentes web, overlays y widgets de alertas |
| 🎞️ Escenas | Escenas ilimitadas, grupos y edición visual |
| ✨ Transiciones | Corte, fundido y stinger |
| 🎚️ Audio | Mezclador, faders, mute, puerta de ruido y limitador |
| 🎮 Atajos | Controles globales incluso durante juegos a pantalla completa |
| 🧩 Interfaz | Paneles reorganizables y modo compacto |
| 📥 OBS | Importación de escenas y configuraciones compatibles |
| ⚙️ Codificación | NVIDIA NVENC, Intel QuickSync, AMD AMF y x264 |
| 🔐 Seguridad | Claves de transmisión protegidas mediante DPAPI |
| 📊 Diagnósticos | Registros y mediciones opcionales de rendimiento |

---

## 🧪 Beta cerrada

MultiCast Studio se encuentra actualmente en **beta cerrada**.

**Versión:** `0.2.0-beta.1`

El acceso está limitado a participantes con códigos de invitación.

Durante esta etapa buscamos:

- Detectar errores.
- Comprobar la estabilidad durante transmisiones reales.
- Evaluar el rendimiento en diferentes equipos.
- Mejorar la experiencia de usuario.
- Recopilar comentarios antes de ampliar el acceso.

### 📥 Descargar

Los participantes autorizados pueden obtener el instalador desde:

**[📦 MultiCast Studio v0.2.0-beta.1](https://github.com/Tecnikero/multicast-studio/releases/tag/v0.2.0-beta.1)**

También puedes consultar la página oficial:

**[🌐 MultiCast Studio Beta | TecniStudio](https://tecnistudio.online/multicast-studio-beta/)**

> Descargar el instalador no garantiza acceso a la beta. Se requiere una invitación válida.

### Instalación

1. Descarga `MultiCastStudio-<versión>-Setup.exe` o la versión portable.
2. Ejecuta la aplicación.
3. Completa el proceso de acceso a la beta.
4. Configura tus escenas, fuentes y destinos.
5. ¡Prepara tu transmisión!

El instalador funciona por usuario y no requiere permisos de administrador.

---

## 🚀 Primeros pasos

### 1. Prepara tus escenas

Puedes crear escenas desde cero o importar una configuración existente de OBS Studio.

La importación permite recuperar elementos compatibles, incluyendo escenas, fuentes, audio y ajustes.

Los archivos originales de OBS no se modifican.

### 2. Configura tus plataformas

Abre **📡 Destinos** y añade las plataformas donde deseas transmitir.

Introduce la clave de transmisión correspondiente a cada destino.

### 3. Selecciona el codificador

En **⚙️ Ajustes**, configura la resolución, los FPS y el codificador.

Opciones disponibles:

- NVIDIA NVENC
- Intel QuickSync
- AMD AMF
- x264

La aplicación comprueba la disponibilidad de los codificadores y puede utilizar una alternativa compatible si el seleccionado falla.

### 4. Conecta tus chats

Desde el panel de chat, abre la configuración e introduce los canales de Kick y Twitch.

Los mensajes aparecerán reunidos en un mismo panel.

### 5. Personaliza tu interfaz

Organiza los paneles según tus necesidades.

Si utilizas una pantalla secundaria pequeña, prueba el modo compacto.

También puedes reducir los FPS de la vista previa o desactivarla.

### 6. Comienza

Utiliza **Iniciar transmisión** para emitir a los destinos configurados.

También puedes iniciar una grabación local.

---

## 💻 Requisitos

| Componente | Requisito |
|---|---|
| Sistema operativo | Windows 10 versión 2004 o posterior / Windows 11 |
| Arquitectura | 64 bits |
| Interfaz web | Microsoft Edge WebView2 Runtime |
| GPU | Compatible con las funciones de captura y composición utilizadas |
| Codificación | NVENC, QuickSync, AMF o x264 |
| FFmpeg | Bibliotecas incluidas con la aplicación |

**Notas:**

- WebView2 suele estar disponible en instalaciones actuales de Windows.
- Para utilizar NVENC se requiere un controlador NVIDIA compatible; la versión indicada para esta beta es 610 o superior.
- No es necesario instalar FFmpeg por separado para utilizar la distribución oficial.

---

## 🛠️ Herramientas para desarrolladores

MultiCast Studio es un proyecto de código abierto.

Su arquitectura utiliza componentes especializados para captura, composición, audio, codificación y distribución.

### Tecnologías principales

| Tecnología | Uso |
|---|---|
| Rust | Aplicación principal |
| egui | Interfaz de usuario |
| wgpu | Composición acelerada por GPU |
| DXGI | Captura de pantalla y ventanas |
| WebView2 | Fuentes web |
| WASAPI | Captura y procesamiento de audio |
| FFmpeg | Codificación y decodificación multimedia |
| RTMP/RTMPS | Distribución de transmisiones |

### Arquitectura

| Módulo | Responsabilidad |
|---|---|
| `compositor.rs` | Composición de escenas y transiciones |
| `compositor.wgsl` | Procesamiento GPU y conversión NV12 |
| `dxgicap.rs` | Captura DXGI |
| `browser.rs` | Fuentes web |
| `procaudio.rs` | Captura de audio de procesos |
| `sources.rs` | Fuentes visuales |
| `avdec.rs` | Decodificación multimedia |
| `libav.rs` | Codificación de audio y video |
| `output.rs` | Coordinación de salida y codificador compartido |
| `rtmp.rs` | Conexiones RTMP/RTMPS y reconexión |
| `audio.rs` | Mezclador y procesamiento de audio |
| `chat.rs` | Integración con Kick y Twitch |
| `obsimport.rs` | Importación desde OBS |
| `hotkeys.rs` | Atajos globales |
| `app.rs` | Interfaz principal |
| `config.rs` | Configuración |

### Compilación

Necesitas:

- Rust estable.
- Visual Studio Build Tools con MSVC y Windows SDK.
- Build de desarrollo compatible de FFmpeg.
- LLVM/libclang para `bindgen`.

Para la configuración utilizada por el proyecto, consulta los detalles del build de FFmpeg n9.1 `gpl-shared` de [BtbN/FFmpeg-Builds](https://github.com/BtbN/FFmpeg-Builds/releases).

En PowerShell:

```powershell
$env:FFMPEG_DIR = "<carpeta del build de FFmpeg>"
$env:LIBCLANG_PATH = "C:\Program Files\LLVM\bin"

cargo build --release
```

El ejecutable se genera en:

```text
target\release\multicast-studio.exe
```

Para ejecutarlo, las bibliotecas necesarias de FFmpeg deben estar disponibles junto al ejecutable o mediante `PATH`.

### Pruebas

Ejecutar las pruebas estándar:

```powershell
cargo test
```

Ejecutar las pruebas que requieren hardware o servicios externos:

```powershell
cargo test -- --ignored --nocapture
```

El proyecto también dispone de pruebas automatizadas de extremo a extremo mediante `MCS_SELFTEST_DIR`, utilizando archivos locales en lugar de transmitir a cuentas reales.

### Diagnóstico de rendimiento

Desde **Registro → Medir rendimiento** puedes activar mediciones detalladas.

Los diagnósticos permiten estudiar:

- Captura.
- Composición.
- Procesamiento GPU.
- Codificación.
- Red.
- Colas y descartes.
- Consumo de CPU por hilo.

**[📊 Documentación de rendimiento](https://github.com/Tecnikero/multicast-studio/blob/main/docs/performance/FASE1_INSTRUMENTACION.md)**

---

## ⚠️ Limitaciones conocidas

MultiCast Studio continúa en desarrollo.

Actualmente:

- Solo está disponible para Windows.
- El chat integrado admite Kick y Twitch.
- El chat es de solo lectura.
- El chat de YouTube todavía no está integrado.
- Algunas funciones pueden presentar errores o incompatibilidades durante la beta.

Consulta las incidencias del repositorio para conocer los problemas reportados.

---

## 🐛 Reportar errores

Si encuentras un problema, puedes comunicarlo mediante:

**[GitHub Issues](https://github.com/Tecnikero/multicast-studio/issues)**

Para facilitar el diagnóstico, incluye cuando sea posible:

- Versión de MultiCast Studio.
- Versión de Windows.
- Procesador y tarjeta gráfica.
- Pasos para reproducir el problema.
- Comportamiento esperado y observado.
- Registros o paquete de diagnóstico, revisados antes de compartirlos.

Los registros se almacenan en:

```text
%APPDATA%\MultiCastStudio\logs
```

La aplicación permite exportar un paquete de diagnóstico desde **ℹ️ Acerca de**.

No publiques claves de transmisión, credenciales ni otros datos privados.

---

## 🔐 Seguridad y privacidad

MultiCast Studio almacena las claves de transmisión mediante DPAPI de Windows.

Las claves no se incluyen deliberadamente en los registros de diagnóstico.

Las integraciones de chat de Kick y Twitch funcionan directamente, sin requerir cuentas adicionales en servicios intermediarios.

La configuración local se almacena en:

```text
%APPDATA%\MultiCastStudio\config.json
```

---

## 📜 Licencias

El código propio de MultiCast Studio se publica bajo la **licencia MIT**.

**Importante:** la distribución oficial incluye bibliotecas de FFmpeg compiladas con componentes GPL, entre ellos `libx264`.

Por ello, el paquete distribuido está sujeto a las obligaciones correspondientes de la **GPL v3**, incluyendo las relativas al suministro del código fuente aplicable.

Consulta:

- [LICENSE](https://github.com/Tecnikero/multicast-studio/blob/main/LICENSE)
- [TERCEROS.txt](https://github.com/Tecnikero/multicast-studio/blob/main/installer/TERCEROS.txt)

---

## ❤️ TecniStudio

MultiCast Studio es un proyecto independiente desarrollado bajo **TecniStudio**.

Buscamos crear herramientas útiles, accesibles y adaptables a las necesidades reales de sus usuarios.

**[🌐 TecniStudio](https://tecnistudio.online/)**

---

<sub>MultiCast Studio es un proyecto independiente y no está afiliado ni respaldado por Twitch, YouTube, Kick, Facebook, TikTok o Trovo. Las marcas mencionadas pertenecen a sus respectivos titulares y se utilizan únicamente para identificar compatibilidad.</sub>

**Hecho con 🦀 Rust y muchas horas de desarrollo.**
