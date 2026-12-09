# ADR 0004 — SQLite para estado y archivo 0600 para secretos

- Estado: aceptado (con deuda de seguridad)
- Fecha: 2026-12-09

## Contexto

Hay que persistir hosts, un perfil único y sesiones. Los secretos (contraseñas)
no pueden ir en la tabla de hosts. El MVP debe funcionar sin servicios externos.

## Decisión

- `rusqlite` con `bundled` y WAL. Tablas `hosts`, `profile`, `sessions`.
- Una conexión protegida por `Mutex`, suficiente para app monousuario.
- `FileSecretStore`: JSON en `secrets.json`, permisos `0600`, escritura atómica
  con archivo temporal + rename.
- Directorio `~/.local/share/arka` con `0700` en Unix.

## Actualización (2026-12-09)

Se implementó `FallbackSecretStore` con `keyring` 4 (Secret Service/Keychain)
como almacén preferente y `FileSecretStore` como fallback compatible. El
arranque no toca el keyring, así que una sesión sin DBus no rompe la app; si el
keyring falla al guardar, la contraseña cae al archivo `0600` (sin cifrar).
El aviso visual del fallback ya está implementado en el arranque; sigue
pendiente el cifrado del archivo.

## Alternativas

- **redb/sled**: pure Rust, pero menos herramientas de inspección y migraciones.
- **keyring del sistema ya**: ideal, pero añade DBus/Secret Service y complica
  tests/CI; se hará como siguiente paso P0.
- **Cifrado propio**: riesgo alto; no se inventa criptografía.

## Consecuencias

- El archivo de secretos está **sin cifrar**. Es una deuda explícita; no se debe
  afirmar que las contraseñas están protegidas en reposo.
- Migrar a keyring requerirá un puerto `SecretStore` alternativo y migración de
  datos existentes.
- SQLite permite backup/export futuro y consultas simples.
- Las migraciones de esquema deben versionarse antes de crecer el modelo.
