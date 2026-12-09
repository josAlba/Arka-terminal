# Tasks — Host vault

- [x] T1 (rojo) test de dominio: crear host normaliza y rechaza inválidos.
- [x] T2 (verde) `Host::create` + value objects + `HostError`.
- [x] T3 (rojo) test de aplicación: crear host con contraseña guarda secreto.
- [x] T4 (verde) `CreateHostHandler` + `HostRepository` + `SecretStore`.
- [x] T5 (rojo) test: contraseña obligatoria para auth por password.
- [x] T6 (rojo) test: update rota secreto y lo borra al pasar a agente.
- [x] T7 (verde) `UpdateHostHandler` con resolución de secreto.
- [x] T8 (rojo) test: delete elimina host y secreto.
- [x] T9 (verde) `DeleteHostHandler`.
- [x] T10 (rojo/verde) `ListHosts`/`GetHost` con `has_password`.
- [x] T11 SQLite: esquema, upsert, list ordenado, roundtrip.
- [x] T12 Secretos: JSON atómico, `0600`, roundtrip y borrado.
- [x] T13 UI: sidebar, búsqueda, tarjetas, modal y confirmación de borrado.
- [x] T14 Importar `~/.ssh/config` (ARK-104). Parser `FileSshConfigImporter`
  (Host/HostName/User/Port/IdentityFile, wildcards omitidos), comando
  `ImportSshConfig` con reporte y botón en UI.
- [ ] T15 Carpetas/grupos como entidades jerárquicas (backlog).
- [x] T16 (ARK-101) duplicar host: dominio `Host::duplicate`, comando
  `DuplicateHost` con copia de secreto y acción «Duplicar» en UI.
- [x] T17 (ARK-115) detección de endpoint duplicado en `CreateHost` con error
  accionable y test de no sobrescritura.
- [x] T18 (ARK-001) keyring del sistema con fallback a `secrets.json`: puerto
  `SecretStore`, backend inyectable, lectura de vault antiguo y tests de fallo.
- [x] T19 (ARK-102) favoritos: `Host.favorite`, migración v2, comando
  `SetFavoriteHost`, estrella/context menu y orden favoritos primero.
