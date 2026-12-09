# Diseño — Host vault

## Capas afectadas

- `arka-domain`: `Host`, `HostId`, `DisplayName`, `Hostname`, `Port`,
  `Username`, `Tag`, `GroupName`, `AuthMethod`, `HostError`.
- `arka-application`: `CreateHost`, `UpdateHost`, `DeleteHost`, `ListHosts`,
  `GetHost`; puertos `HostRepository`, `SecretStore`.
- `arka-infrastructure`: `SqliteStore`, `FileSecretStore`.
- `arka-ui`: sidebar, tarjetas de host, modal crear/editar/eliminar.

## Modelo de dominio

Aggregate root `Host` con id tipado y campos privados. `create` y
`apply_update` validan; `restore` rehidrata desde SQLite sin generar id.
`favorite` es un flag mutable con `set_favorite` (solo mueve `updated_at` si
cambia) y se persiste en la migración de esquema v2.
`AuthMethod` modela el método, no el secreto:

```rust
pub enum AuthMethod {
    Agent,
    Password,
    PrivateKey { path: String },
}
```

## Puertos

```rust
pub trait HostRepository: Send + Sync {
    fn save(&self, host: &Host) -> Result<(), RepositoryError>;
    fn find_by_id(&self, id: HostId) -> Result<Option<Host>, RepositoryError>;
    fn list(&self) -> Result<Vec<Host>, RepositoryError>;
    fn delete(&self, id: HostId) -> Result<(), RepositoryError>;
}

pub trait SecretStore: Send + Sync {
    fn set_password(&self, host: HostId, password: &str) -> Result<(), SecretError>;
    fn get_password(&self, host: HostId) -> Result<Option<String>, SecretError>;
    fn delete_password(&self, host: HostId) -> Result<(), SecretError>;
}
```

## Comandos y queries

- `CreateHost { name, hostname, port, username, auth, tags, group, password }`
  → `HostId`. Exige contraseña si `auth == Password`.
- `SetFavoriteHost { id, favorite }` → `()`; estrella y orden en la UI.
- `UpdateHost { id, …, password? }` → `()`. Si cambia a un método sin password,
  borra el secreto; si sigue con password y no se envía una nueva, conserva.
- `DeleteHost { id }` → `()`, borra host y secreto.
- `ListHosts` → `Vec<HostView>`; `GetHost { id }` → `Option<HostView>`.
- `HostView` incluye `has_password` y `auth_kind`; nunca el secreto.

## Persistencia

Tabla `hosts` con `auth_kind` + `key_path`, tags como JSON y timestamps RFC 3339.
Upsert por `id`. `secrets.json` mapea `host-id → password` con `0600`.
La UI nunca recibe la contraseña; `ConnectHost` la resuelve en el handler.

## UI

- Búsqueda en memoria por nombre, hostname y tags.
- Tarjeta con inicial, endpoint, tags, grupo y método de auth.
- Modal única para crear/editar; validación local + errores del backend.
- Confirmación explícita antes de borrar.

## Riesgos

- El archivo de secretos no está cifrado (deuda P0).
- Sin import de `~/.ssh/config` el alta es manual.
- Tags/grupos podrían necesitar tablas propias si crece la búsqueda.
