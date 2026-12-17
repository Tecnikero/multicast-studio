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
