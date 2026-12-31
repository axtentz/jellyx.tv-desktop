# Plan de Ejecución — `jellyxtv-escritorio` (Windows + Linux en Rust)

> **Estado:** MVP arquitectónico implementado y verificado (`47 passed, 0 failed` en Rust; `frontend` compilado sin errores ni `hls.js`; `93/93` comandos IPC conectados).
> **Lanzamiento local en desarrollo:** `cargo run --manifest-path jellyxtv-escritorio/Cargo.toml -p jellyxtv-escritorio`
> **Objetivo:** Cliente de escritorio nativo, ultraligero y de máximo rendimiento para **JellyX.TV** en **Windows 10/11** y **Linux** (`x86_64`), aprovechando **Rust** para el núcleo nativo y **`libmpv`** para *Direct Play* por hardware.

---

## 1. Objetivo y Alcance (Windows + Linux)

Construir el cliente de escritorio de JellyX.TV buscando paridad funcional con:
- **`jellyx` (Android Mobile / TV v1.0.4)**: reproducción nativa con `libmpv`, OSD completo, capítulos, velocidad, zoom/aspect ratio, subtítulos ASS/SSA/PGS, Live TV con EPG y watchdog de reconexión.
- **`jellyx-smarttv` (Web / Tizen / webOS / VIDAA v0.1.7)**: arquitectura modular en TypeScript/SolidJS (`@jellyx/core`, `@jellyx/jellyfin`, `@jellyx/player`, `@jellyx/ui`).

### Plataformas objetivo
- **Windows 10 / 11 (`x86_64`)**: WebView2 + `libmpv-2.dll` (instaladores `.exe` NSIS / `.msi`).
- **Linux (`x86_64`, X11 y Wayland)**: WebKitGTK 4.1 + `libmpv` (paquetes `.AppImage` / `.deb`).

### Presupuestos de rendimiento objetivo
| Métrica | Meta |
| :--- | :--- |
| **RAM en catálogo (idle / navegación)** | `< 100 MB` (3–5x menos que Electron) |
| **Arranque en frío** | `< 1 s` |
| **Reproducción 1080p / 4K (HEVC, AV1, MKV)** | *Direct Play* por hardware sin transcodificar en servidor Jellyfin |
| **Tamaño del binario instalable** | `< 20 MB` (+ runtime `libmpv`) |

---

## 2. Auditoría del Entorno Local Actual

Verificado directamente en esta máquina Linux:

| Herramienta / Librería | Estado / Versión | Uso en el proyecto |
| :--- | :--- | :--- |
| `rustc` | `1.100.0` | Compilación de crates y backend Rust |
| `cargo` | `1.100.0` | Workspace Cargo, tests y builds |
| `mpv` / `libmpv` (`pkg-config mpv`) | `mpv v0.41.0` / `libmpv 2.5.0` | Motor de reproducción nativo y headers dev |
| `webkit2gtk-4.1` | `2.54.2` | Motor WebView de Tauri v2 en Linux |
| `gtk+-3.0` | `3.24.52` | Toolkit de ventana en Linux |
| `gstreamer-1.0` | `1.28.9` | Soporte multimedia auxiliar del sistema |
| `node` / `npm` | `v26.13.1` | Build del frontend SolidJS / Vite |

### Qué faltaría solo para empaquetado final / Windows
- En Linux: `tauri-cli` (`cargo install tauri-cli` o `@tauri-apps/cli`), `appimagetool` / `dpkg-deb` para generar instaladores locales.
- En Windows: compilación nativa en **GitHub Actions (`windows-latest`)** usando WebView2 (preinstalado en Windows 10/11) y empaquetando `libmpv-2.dll`.

---

## 3. Evaluación de Arquitecturas en Rust

