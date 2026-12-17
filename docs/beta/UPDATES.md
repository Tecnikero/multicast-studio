# Actualizaciones

Modelo para la beta: **actualización asistida**. La app avisa, descarga y verifica; el usuario
decide cuándo instalar; el instalador se abre al cerrar MultiCast.

## Funcionamiento

1. 20 s después de abrir (si «Ajustes → Avanzado → Buscar al iniciar» está activado, por
   defecto sí) un hilo en segundo plano descarga `latest.json` por HTTPS. También a mano:
   «ℹ Acerca de → Buscar actualizaciones». No bloquea la interfaz.
2. Se comprueba la **firma Ed25519** del manifiesto con la clave pública incluida en el
   ejecutable (`assets/update_pubkey.hex`). Si no coincide, se ignora.
3. Se compara la versión con SemVer, incluidas las beta:
   `0.2.0-beta.1 < 0.2.0-beta.2 < 0.2.0-beta.10 < 0.2.0 < 0.2.1-beta.1`.
4. Si hay una más nueva aparece **⬆ versión** en la barra superior; «Acerca de» muestra la
   versión, el resumen de cambios, el tamaño y el SHA-256.
5. **Descargar** (desactivado mientras hay emisión o grabación) → `%APPDATA%\MultiCastStudio\actualizaciones\`.
   - Se descarga a `.part`; si se corta, la próxima vez continúa con `Range`.
   - Solo se acepta si el **tamaño y el SHA-256 coinciden con los del manifiesto firmado**; si no,
     se borra.
6. **Instalar al cerrar** (desactivado mientras hay emisión o grabación). Al cerrar la app:
   - se espera a que la grabación quede finalizada,
   - se vuelve a comprobar el SHA-256 del instalador (por si cambió en disco),
   - se abre el instalador **con su asistente visible**; el instalador además se niega a
     reemplazar el ejecutable si MultiCast sigue abierto (`AppMutex`).
7. **Más tarde** oculta el aviso hasta el próximo inicio. Si algo falla (sin red, firma mala,
   descarga incompleta) se registra y se sigue usando la versión actual.

## Formato de `latest.json`

```json
{
  "datos": "{\"version\":\"0.2.0-beta.2\",\"notes\":\"…\",\"file\":\"MultiCastStudio-0.2.0-beta.2-Setup.exe\",\"url\":\"https://…/MultiCastStudio-0.2.0-beta.2-Setup.exe\",\"size\":7605237,\"sha256\":\"…\"}",
  "firma": "<firma Ed25519 de 'datos' en hexadecimal>"
}
```

La firma cubre la URL, el tamaño y el SHA-256: **autentica también el instalador**. Un atacante
que controle el servidor o la cuenta de publicación no puede cambiar el instalador sin la
clave privada. HTTPS solo protege el transporte.

Validaciones extra: solo `https://` (en compilaciones de depuración también `http://127.0.0.1`
para pruebas), manifiesto ≤ 64 KB, instalador ≤ 1 GB, nombre de archivo sin carpetas y
terminado en `.exe`.

## Publicar una versión (responsable de versiones)

```powershell
# una sola vez (ya hecho para la beta): par de claves
cargo run --release --example firmar_version -- generar "$env:USERPROFILE\MultiCastStudio-firma"
# cada versión
cargo run --release --example firmar_version -- firmar "$env:USERPROFILE\MultiCastStudio-firma\clave-privada.hex" dist\MultiCastStudio-0.2.0-beta.2-Setup.exe 0.2.0-beta.2 notas.txt https://github.com/Tecnikero/multicast-studio/releases/download/v0.2.0-beta.2
```

Se suben el instalador y `latest.json` a la release.

**La clave privada** de la beta está en `%USERPROFILE%\MultiCastStudio-firma\clave-privada.hex`,
fuera del repositorio. Hay que guardarla con copia de seguridad cifrada (gestor de contraseñas o
unidad cifrada). Si se pierde, las instalaciones existentes no aceptarán actualizaciones nuevas
(habría que reinstalar a mano). Si se filtra, hay que publicar una versión con clave nueva.

## Canal de distribución

- URL por defecto: `https://github.com/Tecnikero/multicast-studio/releases/latest/download/latest.json`
  (se puede cambiar con la variable `MCS_UPDATE_URL`).
- **Problema: el repositorio es privado.** Los archivos de releases de un repositorio privado
  **no** se pueden descargar sin autenticarse; la app nunca llevará tokens. Opciones:
  1. **Repositorio público de distribución** (p. ej. `Tecnikero/multicast-studio-releases`) con
     solo instaladores y `latest.json`. Recomendada: el código sigue privado y los testers no
     necesitan cuenta.
  2. Hacer público el repositorio principal (ya previsto más adelante).
  3. Alojamiento estático en la infraestructura de TecniStudio (HTTPS), p. ej.
     `https://descargas.<dominio>/multicast/latest.json`. La firma hace que el servidor no
     necesite ser de confianza.
  4. Mientras tanto: enviar el instalador a mano. La comprobación de actualizaciones fallará en
     silencio (queda en el registro) sin molestar.
- Cualquiera de las opciones 1–3 requiere tu autorización; no se ha publicado nada.

## Pruebas

`cargo test update::` (con servidor HTTP local):
- versiones SemVer con beta,
- firma correcta, manifiesto alterado, otra clave, URL sin https, nombre con carpetas,
- descarga cortada a la mitad → reanudación con `Range` → verificación,
- instalador alterado en el servidor → descartado, nunca queda un `.exe`.

Pendiente: prueba de punta a punta con un servidor HTTPS real y un instalador firmado (necesita
el canal de distribución).
