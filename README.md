<p align="center">
  <img src="assets/icon.png" width="128" alt="MultiCast Studio">
</p>

<h1 align="center">MultiCast Studio</h1>

<p align="center">
  Estudio de streaming y grabación para Windows, nativo y ligero.<br>
  Emite a varias plataformas a la vez, con el chat de todas en un solo panel.
</p>

---

## ¿Por qué?

- **Multistream de verdad**: Twitch, YouTube, Kick, Facebook, TikTok, Trovo o tu propio servidor RTMP, **todos a la vez**. El vídeo se codifica **una sola vez** para todos los destinos y la grabación. Cliente RTMP/RTMPS propio: cada destino tiene su conexión y **se reconecta solo** si se corta, sin afectar a los demás.
- **Ligero**: escrito en Rust, compone las escenas en la GPU y no gasta en lo que no se ve. En reposo, con una colección real de 12 overlays web, usa alrededor de **5 % de CPU**.
- **Chat unificado**: los mensajes de Kick y Twitch en un solo panel, con la insignia de cada plataforma, el color de cada usuario y los eventos (suscripciones, regalos, hosts, follows) resaltados. Sin servicios intermedios ni cuentas extra.
- **Trae tu configuración de OBS**: importa escenas, fuentes, audio, perfil de vídeo, destino y transición en un clic. Solo lee los archivos de OBS, nunca los modifica.
- **Tú decides la interfaz**: cada panel se arrastra donde quieras o se oculta; hay un modo compacto para pantallas pequeñas y puedes bajar o apagar la vista previa para ahorrar aún más.

## Funciones

| | |
|---|---|
| **Fuentes** | Pantalla y ventana/juego (DXGI, sin borde amarillo y con el cursor sin retraso), cámara, imagen, color, texto (con contorno), vídeo/multimedia en bucle con su audio, páginas web y widgets de alertas (con transparencia y su propio audio) |
| **Escenas** | Escenas ilimitadas, grupos, mover/escalar arrastrando en la vista previa, atajos Ctrl+1…9 |
| **Transiciones** | Corte, fundido y stinger (vídeo con transparencia, sin retraso al arrancar) |
| **Audio** | Mezclador a 48 kHz: escritorio, micrófono y entradas extra; faders, silencio, puerta de ruido, limitador y medidores |
| **Salida** | Emisión a varios destinos y grabación local a la vez; NVENC, Intel QuickSync, AMD AMF o x264 (se prueba al arrancar y, si el elegido falla, usa el mejor que funcione) |
| **Chat** | Kick y Twitch en vivo, de solo lectura |
| **Atajos globales** | Cambiar de escena, silenciar cualquier entrada de audio o el master, e iniciar/detener emisión y grabación con el teclado, aunque estés jugando a pantalla completa (⌨ Atajos) |
| **Seguridad** | Las claves de emisión se guardan cifradas con DPAPI de Windows y nunca aparecen en los registros |
| **Registro** | Cada día se guarda en `%APPDATA%\MultiCastStudio\logs` (10 días), incluido el motivo si la app se cierra por un fallo |
| **Diagnóstico de rendimiento** | Opcional (Registro → «Medir rendimiento»): CSV por segundo con el tiempo de cada etapa (captura, compositor, GPU, FFmpeg, red) y la CPU de cada hilo. Ver [docs/performance](docs/performance/FASE1_INSTRUMENTACION.md) |

## Requisitos

