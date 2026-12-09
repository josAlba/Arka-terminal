# Perfil y onboarding con Gravatar

- Estado: implemented (MVP)
- Issues: ARK-401, ARK-402, ARK-403, ARK-404

## Problema

Una app personal necesita identidad: nombre para el saludo y las burbujas, avatar
reconocible y color propio. En el primer arranque no debe aparecer una app vacía
sin contexto: un asistente por pasos crea el perfil.

## Requisitos

- **PROF-1 (MUST)** en el primer arranque, si no hay perfil, mostrar un modal por
  pasos y no permitir usar la app hasta completarlo.
- **PROF-2 (MUST)** pedir nombre (obligatorio), email (opcional) y color de
  acento (#RRGGBB).
- **PROF-3 (MUST)** con email válido, calcular el hash MD5 normalizado y mostrar
  el avatar de Gravatar (`d=identicon&s=200`).
- **PROF-4 (MUST)** sin email, usar iniciales sobre el color de acento.
- **PROF-5 (MUST)** guardar el perfil en SQLite y recuperarlo al arrancar.
- **PROF-6 (MUST)** permitir editar el perfil después.
- **PROF-7 (SHOULD)** al terminar el onboarding abrir un terminal local.

## Escenarios

### Primer arranque
Given una instalación sin perfil
When la app arranca
Then veo el paso 1 «¿Cómo te llamas?»
And no puedo cerrar el modal sin crear el perfil.

### Con Gravatar
Given nombre «José Alba» y email `jose@example.com`
When avanzo al paso de avatar
Then se muestra la imagen de Gravatar
And el resumen incluye el hash/URL correctos.

### Sin email
Given un email vacío
When termino el onboarding
Then el avatar son las iniciales «JA» sobre el color elegido.

### Edición
Given un perfil guardado
When lo edito y guardo
Then la sidebar y las burbujas usan el nuevo nombre/color.

## Fuera de alcance

Múltiples perfiles, avatar local, caché offline del avatar, sincronización entre
dispositivos y login remoto. Ver backlog.

## Métricas de éxito

- Onboarding completado en menos de 1 minuto.
- Perfil recuperado tras reiniciar.
- Sin peticiones de red si no hay email.
