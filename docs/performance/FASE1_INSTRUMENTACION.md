# Fase 1: instrumentación y optimización del rendimiento

Objetivo: medir qué etapas consumen tiempo o provocan esperas, y aplicar solo optimizaciones
pequeñas respaldadas por mediciones. FFmpeg se mantiene y la arquitectura no cambia.
Mediciones originales: [PERFORMANCE_BASELINE.md](PERFORMANCE_BASELINE.md).

## 1. Arquitectura encontrada

```
captura DXGI ──┐  (CPU: mapa GPU→RAM + copia + cursor)
navegadores  ──┤  (WebView2 → RAM)
vídeo/cámara ──┤  (FFmpeg hijo → RGBA por tubería)
               ▼
        Feed (último fotograma, Arc)
               ▼
  hilo «compositor» (FPS fijos)
   1. bloquea la config y arma la lista de dibujo
   2. write_texture: sube a la GPU las fuentes con fotograma nuevo (copia en CPU)
   3. pasadas de escena (y de fundido en las transiciones)
   4. si hay salidas: RGB→NV12 en la GPU (2 pasadas), copy_texture_to_buffer,
      submit, map_async + device.poll(wait) (espera síncrona), copia quitando el relleno
               ▼
  OutputHub::push → canal acotado (try_send; lleno = descartado)
               ▼
  hilo «ffmpeg-entrada-video»: reloj de pared (repite/omite) → stdin de FFmpeg (NV12 crudo)
  hilo «ffmpeg-entrada-audio»: f32le por TCP local
               ▼
  FFmpeg (NVENC/QSV/AMF/x264) → MPEG-TS por TCP local
               ▼
  hilo «ffmpeg-salida-reparto» → sesiones (canal acotado de 4000)
     ├─ grabación: FFmpeg copia → archivo
     └─ RTMP/RTMPS nativo: TsDemux → cola acotada (600) por destino → hilo por destino
```

- **Captura de pantalla y ventana** (`dxgicap.rs`): un hilo `captura-dxgi` por monitor, compartido
  por todas las fuentes de ese monitor. La ventana es un recorte del mismo monitor. Por cada
  fotograma, `frame.buffer()` hace que el controlador copie la textura a memoria de CPU. Después
  hay otra copia a un `Vec` nuevo y el cursor se dibuja en la CPU.
- **Vista previa**: la textura del programa se registra en egui, así que no hay copias. El
  compositor pide redibujar la interfaz a los FPS de la vista previa (30 por defecto).
- **Cambios de escena**: `Shared.transition`. El fundido dibuja las dos escenas, y el stinger es
  un FFmpeg hijo que decodifica a YUVA. Cada 2 s se liberan las texturas de fuentes que ya no
  están en ninguna escena.

## 2. Cuellos de botella (medidos)

Escenario de laboratorio: 1080p60, NVENC 8000, emisión + grabación, captura de pantalla y
5 navegadores (ver la línea base). Valores del tramo estable.

| # | Etapa | Medición | Observación |
|---|---|---|---|
| 1 | Captura a RAM (`captura.copia_a_ram`) | 3,6–4,8 ms por fotograma 1080p (~2 GB/s), hilo 0,8–1,0 % | GPU→RAM del controlador, copia extra y cursor en la CPU; luego se vuelve a subir a la GPU |
| 2 | Subida de texturas (`compositor.subida_texturas`) | ~0,65 ms por subida, 144 subidas/s, ~560 MB/s | navegadores + captura: cada fotograma nuevo se copia a la GPU |
| 3 | Lectura NV12 (`compositor.copia_nv12`) | 1,06–1,37 ms → **0,58–0,61 ms** tras la optimización | 186 MB/s de la GPU a la RAM |
| 4 | Tubería a FFmpeg (`ffmpeg.escritura_video`) | 0,38–0,54 ms por fotograma, hilo 0,2–0,4 %; FFmpeg 1,3–1,5 % | FFmpeg lee 186 MB/s y los vuelve a subir a NVENC |
| 5 | Espera a la GPU (`compositor.espera_gpu_lectura`) | ~1,0 ms por fotograma | el hilo **duerme** (sus ciclos cuadran con el trabajo útil): no gasta CPU, pero ocupa ~1/16 del presupuesto de 16,7 ms |
| 6 | Interfaz (`interfaz.fotograma`) | 56–58 redibujos/s con vista previa a 30 FPS → **28/s** tras la optimización | egui dibuja **dos** fotogramas por cada `request_repaint()` |
| 7 | Hilos sin nombre | 2,8–3,2 % (el mayor grupo) | controlador NVIDIA/Vulkan, WebView2/composición, WASAPI; hace falta muestreo con ETW (WPR) para repartirlo |

