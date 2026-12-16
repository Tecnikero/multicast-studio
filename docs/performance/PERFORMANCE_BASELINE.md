# Línea base de rendimiento

Mediciones de referencia **antes** de las optimizaciones de la fase 1, y sus limitaciones.
El trabajo de la fase está en [FASE1_INSTRUMENTACION.md](FASE1_INSTRUMENTACION.md).

## Equipo de referencia

| | |
|---|---|
| CPU | Intel Core i5-10400T, 6 núcleos / 12 hilos, 2,0 GHz nominal |
| GPU | NVIDIA GTX 1650 SUPER (controlador 621.47; wgpu sobre Vulkan) |
| RAM | 16 GB |
| Sistema | Windows 10 Pro 19045 |

## 1. Prueba original con Minecraft (medida por el usuario)

Tres sesiones de Minecraft vanilla: el juego solo, el juego con OBS grabando y el juego con
MultiCast grabando. Ambos programas grabaron H.264 1920 × 1080, ~60 FPS y ~8 Mbps de vídeo.

| Métrica | Minecraft solo | OBS | MultiCast |
|---|---:|---:|---:|
| CPU total | 36,5 % | 35,0 % | 44,1 % |
| GPU | 70,0 % | 77,7 % | 70,5 % |
| RAM total | 11,68 GB | 13,01 GB | 12,25 GB |
| Temperatura GPU | 70,2 °C | 73,3 °C | 70,2 °C |
| Potencia GPU | 81,2 W | 87,9 W | 73,3 W |
| Motor de codificación | 0 % | 32,4 % | 13,5 % |

### Limitaciones de estos datos

- **Una sola sesión por caso.** La carga del juego varía entre sesiones (zona del mundo,
  generación de chunks, entidades): OBS aparece por **debajo** del juego solo (35,0 % frente a
  36,5 %), lo que indica que la variación entre sesiones es del mismo orden que lo que se quiere
  medir.
- **Son métricas de todo el sistema**, no del programa: no separan el juego, el programa, sus
  procesos hijos (FFmpeg, WebView2) ni el resto de Windows.
- **No demuestran causalidad.** Con estos datos solo se puede decir que la sesión con MultiCast
  tuvo ~7,6 puntos más de CPU total que la del juego solo.
- **El «motor de codificación» no compara eficiencia.** OBS usó 32,4 % del codificador NVENC y
  MultiCast 13,5 %. La diferencia puede venir de ajustes distintos: MultiCast usa NVENC
  `preset p4`, `tune ll` (baja latencia), CBR. OBS por defecto usa un preset de más calidad
  y puede activar *look-ahead* o *psycho-visual tuning*. Antes de sacar conclusiones hay que
  comparar la **calidad** de ambas grabaciones (por ejemplo VMAF con la misma escena).
- Grabación local, sin emisión: no incluye la red.

## 2. Línea base de laboratorio (esta fase)

Para tener una comparación reproducible se usó la autoprueba de la app (`MCS_SELFTEST_MODE=obs`):

- Importa la colección de escenas de OBS del usuario. Solo la lee y no la modifica.
- Emite y graba **a archivos**, nunca a la red.
- Usa la escena «Escritorio»: captura de pantalla 1080p más 5 superposiciones de navegador.
- Mide 28 s de tramo estable.
- Como «juego» usa un vídeo de prueba de 60 FPS (`ffplay testsrc2`) en una ventana de 640 × 360,
  para que la captura de pantalla reciba fotogramas.
- Lienzo 1920 × 1080 a 60 FPS, NVENC, 8000 kb/s, emisión + grabación a la vez (codificador
  compartido).

Con el mismo ejecutable y `MCS_PERF_LEGACY=1` (el comportamiento de antes de la fase), dos
ejecuciones:

| Métrica (tramo estable) | Ejecución A1 | Ejecución A2 |
|---|---:|---:|
| CPU de la app (todos sus hilos), % del total del equipo | 8,04 % | 7,32 % |
| CPU de FFmpeg (proceso hijo) | 1,55 % | 1,32 % |
| Hilo de la interfaz | 1,02 % | 1,10 % |
| Hilo del compositor | 1,97 % | 1,83 % |
| Hilo de captura DXGI | 1,01 % | 0,80 % |
| Hilos sin nombre (controlador, WebView2, audio…) | 3,23 % | 2,88 % |
| Fotogramas de la interfaz por segundo | 56,2 | 58,4 |
| Copia NV12 por fotograma (prom.) | 1,37 ms | 1,06 ms |
| Copia de captura a RAM por fotograma (prom.) | 4,82 ms | 3,64 ms |
| Fotogramas perdidos | 0 | 0 |

App + FFmpeg ≈ 8,9–9,6 % del total en este escenario sintético. Es del mismo orden que los
+7,6 puntos de la prueba con Minecraft, pero **no** son el mismo escenario: Minecraft se
captura como ventana (otro recorte, otra frecuencia de fotogramas) y la escena «Juego» tiene
otras superposiciones.

### Limitaciones de la línea base de laboratorio

- Dos ejecuciones por variante; la diferencia entre A1 y A2 (0,7 puntos) da una idea del ruido.
- El equipo estaba en uso normal durante las pruebas.
- La captura de pantalla de DXGI solo entrega fotogramas cuando algo cambia en el monitor: con el
  vídeo de prueba llegaban ~32 por segundo. Un juego a pantalla completa entrega hasta 60.
- Con la sesión de Windows **bloqueada** no llegan fotogramas de captura: las mediciones con la
  pantalla bloqueada no sirven para la captura.
- El % de CPU es sobre los 12 hilos lógicos, como en el Administrador de tareas, y se calcula con
  **ciclos** de CPU (`QueryThreadCycleTime`) a la frecuencia nominal de 1992 MHz. No usa los
  tiempos por ticks de 15,6 ms, que inflan los hilos que despierta un temporizador.
