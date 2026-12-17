# Plan de pruebas y resultados (0.2.0-beta.1)

Equipo: i5-10400T, GTX 1650 SUPER (NVENC), 16 GB, Windows 10 Pro 19045. Fecha: 2026-12-16.
Ninguna prueba emitió a plataformas reales: destinos de **archivo** (mismo camino que un destino
de red por FFmpeg `tee`) o **servidores RTMP/RTMPS locales**.

## Comprobaciones de código

| Comprobación | Resultado |
|---|---|
| `cargo check` | ✅ sin avisos |
| `cargo clippy` | ✅ 15 avisos, los mismos que antes de la fase (audio, browser, config, hotkeys, obsimport, output, sources, compositor). `--all-targets`: 23 (antes 25; se corrigieron 2 de la fase 1) |
| `cargo fmt --check` | ⚠ falla en todo el proyecto **desde antes** (nunca se formateó con rustfmt; no hay `rustfmt.toml`). No se reformateó en masa. Los archivos nuevos (`update.rs`, `report.rs`, `diag.rs`, `examples/firmar_version.rs`) están formateados (`max_width=200`, `use_small_heuristics=Max`) |
| `cargo test` | ✅ 25 pasan, 17 ignoradas (red, hardware o equipo concreto) |
| Pruebas `--ignored` de red | ✅ `rtmp_local_with_reconnect`, `rtmps_local`, `slow_upload_keeps_latency_bounded`, `av_sync_with_stalls`, `bitrate_display_no_spikes` (5/5) |

Pruebas nuevas: `update::tests` (4: versiones SemVer con beta; firma correcta, alterada, otra
clave, URL sin https, nombre con carpetas; descarga cortada → reanudación → verificación;
instalador alterado → descartado), `report::tests` (2: limpieza de secretos; `.zip` real sin
secretos), `output::beta_tests` (nombres de grabación únicos, carpeta no válida, espacio libre).

## Pruebas funcionales

| # | Prueba | Resultado | Evidencia |
|---|---|---|---|
| 1 | Grabación de 30 min | ✅ | Dentro de la prueba de 60 min |
| 2 | Grabación de 60 min | ✅ 0 fotogramas perdidos en 216 190 (60 FPS, `drop 0 dup 0`); MKV de 3 611 s / 3,68 GB legible con ffprobe | `MCS_SELFTEST_MODE=obs MCS_SELFTEST_HOLD=3600`, escenas reales importadas, 1080p60 NVENC 8000 |
| 3 | Emisión de 30 min a destino local | ✅ 60 min: `stream_a.flv` y `stream_b.flv` de 3 615 s, 60 FPS, sin descartes | Misma prueba (destinos de archivo por `tee`) |
| 4 | Emisión a dos destinos locales | ✅ | `stream_a.flv` y `stream_b.flv` en la misma prueba; además 40 archivos en la prueba de ciclos |
| 5 | Grabación + emisión a la vez | ✅ | Prueba de 60 min y ciclos (codificador compartido) |
| 6 | Cambios de escena repetidos | ✅ | Modo ciclos: 80 cambios (4 por ciclo) con emisión y grabación activas, 0 fotogramas perdidos |
| 7 | Iniciar y detener repetido | ✅ | `MCS_SELFTEST_CYCLES=20`: 20 grabaciones válidas (ffprobe, 4,8 s de media), 40 archivos de emisión, ninguno vacío |
| 8 | Pérdida de conexión | ✅ | `rtmp_local_with_reconnect`: el servidor local se corta a mitad y la emisión se reconecta sola |
| 9 | Fallo de FFmpeg | ✅ | Se mató el FFmpeg de la grabación a los 7 s: la app avisó «terminó (código -1)», no se colgó, la emisión siguió y el MKV se pudo leer hasta el corte (227 fotogramas) |
| 10 | Crecimiento de memoria | ✅ estable: 490 MB (1 min), 495 (20 min), 463 (30 min), 462 (40 min), 477 MB (58 min); sin crecimiento sostenido. Ciclos: 400 → 468 MB (se llena el pool de búferes) | `ram_mb` del CSV de diagnóstico, cada segundo |
| — | Configuración ilegible | ✅ | Copia `config.json.ilegible-<fecha>` con el contenido original y aviso `[CONFIG]` en el registro |
| — | Clave cifrada de otro usuario o equipo | ✅ | Tras abrir y cerrar la app, `key_enc` intacto y aviso en el registro |
| — | Carpeta de grabación no válida, sin permisos o sin espacio | ✅ parcial | Prueba unitaria `prepare_recording` (archivo en lugar de carpeta, unidad inexistente). Sin espacio y sin permisos: revisión de código; **pendiente de prueba manual** |
| — | Fallo de autenticación / servidor no disponible | ⚠ revisión de código | Reintento con esperas 2/4/8/15 s y límite de 30; ahora para a los 3 intentos si se rechaza la clave. **Pendiente** de prueba con un servidor que rechace la clave |
| — | Cierre de la app durante una grabación | ✅ | Pide confirmación; `on_exit` espera a que FFmpeg cierre el archivo (hasta 12 s). Prueba de ciclos y de config: cierre limpio |