**La GPU no es el cuello de botella**: la composición tarda 0,12 ms de GPU por fotograma y la
conversión NV12 0,11 ms, medido con marcas de tiempo de la propia GPU. El 70 % de GPU de las
pruebas con Minecraft corresponde al juego.

El gran coste respecto a OBS es **estructural**: los fotogramas hacen el viaje GPU → RAM → GPU
en la captura y otra vez GPU → RAM → FFmpeg → GPU en la codificación. OBS mantiene todo en la
GPU (textura compartida de captura y NVENC con entrada de textura). Ver la sección 9.

## 3. Sistema de diagnóstico

Módulo `src/diag.rs`, **apagado por defecto**.

- **Encender y apagar sin reiniciar**: ventana «Registro» → «📈 Medir rendimiento» /
  «⏹ Detener medición». «📂 Mediciones» abre la carpeta.
- **Al arrancar**: `MCS_DIAG=1`.
- **Archivo**: `%APPDATA%\MultiCastStudio\logs\diagnostico\rendimiento AAAA-MM-DD HH-MM-SS <modo>.csv`, donde `<modo>` es `legacy` (con `MCS_PERF_LEGACY=1`) u `optimizado`,
  una fila por etapa y segundo.
- **Coste**: apagado, una lectura atómica por punto de medida. Encendido, `Instant::now()` y un
  mutex sin contención por muestra, más el hilo `diagnostico`, que cada segundo resume y escribe
  y cada 15 s busca hilos nuevos (~0,1–0,4 % de CPU total).
- **Privacidad**: solo nombres de etapas y números. Los hilos de destino RTMP llevan el nombre
  que puso el usuario, y en el CSV aparecen como `rtmp-destino`. No incluye claves, URL, tokens
  ni contenido.

### Columnas

`hora,t_s,etapa,tipo,muestras,prom_ms,p95_ms,max_ms,bytes,descartados,cola_max,cpu_pct,ram_mb`

| `tipo` | Significado |
|---|---|
| `cpu` | trabajo del hilo en la CPU |
| `gpu` | ejecución real en la GPU (marcas de tiempo `TIMESTAMP_QUERY`). **No** es el tiempo de envío de comandos |
| `espera` | hilo bloqueado (GPU, siguiente fotograma de captura) |
| `io` | escritura a tubería o socket (incluye el bloqueo si el otro lado no lee) |
| `total` | vuelta completa del compositor |
| `contador` | sucesos (`muestras`), descartes y máximo de cola |
| `uso` | `cpu_pct` (y `ram_mb` en procesos) de la app, de cada hilo por nombre y de cada proceso hijo |

### Etapas

| Etapa | Qué mide |
|---|---|
| `captura.espera_fotograma` | `AcquireNextFrame` hasta recibir uno (espera) |
| `captura.copia_a_ram` | mapa GPU→RAM + copias del fotograma de captura (bytes) |
| `captura.cursor` | dibujar el cursor en la CPU |
| `captura.sin_usar` | fotogramas publicados que el compositor no llegó a usar (descartados) |
| `compositor.preparacion` | config, lista de dibujo y subidas (CPU) |
| `compositor.subida_texturas` | cada `write_texture` (bytes) |
| `compositor.envio_comandos` | codificar y enviar los comandos (CPU, **no** GPU) |
| `compositor.gpu_escena`, `compositor.gpu_nv12` | tiempo de GPU de la composición y de la conversión |
| `compositor.espera_gpu_lectura` | `map_async` + `poll(wait)` (espera) |
| `compositor.copia_nv12` | copia del NV12 mapeado a la RAM (bytes) |
| `compositor.fotograma_total` | vuelta completa |
| `compositor.atraso_reloj` | vueltas más largas que un fotograma |
| `salida.cola_video`, `salida.cola_audio` | cola hacia el codificador (máximo) y descartes por cola llena |
| `ffmpeg.escritura_video`, `ffmpeg.escritura_audio` | escritura a FFmpeg (bytes, bloqueos) |
| `ffmpeg.video_repetidos`, `ffmpeg.video_omitidos` | correcciones del reloj de pared |
| `ffmpeg.lectura_salida` | bytes codificados recibidos de FFmpeg |
| `salida.cola_sesion` | cola de cada sesión (grabación, emisión) |
| `grabacion.escritura` | escritura al FFmpeg de grabación |
| `rtmp.envio`, `rtmp.cola` | envío por paquete, cola por destino y descartes (subida lenta o atraso > 2 s) |
| `interfaz.fotograma` | duración de `ui()` y redibujos por segundo |
| `interfaz.causa.<archivo:línea>` | quién pidió cada redibujo (de egui) |
| `diagnostico.escritura` | coste del propio diagnóstico |
| `cpu.app_total`, `cpu.hilo.<nombre>`, `cpu.proceso_hijo.<exe>` | uso de CPU por ciclos, % del equipo |