| Criterio | Opción A (Recomendada): Rust Core + Tauri v2 + `libmpv` + UI SolidJS | Opción B: 100% Rust Nativo (`iced` / `slint` / `gpui` / `gtk4-rs` + `libmpv`) |
| :--- | :--- | :--- |
| **Núcleo / Backend / Motor** | 100% Rust (`jellyx-mpv`, `jellyx-net`, `jellyx-os`) | 100% Rust |
| **Capa de UI** | Reutiliza `@jellyx/ui` (SolidJS + Vite, sin Virtual DOM) | Reescritura total desde cero |
| **RAM en catálogo** | ~50–90 MB | ~30–60 MB |
| **Render de video** | `libmpv` nativo (HW decode total) | `libmpv` Render API (OpenGL/Vulkan/`wgpu`) |
| **Wayland nativo** | Requiere estrategia XWayland o plugin/subsuperficie | Control total nativo sobre Wayland |
| **Tiempo de desarrollo** | **Rápido** (semanas) | **Lento** (multiplica 3x–5x el esfuerzo) |
| **Mantenimiento** | 2 UIs (Android Kotlin + Web/TV/Desktop SolidJS) | 3 UIs separadas (Android + Web/TV + Desktop Rust) |

### Estrategia evolutiva elegida
Empezar con la **Opción A**, diseñando el backend en **crates Rust desacoplados** (`jellyx-mpv`, `jellyx-net`, `jellyx-os`). Así:
1. Llegamos rápido a instaladores funcionales para Windows y Linux con excelente consumo de memoria y *Direct Play* real.
2. Si más adelante se quiere reemplazar la UI por Rust puro (`iced`, `gpui` o `slint`), **todo el núcleo Rust se reutiliza al 100%**.

---

## 4. Arquitectura Propuesta del Workspace (`jellyxtv-escritorio/`)

```text
jellyxtv-escritorio/
├── Cargo.toml                  # Cargo Workspace raíz
├── PLAN_EJECUCION.md           # Este documento
├── crates/
│   ├── jellyx-mpv/             # Motor de reproducción nativo en Rust sobre libmpv
│   │   ├── Cargo.toml
│   │   └── src/
│   ├── jellyx-net/             # Cliente HTTP reqwest/hyper + caché LRU en disco + bypass CORS/HTTP local
│   │   ├── Cargo.toml
│   │   └── src/
│   └── jellyx-os/              # Integración SO: MPRIS (Linux), SMTC (Windows), keyring, inhibidor suspensión
│       ├── Cargo.toml
│       └── src/
├── src-tauri/                  # Capa delgada Tauri v2 (ventana, shortcuts, IPC, DesktopMpvAdapter)
│   ├── Cargo.toml
│   ├── tauri.conf.json
│   └── src/
└── frontend/                   # Envoltorio ligero Vite que reutiliza ../jellyx-smarttv
    ├── package.json
    ├── vite.config.ts
    └── src/
```

### Responsabilidades por módulo

- **`crates/jellyx-mpv/`**
  - Carga de streams *Direct Play*, HLS y MPEG-TS.
  - Decodificación por hardware con `hwdec=auto-safe` (**VA-API / Vulkan** en Linux, **D3D11VA** en Windows).
  - Pistas de audio y subtítulos nativos (**ASS/SSA/PGS** sin `JASSUB`).
  - Capítulos, velocidad de reproducción, zoom/aspect ratio (`FIT` / `FILL` / `ZOOM`), volumen y mute.
  - Telemetría real hacia UI: `bitrate`, `fps`, `droppedFrames`, `bufferAheadSec`, códec y resolución.
  - Watchdog de reconexión Live TV con 3 intentos y backoff `[1000, 2500, 5000]ms`.

- **`crates/jellyx-net/`**
  - Cliente HTTP (`reqwest`/`hyper`) con caché LRU en disco para imágenes/pósters.
  - Bypass limpio de CORS y *mixed content* al conectar a servidores Jellyfin locales por HTTP (`http://192.168.x.x:8096`).

