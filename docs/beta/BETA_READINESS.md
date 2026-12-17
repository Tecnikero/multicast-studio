# Preparación para la beta cerrada: MultiCast Studio 0.2.0-beta.1

**Clasificación: CONDITIONAL.** No hay fallos críticos de seguridad, instalación ni pérdida de datos. Faltan el canal de distribución, la prueba en una máquina limpia y la custodia de la clave de firma.

Commit base de la fase 1: `42223e6` (+ `335f92f`), rama `main`, sin push. Versión elegida:
`0.2.0-beta.1`, coherente con el historial (`0.1.0` en `Cargo.toml`, sin etiquetas ni releases
publicadas); SemVer ordena `0.2.0-beta.1 < 0.2.0`.

## Matriz

| Requisito | Estado | Evidencia | Riesgo | Acción pendiente |
|---|---|---|---|---|
| Versión visible y beta identificada | ✅ | Barra superior «BETA 0.2.0-beta.1», «ℹ Acerca de», recurso de versión del exe, instalador | — | — |
| Instalador generado y validado | ✅ | `dist\MultiCastStudio-0.2.0-beta.1-Setup.exe` (Inno Setup, por usuario, sin admin) · instalación, actualización y desinstalación probadas en este equipo | Medio: sin máquina limpia | Probar en Windows 10/11 limpios |
| Desinstalación desde Windows | ✅ | TEST_PLAN § Instalación | Bajo | — |
| Actualizar sin perder configuración | ✅ | Configuración fuera de la carpeta del programa; prueba 0.2.0-beta.0 → beta.1 | Bajo | — |
| No reemplazar el ejecutable en uso | ✅ | `AppMutex`: el instalador silencioso devolvió código 1 con la app abierta | Bajo | — |
| Dependencias (VC++, WebView2, FFmpeg) | ✅ / ⚠ | CRT estático (sin VCRUNTIME140); aviso de WebView2 en el instalador y en la app; FFmpeg **no incluido** (licencia GPLv3 revisada; decisión documentada) | Medio: los testers deben instalar FFmpeg | Decidir si incluir FFmpeg (LGPL o GPL con oferta de código) |
| Comprobación de actualizaciones en segundo plano | ✅ | Hilo `actualizaciones`, 20 s tras abrir, desactivable | — | — |
| Firma de metadatos + SHA-256 del instalador | ✅ | Ed25519 (`ed25519-dalek`), clave pública en el exe; `update::tests` (4) | Medio: custodia de la clave privada | Copia de seguridad cifrada de la clave privada |
| Descarga reanudable / fallo sin romper la app | ✅ | Prueba con servidor local que corta a la mitad; instalador alterado → descartado | — | — |
| No actualizar con emisión o grabación activa | ✅ | Botones desactivados mientras hay salidas; el instalador se abre en `on_exit` tras finalizar la grabación | — | — |
| Canal de distribución | ❌ pendiente | Repositorio privado: las releases no son accesibles sin token (UPDATES.md) | **Medio**: sin aviso automático de versiones | Autorizar repositorio público de distribución o alojamiento de TecniStudio |
| Firma Authenticode del instalador | ❌ | No hay certificado | Medio: aviso de SmartScreen | Certificado para la versión pública (no crítico para 5–10 testers) |
| Claves de transmisión cifradas (DPAPI) | ✅ | Ya lo estaban; no hay claves en claro que migrar | — | — |
| Claves fuera de registros, CSV, diagnósticos | ✅ | `mask()`, CSV sin datos privados, paquete limpiado (`report::tests`) | — | — |
| Claves fuera de argumentos de procesos | ✅ / ⚠ | RTMP/RTMPS en el propio proceso; SRT y otros por FFmpeg sí las llevan | Bajo | Documentado |
| No perder la configuración ni las claves | ✅ corregido | Config ilegible → copia; clave no descifrable → se conserva (probado) | — | — |
| Grabación: rutas, permisos, espacio | ✅ | Comprobación previa (carpeta, escritura, ≥ 1 GB), parada ordenada con < 300 MB | Bajo | Prueba manual con disco lleno |
| Grabación: no sobrescribir | ✅ | `-n` en FFmpeg + nombre único (prueba unitaria) | — | — |
| Grabación: confirmar finalización | ✅ | «Guardada» solo con código 0 y tamaño > 0; si no, aviso | — | — |
| Grabación: cierre de la app / FFmpeg caído | ✅ | Confirmación al cerrar; espera de finalización; MKV legible tras matar FFmpeg | — | — |
| Grabación 30/60 min | ✅ | TEST_PLAN #1–2 | — | — |
| Emisión: reconexión con esperas y límite | ✅ | 2/4/8/15 s, máx. 30; para a los 3 si se rechaza la clave; `rtmp_local_with_reconnect` | — | Prueba con plataforma real (manual, autorizada) |
| Emisión 30 min, 2 destinos, + grabación | ✅ | TEST_PLAN #3–5 | — | — |
| Cambios de escena y ciclos | ✅ | 20 ciclos, 80 cambios, 0 perdidos | — | — |
| Memoria estable | ✅ | TEST_PLAN #10 | — | — |
| Paquete de diagnóstico manual | ✅ | «ℹ Acerca de → Generar paquete»: muestra qué incluye y qué no, crea un .zip local, no envía nada | — | — |
| Rendimiento de la fase 1 conservado | ✅ | Optimizaciones activas, diagnóstico apagado por defecto, compilación release (LTO fat) | — | Validación A/B con Minecraft |
| Documentación | ✅ | `docs/beta/` (8 documentos) | — | — |

## Qué falta para poder distribuir

1. **Canal de descarga** autorizado (o enviar el instalador a mano en esta primera ronda).
2. Prueba en una **máquina limpia** (Windows 10 y 11).
3. Copia de seguridad de la **clave privada de firma**.
4. (Recomendado) Una prueba manual con una plataforma real usando tu cuenta.
