# MultiCast Studio 0.2.0-beta.7 (beta cerrada)

## Nuevo
- **Deshacer y rehacer** (Ctrl+Z / Ctrl+Y) en escenas y fuentes: también recupera lo borrado.
- **Menú de clic derecho** en fuentes (en la lista y en la vista previa) y en escenas: duplicar,
  copiar a otra escena, ajustar, centrar, voltear, bloquear, ocultar, eliminar…
- **Grabar siempre que emita** (Ajustes → Grabación): la grabación empieza y termina con el directo.
- **Solo vista previa** (F11): esconde los paneles para ver la escena en grande.
- Tamaño de letra del chat, en Chat → Opciones.
- Si un dispositivo de audio se desconecta, se reconecta solo al volver. También sigue al
  dispositivo predeterminado de Windows si lo cambias.
- Lista de fuentes más clara: iconos de ojo y candado, y nombres más largos.

## Corregido
- La barra de **tamaño de la interfaz** se movía al arrastrarla: ahora el tamaño se aplica al
  soltar, y hay botones − y +.
- Mover un divisor entre paneles con poco espacio podía cerrar la app.
- Guardar cambios o añadir un vídeo podía dar un tirón en el directo.
- Un error temporal de Kick o Twitch cerraba tu sesión.
- Tras varios cortes, el chat tardaba un minuto en volver a conectarse.
- Nombres oscuros del chat que no se leían.

## Rendimiento
- Menos uso de CPU en reposo y en directo: la captura va al ritmo del lienzo y los widgets
  vacíos ya no se copian en cada fotograma.

# MultiCast Studio 0.2.0-beta.6 (beta cerrada)

## Nuevo
- **Ventana «Plataformas»** (Ajustes → Plataformas): cuenta, emisión, canal de chat y clave de
  cada plataforma en un solo sitio. Arriba queda un único botón «Ajustes» con todas las secciones.
- **Clave de emisión automática**: al conectar tu cuenta de Twitch o Kick se trae sola.
- **Emotes en el chat**: Twitch, Kick, BetterTTV, FFZ y 7TV. Se activan en Chat → Opciones.
- Mensajes enviados al momento en tu chat y menos espera al enviarlos.
- Menos retraso en el directo con NVENC, QuickSync y AMF.
- **Más compatibilidad**: si un motor gráfico o el controlador falla, la app prueba otro
  (DirectX 12, Vulkan u OpenGL; se puede elegir en Ajustes → Avanzado). Si el codificador de la
  tarjeta no abre, usa otro o el de CPU. Si la captura DXGI no funciona, usa la de Windows.

## Corregido
- Enviar un mensaje al chat dejaba la app «No responde».
- Cambiar de una escena de juego al escritorio congelaba la imagen y el cursor salía en el
  directo pero no en tu pantalla.
- Las ventanas de diálogo se movían solas al cambiar el tamaño de la ventana.
- «Iniciar sesión» abría la carpeta Documentos.
- Si la ventana deja de responder, el registro guarda dónde se quedó parada para diagnosticarlo.

# MultiCast Studio 0.2.0-beta.5 (beta cerrada)

## Nuevo
- **Escribir en el chat** de Kick y Twitch desde la app: barra abajo del chat con un desplegable
  para elegir a dónde enviar (o a todas). Inicia sesión en Chat → Opciones.
- **Chat de YouTube**: mensajes, Super Chats, miembros y regalos. Basta con el @canal: se conecta
  solo cuando empiezas el directo.
- **Chat de TikTok LIVE** (solo lectura): mensajes, regalos, seguidores y suscripciones.
- Paneles Chat y Eventos más compactos: las opciones están en un menú «Opciones».

# MultiCast Studio 0.2.0-beta.4 (beta cerrada)

## Nuevo
- Aviso de **micrófono silenciado**: franja roja grande sobre la vista previa (no sale en la
  emisión) y un icono en la barra de tareas. Se desactiva en Ajustes → Avanzado.
- Menos consumo con la ventana minimizada (sin emitir): la vista previa casi se detiene.
  Los vídeos de fondo que no se ven ya no gastan CPU en convertirse.

