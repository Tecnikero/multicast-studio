# Problemas conocidos y limitaciones (0.2.0-beta.1)

## Distribución
- **Actualizaciones sin canal público**: el repositorio es privado, así que la comprobación
  automática falla (en silencio, queda en el registro) hasta que se elija un canal (UPDATES.md).
- **Instalador sin firma Authenticode**: Windows SmartScreen mostrará «Windows protegió su PC» →
  «Más información» → «Ejecutar de todas formas». La integridad de las actualizaciones no depende
  de esto (firma Ed25519 propia); para la versión pública hace falta un certificado de firma de código.
- **FFmpeg no viene incluido**: hay que instalarlo (`winget install Gyan.FFmpeg`). La app avisa al
  arrancar si no lo encuentra.
- Probado solo en el equipo de desarrollo (Windows 10 Pro 19045, GTX 1650 SUPER). Falta una
  máquina limpia, Windows 11, GPU AMD/Intel y equipos sin NVENC.

## Seguridad
- Destinos personalizados que no son RTMP/RTMPS (p. ej. SRT): su URL con la clave queda en la
  línea de comandos de FFmpeg.
- Twitch, YouTube y Trovo usan por defecto `rtmp://` sin cifrar (se puede cambiar a `rtmps://`).
- URLs de widgets con token guardadas en claro en `config.json`.

## Grabación
- Si se cierra MultiCast a la fuerza (Administrador de tareas, corte de luz), el MKV se puede
  reproducir hasta el último momento escrito, pero sin índice (el reproductor puede tardar en
  saltar). MP4 usa fragmentos y también se puede recuperar. Recomendado: MKV (por defecto).
- La comprobación de espacio libre es cada 5 s: un disco que se llena de golpe por otro programa
  puede cortar la grabación con error antes de que se cierre de forma ordenada.

## Emisión
- La reconexión reintenta con esperas de 2, 4, 8 y 15 s, hasta 30 intentos (~7 min) por corte;
  si el servidor rechaza la clave, se detiene a los 3 intentos.
- No se ha probado contra plataformas reales en esta fase (solo servidores locales y archivos).

## Rendimiento
- La captura copia cada fotograma de la GPU a la RAM y de vuelta (ver docs/performance). Las
  mejoras de arquitectura (captura sin pasar por la RAM, NVENC con texturas) están propuestas,
  no implementadas.
- No se ha validado aún la comparación A/B con Minecraft.

## Interfaz
- Textos solo en español.
- «Más tarde» en una actualización la oculta solo hasta el próximo inicio.

## Acceso por invitación
- La revocación no es inmediata para equipos sin conexión: el acceso dura hasta que caduque la
  autorización (máx. 30 días desde la última renovación). Ver ACCESS_SYSTEM.md.
- Reinstalar Windows o borrar `%APPDATA%\MultiCastStudio` exige volver a activar (consume otra
  plaza del código; el administrador puede liberar la anterior).
- Al ser software MIT, quien recompile puede quitar la comprobación: es control de acceso, no DRM.
- Comparte proyecto Supabase con TecniLauncher: cuotas, caídas y secretos de Edge Functions
  compartidos (SHARED_PROJECT.md §3).