Cómo repetirlas:

```powershell
$env:MCS_CONFIG_DIR="$env:TEMP\mcs_t"; $env:MCS_SELFTEST_DIR="$env:TEMP\mcs_t_out"; $env:MCS_SELFTEST_MODE="obs"; $env:MCS_SELFTEST_ENCODER="nvenc"
$env:MCS_SELFTEST_HOLD="3600"; $env:MCS_DIAG="1"; .\MultiCastStudio.exe      # larga
$env:MCS_SELFTEST_CYCLES="20"; .\MultiCastStudio.exe                         # ciclos
cargo test -- --ignored rtmp_local_with_reconnect rtmps_local slow_upload_keeps_latency_bounded av_sync_with_stalls bitrate_display_no_spikes
```

(El modo `obs` importa la colección de OBS del equipo **solo leyendo** y cambia los destinos por
archivos antes de emitir.)

## Instalación

| Prueba | Resultado |
|---|---|
| Generar el instalador real | ✅ `dist\MultiCastStudio-0.2.0-beta.1-Setup.exe` (Inno Setup 6) |
| Rechazo con MultiCast abierto | ✅ modo silencioso: código 1, no instaló nada |
| Instalación inicial (0.2.0-beta.0 de prueba, silenciosa, sin admin) | ✅ código 0; 1 entrada «MultiCast Studio 0.2.0-beta.0», editor TecniStudio; exe, menú Inicio y escritorio creados |
| Actualización a 0.2.0-beta.1 | ✅ código 0; sigue habiendo **1** entrada, ahora 0.2.0-beta.1; el exe instalado es idéntico al portable (SHA-256) |
| La versión instalada arranca y cierra | ✅ |
| Conservación de la configuración | ✅ `%APPDATA%\MultiCastStudio` no se toca (la configuración real del equipo siguió válida: 7 escenas, 3 destinos, clave descifrada sin avisos) |
| Desinstalación | ✅ código 0; 0 entradas; carpeta, menú Inicio y acceso del escritorio eliminados |
| Temporales | ✅ el desinstalador de Inno deja `is-*-uninstall.tmp` en `%TEMP%` y lo borra Windows en el siguiente arranque (comportamiento normal de Inno Setup) |

No hay una máquina Windows limpia disponible: **pendiente de validación externa** (Windows 10 y
11 limpios, sin FFmpeg ni WebView2, usuario sin administrador).

## Artefactos probados

| Archivo | SHA-256 | Tamaño |
|---|---|---|
| `MultiCastStudio-0.2.0-beta.1-Setup.exe` | `57CC876BA5785312BFBA5F4C19617FB95779FFC66B12D85AFB20D0B735E2B49D` | 7 606 826 |
| `MultiCastStudio-0.2.0-beta.1-portable.exe` | `BD3E241BD36B912DC41AA839D3E82C8D58294D67EE961D06831673B1C799288A` | 18 497 024 |

Las pruebas de 60 min, de fallo de FFmpeg y de configuración se hicieron con la compilación
anterior a tres cambios: el límite de reintentos ante una clave rechazada, el modo de prueba
`MCS_SELFTEST_CYCLES` y movimientos de código sin efecto. La compilación final pasó la autoprueba
corta (60 FPS, 0 perdidos, 2 destinos + grabación), los ciclos, las pruebas de red y la instalación.
