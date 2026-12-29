# Vídeo promocional de RionAI

`RionAI-OrbytOS.mp4`: 69 s, 1920x1080, 60 fps, con música y efectos originales sintetizados (sin muestras de terceros).

## Qué es real
- La interfaz: OrbytOS compilado a WebAssembly desde una copia del código del 23-12-2026 y grabado fotograma a fotograma con reloj virtual.
- Las respuestas de Aero: generadas en este PC con el motor de OrbytOS (`aero.c`) y el modelo `RionSilicon_Aero_Q4_K_M.gguf`. Se eligieron entre varias.
- Las acciones de «Rion» (escribir la nota, abrir la calculadora). Las resuelve el analizador local de órdenes, no el modelo.

## Qué está preparado para la grabación
- Las respuestas de Aero se reproducen dentro de la app a mayor velocidad (avisado en pantalla).
- El selector muestra la cuenta de RionAI como vinculada y Aero como descargado; Kryon Mini aparece como en un equipo compatible. No sale ninguna respuesta de Kryon ni de los modelos RionBolt.
- El logo de RionAI sustituye a la estrella solo en esa copia. El botón «Rion» lleva fondo oscuro para que se vea.
- Se ocultó el medidor de RAM de la barra superior.

## Para llevar el logo a OrbytOS
La estrella está en: `tools/gen_icons.py` (`gen_rionai`), `apps/rionai.rs` (`draw_star`), `rion.rs` (`draw_ai_sparkle`, `draw_spark`) y `apps/settings.rs` (`draw_ai_star`, que no se cambió en la copia).
`fuente/edit.py` tiene los cambios usados; están pensados para la copia de grabación, no para aplicarlos tal cual (también simulan estados).