Herramienta de análisis: [herramientas/resumen.py](herramientas/resumen.py) (solo biblioteca
estándar). Resume un CSV o compara varios.

## 4. Archivos modificados

| Archivo | Cambio |
|---|---|
| `src/diag.rs` (nuevo) | diagnóstico: etapas, CSV, CPU por ciclos de hilos y procesos hijos, causas de redibujo, `MCS_PERF_LEGACY`, pruebas |
| `src/main.rs` | `mod diag`; pide `TIMESTAMP_QUERY` si el adaptador lo tiene (el resto, como eframe por defecto); `MCS_DIAG=1`; nombre del hilo principal |
| `src/compositor.rs` | puntos de medida, marcas de tiempo de GPU, `render()` escribe en un búfer reutilizable, `Nv12Pool` (+ prueba) |
| `src/app.rs` | botones de medición en «Registro»; medida de `ui()` y causas; **un** redibujo por fotograma de vista previa |
| `src/output.rs` | medidas en el hub, escritura a FFmpeg, reparto, sesiones y RTMP; nombres de hilos; `timestamp`/`clock_hms` |
| `src/dxgicap.rs` | medidas de espera, copia y cursor |
| `src/sources.rs` | contador de fotogramas sin usar; nombres de hilos de fuentes FFmpeg |
| `src/selftest.rs` | `MCS_SELFTEST_ENCODER=nvenc`, `MCS_SELFTEST_SCENE` |
| `Cargo.toml` | características de `windows`: ToolHelp, ProcessStatus, WindowsProgramming |
| `docs/performance/*` | esta documentación y `resumen.py` |

## 5. Comprobaciones

| Comprobación | Resultado |
|---|---|
| `cargo check` | sin errores ni avisos |
| `cargo clippy` | 0 errores; 15 avisos, **todos anteriores a esta fase** (en `audio.rs`, `browser.rs`, `config.rs`, `hotkeys.rs`, `obsimport.rs`, `output.rs`, `sources.rs`, y el número de argumentos de `compositor::spawn`). Los 2 avisos del código nuevo están corregidos. Se instaló el componente `clippy`, que faltaba |
| `cargo fmt --check` | **falla en todo el proyecto desde antes**: el código nunca se formateó con rustfmt y no hay `rustfmt.toml` (con cualquier ancho de línea siguen saliendo 91 o más bloques). Reformatear todo queda fuera de esta fase. `src/diag.rs` está formateado (`max_width=200`, `use_small_heuristics=Max`) |
| `cargo test` | 18 pasan (3 nuevas del diagnóstico + 1 de `Nv12Pool`), 17 ignoradas |
| Pruebas ignoradas de red y sincronía | `rtmp_local`, `rtmps_local`, `av_sync_with_stalls`, `slow_upload_keeps_latency_bounded` y `bitrate_display_no_spikes` pasan |
| Autoprueba (1080p60 NVENC, emisión + grabación, cambios de escena) | 0 fotogramas perdidos, 60 FPS en emisión y grabación, `drop 0` |
| Memoria con el diagnóstico encendido | estable: ~450 MB tras el arranque, sin crecimiento sostenido |

## 6. Optimizaciones realizadas

Las dos están respaldadas por una medición y se pueden desactivar con `MCS_PERF_LEGACY=1`, para
comparar con el mismo ejecutable.

1. **Un solo redibujo de la interfaz por fotograma de vista previa** (`app.rs`).
   `ctx.request_repaint()` hace que egui dibuje dos fotogramas: según su código, «para que se
   asiente». Con la vista previa a 30 FPS, la interfaz iba a 56–58. Ahora se pide con
   `request_repaint_after(1 ms)`, que dibuja uno. La vista previa sigue a los mismos FPS; los
   clics, el ratón y el chat siguen redibujando como antes.
