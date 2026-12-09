# Tasks — Perfil y onboarding

- [x] T1 (rojo) test de dominio: email inválido, accent inválido, iniciales.
- [x] T2 (rojo) test: `gravatar_hash` coincide con MD5 normalizado.
- [x] T3 (verde) `Profile`, `Email`, `AccentColor`, `AvatarSource`, `gravatar_hash`.
- [x] T4 (rojo) test de aplicación: `GetProfile` vacío → `SaveProfile` → view.
- [x] T5 (verde) `SaveProfileHandler` (upsert) + `ProfileRepository`.
- [x] T6 SQLite: roundtrip de perfil y reemplazo de fila única.
- [x] T7 UI: onboarding de 4 pasos con validación y preview.
- [x] T8 UI: editor de perfil y propagación del acento.
- [x] T9 UI: loaders de imagen y avatar Gravatar.
- [ ] T10 Fallback a iniciales si Gravatar falla/carga lento (ARK-401).
- [ ] T11 Avatar local (archivo) y recorte circular (ARK-402).
- [ ] T12 Caché offline del avatar (ARK-403).
- [ ] T13 Cifrado del email en reposo / opción de no guardarlo (ARK-404).
