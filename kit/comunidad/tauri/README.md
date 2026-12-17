# Tauri companion — contrato kit

Licencia: **Tauri MIT-OR-Apache-2.0**. El shell vive en `desktop/`
(ventana nativa sobre el dashboard local); este kit solo fija el contrato.

- Claves raíz y tokens en Rust/llavero del SO, nunca en JS/WebView.
- El frontend solo habla con el kernel local (`127.0.0.1:47004`).
- Opt-in del operador: sin la app, el dashboard web funciona igual;
  ninguna función normal depende del companion.
- Pendiente declarado (ver `desktop/README.md`): SSE/reconexión y auth
  idénticas al navegador, builds Windows/Linux con evidencia.