2. **Búferes NV12 reutilizables** (`compositor.rs`, `Nv12Pool`). Antes se reservaba un `Vec`
   nuevo de 3,1 MB por fotograma, 60 veces por segundo: memoria nueva que Windows entrega
   puesta a cero. Ahora se reutiliza uno cuando el codificador ya lo soltó.
   - **Acotado**: hasta 8 búferes, ~25 MB a 1080p, liberados al parar las salidas.
   - Si están todos en uso, se reserva uno suelto como antes, sin colas nuevas.
   - Ni retraso añadido ni cambios en el contenido.

### Comparación A/B (mismo ejecutable, ejecuciones alternadas A1, B1, A2, B2)

| Métrica (tramo estable de 28 s) | A1 antes | A2 antes | B1 después | B2 después |
|---|---:|---:|---:|---:|
| CPU de la app, % del equipo | 8,04 | 7,32 | 6,55 | 6,40 |
| FFmpeg | 1,55 | 1,32 | 1,27 | 1,36 |
| Hilo de la interfaz | 1,02 | 1,10 | 0,57 | 0,59 |
| Hilo del compositor | 1,97 | 1,83 | 1,66 | 1,65 |
| Hilo de escritura a FFmpeg | 0,43 | 0,34 | 0,21 | 0,20 |
| Redibujos de interfaz/s | 56,2 | 58,4 | 28,3 | 28,4 |
| Copia NV12 (ms/fotograma) | 1,37 | 1,06 | 0,61 | 0,58 |
| Fotogramas perdidos | 0 | 0 | 0 | 0 |
| CPU-segundos de la ejecución completa (contados desde fuera) | 55,1 | 51,6 | 45,9 | 41,2 |

En este escenario la app baja de ~7,7 % a ~6,5 % de la CPU total, unos **−1,2 puntos (−16 %)**.
Son dos ejecuciones por variante en un escenario sintético. Falta confirmarlo con Minecraft
(sección 8).

## 7. Riesgos y limitaciones

- **Marcas de tiempo de GPU**: el dispositivo de wgpu se crea pidiendo además `TIMESTAMP_QUERY`,
  solo si el adaptador lo tiene. Es el único cambio en la creación del dispositivo (el resto es
  la configuración por defecto de eframe). Las marcas solo se escriben con el diagnóstico
  encendido.
- **Interfaz a los FPS de la vista previa**: si alguien quiere la interfaz más fluida durante la
  emisión, que suba «FPS de la vista previa» en Ajustes. Así debía funcionar ese ajuste desde
  el principio.
- **Memoria del `Nv12Pool`**: hasta ~25 MB más mientras hay salidas activas (en la práctica la
  RAM total quedó igual o por debajo, porque se evita reservar memoria nueva sin parar).
- **Coste del diagnóstico encendido**: ~0,1–0,4 % de CPU total, sobre todo por la instantánea de
  hilos del sistema (30–60 ms cada 15 s). Al medir, comparar siempre con el diagnóstico
  encendido en ambas variantes.
- **Precisión de la CPU por hilo**: cuenta ciclos a la frecuencia nominal (TSC invariable). Los
  hilos sin nombre (controlador, WebView2, audio) no se pueden repartir más sin ETW.
- **No se midió con Minecraft**: la captura de ventana de un juego a 60 FPS copia más datos
  que la prueba (32 fotogramas/s de captura).
- **No se tocaron**: FFmpeg, la captura, el audio, las transiciones, la grabación, el RTMP, el
  multistream ni el codificador compartido (solo puntos de medida y nombres de hilos).

## 8. Prueba de rendimiento reproducible

### A. Con Minecraft (la que importa)

1. Preparar el equipo:
   - Cerrar el resto de programas.
   - En Minecraft: mismo mundo y semilla, mismos ajustes (distancia de renderizado, límite de
     FPS) y misma posición, quieto o con el mismo recorrido.
2. Configurar MultiCast:
   - 1920 × 1080, 60 FPS, NVENC, 8000 kb/s.
   - Grabar a archivo y **sin emitir** (o emitir a un servidor local de pruebas).
3. Variante **A (antes)**:
   ```powershell
   $env:MCS_PERF_LEGACY = "1"; $env:MCS_DIAG = "1"; & "C:\ruta\a\MultiCastStudio.exe"
   ```
