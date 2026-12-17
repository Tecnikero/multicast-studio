# Seguridad: credenciales y privacidad

## Auditoría (0.2.0-beta.1)

| Lugar | Estado | Detalle |
|---|---|---|
| Configuración (`config.json`) | ✅ | Las claves de transmisión se guardan **cifradas con DPAPI** (`key_enc`, ligado al usuario de Windows); la clave en claro solo existe en memoria (`#[serde(skip)]`). Nunca hubo claves en texto plano en disco, así que no hace falta migrar. |
| Configuración ilegible | ✅ corregido | Antes, un `config.json` corrupto se sustituía por uno vacío en el siguiente guardado. Ahora se guarda una copia `config.json.ilegible-<fecha>` antes de seguir. |
| Clave que no se puede descifrar | ✅ corregido | Antes, si la configuración venía de otro usuario o equipo, la clave cifrada se **borraba** al guardar. Ahora se conserva hasta que el usuario escriba otra y queda un aviso en el registro. |
| Archivos temporales | ✅ | `config.json.tmp` (escritura atómica) solo lleva claves cifradas. No hay otros temporales con secretos. |
| Registros (`logs\`) | ✅ | Las líneas de FFmpeg y de los destinos RTMP pasan por `mask()`, que sustituye cada clave activa por `••••••`. Las URL de las fuentes de navegador no se registran. |
| Mensajes de error | ✅ | Los errores de conexión se generan a partir del servidor, sin la clave, y también pasan por `mask()`. |
| CSV de rendimiento | ✅ | Solo etapas y números. Los hilos de destino aparecen como `rtmp-destino`, sin el nombre del destino. |
| Paquete de diagnóstico | ✅ nuevo | Se limpia otra vez: claves de los destinos, rutas y parámetros de cualquier URL, `token=`/`key=`/`bid=`…, correos, carpeta personal y nombre de usuario. Incluye un resumen de la configuración con solo números y tipos (sin nombres, URL ni rutas). Probado con un `.zip` real (`report::tests`). |
| Argumentos de procesos hijos | ✅ RTMP/RTMPS · ⚠ otros | Los destinos RTMP/RTMPS (todas las plataformas) usan el cliente RTMP propio **dentro del proceso**: la clave **no** aparece en la línea de comandos. Los destinos personalizados con otros protocolos (p. ej. `srt://`) pasan por FFmpeg `tee` y su URL sí queda en sus argumentos (visibles para otros procesos del mismo usuario). Documentado en KNOWN_ISSUES. |
| Variables de entorno | ✅ | Ninguna lleva credenciales (`MCS_*` son opciones de prueba y diagnóstico). |
| Transporte RTMP | ⚠ | RTMPS (TLS, certificado verificado por Windows) para Kick, Facebook y cualquier `rtmps://`. Twitch, YouTube y Trovo vienen por defecto con `rtmp://` **sin cifrar** (como en la configuración clásica de OBS): la clave viaja en claro. Se puede poner su servidor `rtmps://` a mano; cambiar los valores por defecto queda pendiente de probar con cuentas reales. |
| URLs de widgets/alertas con token | ⚠ | Las fuentes de navegador (p. ej. alertas con `?bid=…`) se guardan **en claro** en `config.json` (carpeta del usuario, protegida por los permisos de Windows). No salen en registros ni en el paquete de diagnóstico. Cifrarlas queda para una próxima versión. |
| Actualizaciones | ✅ nuevo | Manifiesto firmado con Ed25519 + SHA-256 firmado del instalador; ver UPDATES.md. No hay tokens en el código. |
| Telemetría | ✅ | No hay. Lo único automático es la consulta de versión (desactivable) y no envía datos del usuario: solo el User-Agent `MultiCastStudio/<versión>`. |

## Comprobaciones hechas

- `git grep` de patrones de secretos (`live_`, `sk_`, `token`, `password`, `bid=`) en el diff de la
  fase: sin coincidencias reales. La clave privada de firma está **fuera** del repositorio.
- Pruebas automáticas: `report::tests::sanitize_*`, `report::tests::package_is_zipped_and_clean`.
- Prueba con la app: configuración ilegible y clave ajena (ver TEST_PLAN.md).
- Durante las pruebas no se mostraron ni se registraron claves: todas usan destinos de archivo o
  servidores locales.

## Recomendaciones para los testers

- Usar `rtmps://` cuando la plataforma lo ofrezca.
- Antes de pasar un paquete de diagnóstico, abrir el `.zip` y revisarlo.
- Si se filtra una clave, regenerarla en la plataforma; MultiCast no puede revocarla.