## Corregido
- Pequeños tirones en la emisión: fotogramas repetidos y descartados en pareja por la
  variación normal del reloj del escritorio.

# MultiCast Studio 0.2.0-beta.3 (beta cerrada)

## Corregido
- Copiar y pegar (Ctrl+C, Ctrl+V, Ctrl+X) no funcionaba en ningún campo: URL de servidores,
  claves de emisión, enlaces de widgets, etc. Ya funciona en todos.

# MultiCast Studio 0.2.0-beta.2 (beta cerrada)

## Nuevo
- **Ya no hace falta instalar FFmpeg.** Emisión, grabación, cámaras, vídeos y stinger usan las
  bibliotecas de FFmpeg que vienen con el instalador. Desaparece la opción «Ruta de FFmpeg».
- Botón «Pegar código» en la pantalla de activación.
- Interfaz más sobria: sin emojis, colores neutros y esquinas rectas.

## Corregido
- Con FFmpeg 9 o compilaciones recientes la emisión no arrancaba
  («Error parsing options for input file pipe:0»).
- Juegos en pantalla completa (p. ej. Minecraft) salían en negro en la captura de ventana:
  ahora se cambia sola a la captura de Windows. Puede verse un borde amarillo en Windows 10.
- Los botones de la lista de fuentes se salían del panel.

## Licencia
- Al incluir FFmpeg (build GPL con x264), el programa distribuido se rige por la GPL v3.
  El código fuente está en el repositorio público.

# MultiCast Studio 0.2.0-beta.1 (beta cerrada)

Primera versión para un grupo reducido de usuarios. No es una versión estable.

## Nuevo
- Instalador para Windows (por usuario, sin administrador) con desinstalación desde Windows.
- Versión y aviso de beta visibles; ventana «ℹ Acerca de» con información técnica y estas notas.
- Actualizaciones asistidas: aviso de versión nueva, descarga reanudable y verificada
  (firma Ed25519 + SHA-256) e instalación al cerrar la app. Nunca con una emisión o grabación activa.
- «Generar paquete de diagnóstico»: un .zip en tu equipo con registros limpios (sin claves,
  tokens, correos ni rutas personales). No se envía nada.
- Diagnóstico de rendimiento opcional (Registro → «Medir rendimiento»).

## Acceso por invitación (preparado; se activa al desplegar el servicio)
- Servidor en el proyecto Supabase compartido con TecniLauncher, aislado en el esquema
  `multicast` con un rol propio de mínimo privilegio.
- Pantalla «Bienvenido a MultiCast Studio Beta»: se introduce un código de invitación una vez.
- Tras activar funciona sin conexión; la autorización se renueva sola cada pocos días si hay
  Internet. No se piden cuentas, correos ni datos personales.
- Las actualizaciones siguen funcionando aunque la beta no esté activada.

## Grabación más segura
- Antes de grabar se comprueba la carpeta (que exista o se pueda crear, permisos de escritura)
  y que haya al menos 1 GB libre.
- Nunca se sobrescribe un archivo existente.
- Si el disco baja de 300 MB libres durante la grabación, se cierra el archivo bien antes de fallar.
- Al detener, solo se dice «guardada» si FFmpeg cerró bien y el archivo tiene datos.
- Al cerrar la app se espera a que la grabación quede finalizada; si hay una emisión o grabación
  activa se pide confirmación.

## Claves y configuración
- Si la configuración no se puede leer, se guarda una copia antes de empezar de cero.
- Si una clave cifrada no se puede descifrar (configuración copiada de otro equipo o usuario),
  se conserva en lugar de borrarse; basta con escribirla de nuevo.

## Rendimiento (fase 1)
- La interfaz dibuja un fotograma por fotograma de vista previa (antes, dos).
- Búferes de vídeo reutilizables hacia el codificador.
- En laboratorio: −1,2 puntos de CPU (de ~7,7 % a ~6,5 %), sin fotogramas perdidos.

## Otros
- El ejecutable ya no necesita el paquete Visual C++ Redistributable.
