# Diseño — Perfil y onboarding

## Capas afectadas

- `arka-domain`: `Profile`, `ProfileId`, `ProfileName`, `Email`, `AccentColor`,
  `AvatarSource`, `gravatar_hash`.
- `arka-application`: `SaveProfile` (upsert), `GetProfile` (query),
  `ProfileRepository`, `ProfileView`.
- `arka-infrastructure`: tabla `profile` en SQLite, `UuidIds`.
- `arka-ui`: `ProfileDraft`, modal de onboarding, editor de perfil, avatares.

## Modelo

```rust
pub struct Profile {
    id: ProfileId,
    name: ProfileName,
    email: Option<Email>,
    accent: AccentColor,
    avatar: AvatarSource,
    created_at: DateTime<Utc>,
    updated_at: DateTime<Utc>,
}
```

- `Email::parse` normaliza a minúsculas y exige `local@dominio.tld`.
- `AccentColor::parse_hex` acepta `#RRGGBB` o `RRGGBB`.
- `AvatarSource::Gravatar` guarda el hash; `Initials` es el fallback.
- `Profile::restore` rehidrata sin recalcular el hash.

## Gravatar

```text
hash = md5(trim(lowercase(email)))
url  = https://www.gravatar.com/avatar/<hash>?d=identicon&s=200
```

El hash se calcula en dominio (`md-5`), es puro y está testeado con un vector
conocido. La UI usa `egui_extras` con loaders `http` + `image` para descargar y
decodificar la imagen.

## Comandos y queries

- `SaveProfile { name, email?, accent_hex? }` → `ProfileId`; si ya existe perfil,
  actualiza; si no, crea. No hay múltiples perfiles.
- `GetProfile` → `Option<ProfileView>`; `None` significa primer arranque.
- `ProfileView` contiene nombre, email, color, URL de Gravatar, iniciales y flag
  `is_gravatar`; nunca secretos.

## Persistencia

Tabla `profile` de una sola fila. `save` hace `DELETE` + `INSERT` dentro de una
transacción para garantizar unicidad. Guarda `avatar_kind` + `avatar_value`
(hash o path local).

## UI

- `ProfileDraft` con 4 pasos y validación local (nombre, email, hex).
- Paso 2 muestra preview de Gravatar en vivo; sin email, iniciales.
- Paso 3 ofrece 5 acentos y hex libre.
- Paso 4 resume y muestra la ruta de datos.
- Editor posterior reutiliza el draft en un `Window`.
- El color de acento se propaga a burbujas, chips, botones y foco.

## Riesgos

- Gravatar requiere red; si falla, el widget puede quedar vacío (mejora: fallback
  a iniciales y caché local).
- El email se guarda en claro en SQLite (dato personal; evaluar cifrado).
- `egui_extras` añade dependencia de `ehttp`/imagen; vigilar tamaño de binario.
