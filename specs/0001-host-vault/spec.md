# Host vault — gestión de servidores SSH

- Estado: implemented (MVP)
- Issues: ARK-101, ARK-102, ARK-103, ARK-104

## Problema

Como usuario necesito guardar servidores una sola vez, encontrarlos rápido y
conectarme sin recordar IPs, usuarios ni métodos de autenticación. Termius lo
resuelve con un vault; Arka necesita el equivalente local.

## Requisitos

- **HOST-1 (MUST)** crear un host con nombre, hostname/IP, puerto (default 22),
  usuario y método de auth (`agente`, `contraseña`, `clave privada`).
- **HOST-2 (MUST)** validar y normalizar nombre, hostname, puerto, usuario,
  tags y grupo; rechazar datos inválidos con error de dominio.
- **HOST-3 (MUST)** guardar contraseña fuera de la base de datos, en un almacén
  de secretos con permisos restrictivos.
- **HOST-4 (MUST)** listar hosts ordenados, filtrar por nombre/hostname/tag en UI
  y mostrar endpoint + método de auth.
- **HOST-5 (MUST)** editar y eliminar hosts; al eliminar, borrar su secreto.
- **HOST-6 (SHOULD)** soportar tags múltiples y un grupo opcional.
- **HOST-7 (MUST NOT)** incluir la contraseña en `Host`, en la DB o en logs.
- **HOST-8 (SHOULD)** indicar en la lista si existe un secreto guardado.
- **HOST-9 (SHOULD)** marcar hosts como favoritos y ordenarlos antes que el
  resto, con un toggle visible en la tarjeta y en el menú contextual.

## Escenarios

### Crear un host con contraseña
Given un usuario en el primer uso
When guarda «Producción», `prod.example.com:2222`, usuario `deploy` y contraseña
Then el host aparece en la lista con su endpoint
And la DB no contiene la contraseña
And el almacén de secretos devuelve la contraseña para ese id.

### Rechazar datos inválidos
Given un host sin nombre o con puerto 0
When intenta guardarlo
Then la UI muestra un error accionable
And no se crea ningún registro.

### Editar el método de autenticación
Given un host con contraseña guardada
When el usuario cambia a «agente SSH» y guarda
Then el secreto anterior se elimina
And la lista muestra «agente SSH».

### Eliminar un host
Given un host con secreto
When el usuario confirma «Eliminar»
Then el host desaparece de la lista y del repositorio
And el secreto ya no existe.

## Fuera de alcance

Importar `~/.ssh/config`, carpetas anidadas, sincronización, duplicar hosts,
hosts favoritos y detección automática de red. Ver backlog.

## Métricas de éxito

- Crear y conectar un host en < 30 s.
- Cero contraseñas en la tabla `hosts`.
- Tests de aplicación cubren crear/editar/borrar y rotación de secreto.