- Windows 10 versión 2004 o posterior, o Windows 11 (64 bits).
- [Microsoft Edge WebView2 Runtime](https://developer.microsoft.com/microsoft-edge/webview2/) (ya viene con Windows 11 y con Edge actualizado).
- No hace falta instalar FFmpeg: sus bibliotecas (DLL) vienen con el programa.
- Para NVENC, driver de NVIDIA 610 o superior.

## Instalación

> **Versión actual: 0.2.0-beta.1 (beta cerrada).** Ver [docs/beta](docs/beta/BETA_READINESS.md).

1. Ejecuta `MultiCastStudio-<versión>-Setup.exe` (por usuario, sin administrador) o usa el
   `-portable.exe`, que no necesita instalación.
2. Abre el programa. «ℹ Acerca de» muestra la versión, las notas, las actualizaciones y permite
   exportar un paquete de diagnóstico.

La configuración se guarda en `%APPDATA%\MultiCastStudio\config.json` y se conserva al
actualizar o desinstalar. Detalles: [docs/beta/INSTALLATION.md](docs/beta/INSTALLATION.md).

## Primeros pasos

1. **📥 Importar de OBS** si vienes de OBS, o crea tus escenas con **Fuentes → +**.
2. **📡 Destinos**: marca las plataformas y pega la clave de emisión de cada una.
3. **⚙ Ajustes**: elige el codificador (con gráfica NVIDIA, *NVENC*; con Intel, *QuickSync*; gastan mucha menos CPU que x264).
4. **Chat**: pulsa ⚙ en el panel de chat y escribe tu canal de Kick y/o Twitch.
5. **Iniciar transmisión** o **Iniciar grabación**.

### Consejos de rendimiento

- En **🧩 Distribución** puedes poner la vista previa a 15 FPS o desactivarla durante la emisión: la emisión no cambia.
- Las páginas web que no están en la escena activa se pausan solas.
- Usa codificador por hardware siempre que puedas.

## Compilar desde el código

Necesitas [Rust](https://rustup.rs/) (estable) y las herramientas de compilación de Visual Studio (MSVC + Windows SDK).

```powershell
cargo build --release
```

El ejecutable queda en `target\release\multicast-studio.exe`.

### Pruebas

```powershell
cargo test
```

Pruebas que necesitan hardware o red (WebView2, captura, chat en vivo) están marcadas `#[ignore]`:

```powershell
cargo test -- --ignored --nocapture
```

Prueba automática de extremo a extremo: con `MCS_SELFTEST_DIR=<carpeta>` (y `MCS_CONFIG_DIR=<carpeta>` para usar un perfil temporal) el programa captura, compone, emite a **archivos locales** (nunca a una cuenta real), graba, cambia de escena y se cierra solo.

## Arquitectura

| Módulo | Qué hace |
|---|---|
| `compositor.rs`, `compositor.wgsl` | Compone las escenas en la GPU (wgpu), hace las transiciones y convierte a NV12 en la GPU |
| `dxgicap.rs` | Captura de pantalla y de ventanas/juegos con DXGI Desktop Duplication (la ventana se recorta del monitor), cursor incluido |
| `browser.rs`, `procaudio.rs` | Fuentes web con WebView2 + Windows Graphics Capture, y su audio por captura de proceso WASAPI |
| `sources.rs` | Imágenes, texto, cámara y vídeo |
| `avdec.rs` | Decodificación con las bibliotecas de FFmpeg: vídeos (con audio y bucle), cámaras DirectShow y el stinger con alfa |
| `libav.rs` | Codificación con las bibliotecas de FFmpeg (x264, NVENC, QSV, AMF + AAC) y copia a grabación y destinos |
| `stinger.rs` | Transición stinger preparada de antemano |
| `audio.rs` | Mezclador, remuestreo, puerta de ruido, limitador y medidores |
| `output.rs` | Un único codificador compartido por la emisión y la grabación (sincronía A/V); la grabación solo copia los paquetes |
| `rtmp.rs` | Cliente RTMP/RTMPS propio (MPEG-TS → FLV, AMF0, TLS de Windows) con reconexión automática por destino |
| `hotkeys.rs` | Atajos de teclado globales (RegisterHotKey) |
| `chat.rs` | Chat nativo de Kick (Pusher) y Twitch (IRC por WebSocket) |
| `obsimport.rs` | Importador de colecciones y perfiles de OBS |
| `app.rs`, `config.rs` | Interfaz (egui) y configuración |

## Limitaciones conocidas

- Solo Windows.
- El chat es de solo lectura y por ahora cubre Kick y Twitch (YouTube aún no).

## Licencia

El código de MultiCast Studio es [MIT](LICENSE). El programa se distribuye junto con las bibliotecas de FFmpeg en un build **GPL** (incluye libx264), cargadas en el mismo proceso: el instalador, en conjunto, se rige por la GPL v3, y quien lo reciba puede pedir el código fuente completo. Detalles en [installer/TERCEROS.txt](installer/TERCEROS.txt).

### Compilar

Hace falta el build de desarrollo de FFmpeg n9.1 «gpl-shared» de [BtbN/FFmpeg-Builds](https://github.com/BtbN/FFmpeg-Builds/releases) y LLVM (libclang, para `bindgen`):

```powershell
$env:FFMPEG_DIR = "<carpeta del build de FFmpeg>"
$env:LIBCLANG_PATH = "C:\Program Files\LLVM\bin"
cargo build --release
```

Para ejecutar el programa o las pruebas, la carpeta `bin` del build tiene que estar en el `PATH` o junto al ejecutable. Algunas pruebas marcadas `#[ignore]` usan `ffmpeg.exe` como servidor y para comprobar los archivos.

## Aviso

MultiCast Studio es un proyecto independiente. No está afiliado ni respaldado por OBS Project, Twitch, YouTube, Kick, Facebook, TikTok, Trovo ni Casterlabs; sus nombres se usan solo para indicar compatibilidad.
