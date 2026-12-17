# Despliegue en Supabase

Estado: **preparado y probado en local; nada desplegado**.

> **Cambio de decisión (fase 1.7):** MultiCast ya **no** usa un proyecto propio. Comparte el de
> TecniLauncher, aislado en el esquema `multicast` con el rol `multicast_beta_api`, para dejar la
> segunda plaza del plan Free a eSportDeck. Compatibilidad, riesgos, copia de seguridad,
> migración, reversión y autorizaciones: **SHARED_PROJECT.md**. Este documento conserva los
> límites del plan y el procedimiento de claves.

## Plan gratuito: ¿cuesta algo?

Comprobado el 16/12/2026:
- en la cuenta, con las herramientas de Supabase en modo lectura;
- en la página oficial de precios.

| | |
|---|---|
| Plan de la organización | **Free** |
| Proyectos activos | 2 como máximo: TecniLauncher (con MultiCast dentro) y eSportDeck |
| Base de datos | 500 MB por proyecto (este sistema usa kilobytes) |
| Edge Functions | 500 000 invocaciones/mes (una activación o renovación = 1) |
| Auth | 50 000 usuarios activos/mes, compartidos con TecniLauncher (MultiCast no añade usuarios) |
| Salida de datos | 5 GB/mes (cada respuesta ocupa < 1 KB) |
| Copias de seguridad | **no incluidas** en Free |
| Pausa | **tras 1 semana de poca actividad** |

En Free no hay cargos por exceso: se avisa y se restringe. Crear el proyecto no pide tarjeta
mientras la organización siga en Free.

Consecuencias y cómo las cubrimos:
- **Pausa por inactividad**:
  - las apps ya activadas siguen funcionando sin conexión;
  - las activaciones nuevas y las renovaciones fallarían con «servicio no disponible» hasta
    reanudarlo desde el panel (un clic).
  - Mientras haya testers, sus renovaciones generan actividad. Supabase avisa por correo una
    semana antes.
  - Si se pausa, el periodo de gracia de 30 días da margen de sobra.
- **Sin copias automáticas**: ver SHARED_PROJECT.md §4 (copia de TecniLauncher antes de
  integrar).
  **Lo que no se puede perder son las claves Ed25519**: ver la sección 4.
- **Tercer proyecto**: con 2 activos, otro proyecto exigiría pausar uno o pasar a Pro (25 $/mes).
  El proyecto vacío «MultiCast Studio» creado en la fase 1.6b debe pausarse o borrarse (lo haces tú)
  para que eSportDeck recupere su plaza.

## Claves Ed25519 de producción: generar y respaldar

Las claves de **autorizaciones** son distintas de las de **actualizaciones**. Nunca van en el
repositorio ni en `dist\`.

```powershell
# 1. Generar (fuera del repositorio; la herramienta se niega a sobrescribir)
node tools/beta-keys.mjs generar "$env:USERPROFILE\MultiCastStudio-licencias"
# 2. Copia cifrada (contraseña ≥ 14 caracteres; scrypt + AES-256-GCM)
node tools/beta-keys.mjs respaldar "$env:USERPROFILE\MultiCastStudio-licencias" "E:\copia-claves-beta.json"
# 3. Comprobar que la copia se descifra y coincide
node tools/beta-keys.mjs verificar "E:\copia-claves-beta.json" "$env:USERPROFILE\MultiCastStudio-licencias"
```

Dónde guardar cada cosa:
- **Archivo cifrado**: en al menos **dos sitios** separados del PC (USB y nube personal).
- **Contraseña**: en tu gestor de contraseñas, nunca junto al archivo.
- **Huella** (`node tools/beta-keys.mjs huella <carpeta>`): anótala en el gestor junto a la
  contraseña. Identifica la clave sin revelarla.
- **Recuperar**: `node tools/beta-keys.mjs restaurar <copia> <carpeta nueva>`.
- La clave privada queda con permisos solo para tu usuario de Windows.
- **Si se pierde o filtra**: ver ACCESS_SYSTEM.md → Recuperación ante pérdida de claves.