- **`crates/jellyx-os/`**
  - Controles multimedia del sistema: **MPRIS (D-Bus)** en Linux y **SMTC** en Windows.
  - Inhibición de suspensión/salvapantallas durante la reproducción.
  - Almacenamiento seguro de credenciales con `keyring` (+ fallback cifrado).
  - Detección de capacidades GPU y servidor de pantalla (X11 / Wayland / Win32).

- **`src-tauri/`**
  - Ventana principal, atajos/menús e IPC mínimo entre Rust y SolidJS.
  - Puente `DesktopMpvAdapter` que implementa el mismo contrato de `PlayerController` / `PlaybackRequest` / `PlayerTelemetry` definido en [types.ts](file:///home/axel/JELLYX.TV/jellyx-smarttv/packages/player/src/types.ts).

- **`frontend/`**
  - Reutiliza directamente `@jellyx/ui`, `@jellyx/core`, `@jellyx/jellyfin`, `@jellyx/player` y `@jellyx/shared` desde `../jellyx-smarttv/` mediante aliases en Vite.
  - Perfil `platform: 'desktop'` con soporte de ratón, ventana, fullscreen, atajos de teclado de reproductor de escritorio y selector de motor (`LIBMPV` vs fallback `WEBVIEW_HLS`).

---

## 5. Estrategia Crítica de Video (`libmpv` + Tauri en Windows y Linux)

El principal reto técnico de combinar `libmpv` con un WebView es la composición de la superficie de video debajo del OSD (controles en SolidJS):

- **Windows (Win32 + WebView2):**
  - Subventana/superficie nativa de `mpv` ubicada detrás de WebView2 con fondo transparente (`background-color: transparent` durante reproducción) y `D3D11VA` HW decode.
- **Linux X11:**
  - `mpv --wid` / `libmpv` acoplado al identificador de ventana X11 debajo de WebKitGTK transparente con `VA-API` / `VDPAU`.
- **Linux Wayland (riesgo técnico conocido):**
  - WebKitGTK en Wayland no soporta `wid` tradicional de X11.
  - **Estrategia principal (MVP):** forzar backend XWayland limpio (`GDK_BACKEND=x11`) cuando el modo `libmpv` embebido esté activo, o emplear `tauri-plugin-libmpv` con superficie nativa compatible, asegurando que el OSD SolidJS se dibuje encima del video.
  - **Evolución futura (Wayland nativo):** subsuperficie Wayland o ventana auxiliar sincronizada / `libmpv` Render API (OpenGL/Vulkan).

---

## 6. Hoja de Ruta por Fases

### Fase 0 — Andamiaje y Workspace Rust + Tauri v2 (2–3 días)
- Inicializar `Cargo.toml` (workspace raíz), crates vacíos y `src-tauri/`.
- Enlazar paquetes de `../jellyx-smarttv` vía aliases en `frontend/vite.config.ts`.
- Levantar la app nativa en Linux conectada a un servidor Jellyfin sin problemas de CORS.
- Añadir tests unitarios base en Rust (`cargo test --workspace`).

### Fase 1 — Shell de Escritorio y Adaptación UX (3–4 días)
- Incorporar perfil `platform: 'desktop'` en `jellyx-smarttv`.
- Comportamiento nativo de ventana: fullscreen (`F` / `F11`), doble clic, ocultar cursor tras inactividad.
- Atajos de teclado estándar: `Espacio` (play/pause), `←`/`→` (`±10s`), `↑`/`↓` (volumen), `M` (mute), `S` (subtítulos), `A` (audio), `Esc` (salir).
- Persistencia local y proxy/caché de imágenes en `jellyx-net`.

### Fase 2 — Motor de Reproducción Nativo Rust `jellyx-mpv` (1–2 semanas)
- Integrar `libmpv` con `DeviceProfile` de escritorio anunciando *Direct Play* completo (`MKV`, `MP4`, `HEVC`, `H.264`, `AV1`, `AC3`, `EAC3`, `DTS`, `FLAC`, `ASS`, `PGS`).
- Conectar eventos de estado, posición, pistas, capítulos y telemetría al `PlayerController` de `@jellyx/player`.
- Watchdog de reconexión Live TV (3 reintentos `[1000, 2500, 5000]ms`).
- Toggle de `hwdec=auto-safe` en ajustes.

### Fase 3 — Integración del SO y Optimización (`jellyx-os`) (4–5 días)
- MPRIS (Linux) y SMTC (Windows).
- Inhibición de suspensión/salvapantallas durante reproducción activa.
- Liberación explícita de recursos de memoria al cerrar el reproductor.
- Perfilado de RAM, CPU y arranque en frío; selector entre motor `libmpv` y fallback WebView.

### Fase 4 — Empaquetado, Distribución y CI/CD Multiplataforma (3–4 días)
- Workflow de GitHub Actions con matriz `ubuntu-latest` y `windows-latest`.
- Empaquetado de `libmpv-2.dll` en Windows (`.msi` + `.exe` NSIS) y `.AppImage` / `.deb` en Linux.
- Publicación automática en GitHub Releases y auto-updater de Tauri (alineado con `spec/update-manifest.schema.json` de `jellyx-smarttv`).

### Fase 5 — Paridad Avanzada y Pulido v1.0
- Skip Intro / Outro y Auto-next 10s con salto automático de temporada.
- Zoom 21:9 real en `mpv` (`video-pan` / `panscan`).
- HDR tone-mapping configurable.
- Exportación de diagnósticos (`JellyxDiagnosticLogger`).
- Soporte de mando/gamepad en PC (modo HTPC).

---

## 7. Riesgos Técnicos y Mitigaciones

| Riesgo | Impacto | Mitigación |
| :--- | :--- | :--- |
| **Wayland + transparencia WebKitGTK** | Alto | Usar `GDK_BACKEND=x11` (XWayland) en MVP para `libmpv` embebido; evaluar subsuperficie Wayland/Render API más adelante. |
| **Distribución de `libmpv-2.dll` y licencias** | Medio | Empaquetar build oficial de `libmpv` en CI (`windows-latest`). A nivel de licencia (LGPL/GPLv3), es compatible porque `jellyx-smarttv` ya usa GPLv3. |
| **Variaciones de drivers GPU (Windows/Linux)** | Medio | `hwdec=auto-safe` por defecto + toggle de software decoding en ajustes + fallback a WebView HLS si `libmpv` falla. |
| **Divergencia con `jellyx-smarttv`** | Medio | Importar los paquetes compartidos directamente por alias/workspace sin duplicar código fuente de UI ni dominio. |

---

## 8. Criterios de Verificación y Primer Paso Inmediato

### Comandos de verificación por fase
```bash
# Rust
cargo check --workspace
cargo test --workspace
cargo clippy --workspace --all-targets -- -D warnings

# Frontend reutilizado
npm run typecheck --prefix ../jellyx-smarttv
```

### Pruebas manuales clave (antes de v1.0)
- *Direct Play* real de MKV HEVC 10-bit con subtítulos ASS/SSA (sin transcodificación en el panel de Jellyfin).
- Reproducción continua de Live TV (MPEG-TS / HLS) verificando watchdog y cambio rápido de canal.
- Consumo de RAM en catálogo `< 100 MB` y cierre limpio de procesos `mpv` al salir.

### Decisión para arrancar
Para iniciar la **Fase 0**, solo confirma si prefieres:
1. **Avanzar con la Opción A recomendada** (Rust Core + Tauri v2 + `libmpv` reutilizando la UI SolidJS de `jellyx-smarttv`), o
2. **Explorar una PoC 100% Rust nativo** (UI en `iced` / `slint` / `gpui` + `libmpv` sin WebView).