4. Grabar 3 minutos.
5. Cerrar la app: el CSV ya está escrito.
6. Variante **B (después)**:
   ```powershell
   Remove-Item Env:MCS_PERF_LEGACY; $env:MCS_DIAG = "1"; & "C:\ruta\a\MultiCastStudio.exe"
   ```
7. Repetir **A, B, A, B** (alternadas, para repartir el calentamiento y la variación del juego).
8. Comparar, quitando el arranque y el final:
   ```powershell
   python docs\performance\herramientas\resumen.py a1.csv b1.csv a2.csv b2.csv --desde 30 --hasta 170
   ```
9. Para comparar con OBS: medir también el **juego solo** y el **juego con OBS** en las mismas
   condiciones, con varias sesiones de cada uno, y comparar la calidad de las grabaciones
   (VMAF) antes de comparar el uso del codificador.

### B. Laboratorio (sin juego, automático)

Importa las escenas de OBS (solo lectura) y emite y graba **solo a archivos**. Abre un vídeo de
prueba en una ventana pequeña para que la captura reciba fotogramas:

```powershell
Start-Process ffplay -ArgumentList '-loglevel quiet -an -noborder -left 0 -top 0 -x 640 -y 360 -f lavfi -i testsrc2=s=1920x1080:r=60'
$env:MCS_PERF_LEGACY = "0"; $env:MCS_DIAG = "1"; $env:MCS_SELFTEST_MODE = "obs"; $env:MCS_SELFTEST_HOLD = "30"; $env:MCS_SELFTEST_SCENE = "Escritorio"; $env:MCS_SELFTEST_ENCODER = "nvenc"; $env:MCS_CONFIG_DIR = "$env:TEMP\mcs_bench"; $env:MCS_SELFTEST_DIR = "$env:TEMP\mcs_bench_out"; & "C:\ruta\a\MultiCastStudio.exe"
```

El CSV queda en `%TEMP%\mcs_bench\logs\diagnostico\`. El tramo estable va de t = 24 s a t = 52 s.
Con la sesión de Windows bloqueada la captura no recibe fotogramas: hacerlo con la sesión
desbloqueada.

## 9. Propuestas que cambian la arquitectura (requieren aprobación)

Ninguna está implementada. Por orden de impacto esperado según las mediciones:

1. **Captura sin pasar por la RAM.**
   - La captura DXGI ya es una textura D3D11 en la misma GPU. Se puede abrir como textura de
     wgpu de una de dos formas:
     - Con wgpu sobre **DX12**, que también evitaría el backend Vulkan donde ocurrió el
       «se perdió la GPU».
     - Con Vulkan e `external_memory_win32`.
   - El cursor pasaría a dibujarse en la GPU.
   - Ahorro estimado: el hilo de captura (~0,8–1 %), parte de las subidas y ~1 GB/s de ancho de
     banda de memoria a 1080p60.
   - Requiere código `unsafe` de interoperabilidad (wgpu-hal) y sincronización con *keyed mutex*.
     Hay que probarlo bien con juegos a pantalla completa.
2. **Codificación sin copia NV12 a la RAM**: entregar texturas a NVENC. Exige usar FFmpeg como
   biblioteca (libavcodec con `hw_frames` D3D11/CUDA) en vez de la tubería, o el SDK de NVENC.
   - Ahorraría la copia NV12, la tubería y buena parte de la CPU del proceso FFmpeg (~1,3 %).
   - Sigue usando FFmpeg, pero cambia cómo se integra.
3. **Lectura NV12 en cascada** (2–3 búferes: leer el fotograma N−1 mientras se dibuja el N).
   - Quita la espera de ~1 ms por fotograma del compositor.
   - **Añade un fotograma (16,7 ms) de latencia** a la salida.
   - Casi no cambia la CPU; solo da margen al compositor.
4. **Reutilizar los búferes de captura** (bajo riesgo, sin cambio de arquitectura). Hoy cada
   fotograma de captura se copia a un `Vec` nuevo. Antes de hacerlo, separar en la medición
   cuánto de `captura.copia_a_ram` es la copia del controlador (inevitable sin la propuesta 1)
   y cuánto la copia extra.
5. **Repartir los «hilos sin nombre»** (2,8–3,2 %) con un muestreo de Windows Performance
   Recorder (ETW) durante una partida, para saber cuánto es del controlador, de WebView2 y del
   audio.
