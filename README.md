# Universal Media Downloader (UMD) — v0.0.1 Alpha

Descargador multimedia para Windows en **Rust + Slint** (neumorfismo, tema claro/oscuro).
Esta versión solo soporta **YouTube** (un vídeo por URL) usando **yt-dlp** como motor externo.

## Puesta en marcha

1. Instala Rust (https://rustup.rs) en Windows (toolchain `stable-x86_64-pc-windows-msvc`).
2. Descarga las herramientas y colócalas en `tools\` (ver `tools\LEEME.txt`):
   `yt-dlp.exe`, `ffmpeg.exe`, `ffprobe.exe`.
3. Ejecuta:
   ```
   cargo run --release -p umd-app
   ```
   (la primera compilación descarga las dependencias, necesita internet).

### Distribución portable

```
powershell -ExecutionPolicy Bypass -File scripts\package-windows.ps1
```

Genera `dist\UMD\` con `umd.exe` y `tools\`. Copia ahí los tres `.exe` y la carpeta funciona desde
cualquier ubicación (incluida una unidad USB). Ajustes y caché viven en `data\` junto a `umd.exe`
(o en `UMD_HOME` si defines esa variable). Si la carpeta no es escribible, UMD muestra un error
al arrancar en lugar de guardar datos en otro sitio.

## Arquitectura (Cargo Workspace)

| Crate | Responsabilidad |
|---|---|
| `umd-app` | Interfaz Slint (`ui/app.slint`) y `main.rs`. Solo habla con `umd-core`. |
| `umd-core` | Coordinación: análisis, cola de descargas (hilos propios), cancelación, ajustes. |
| `umd-engine` | Procesos externos: yt-dlp (análisis y descarga), validación de URL, progreso, árbol de procesos. |
| `umd-storage` | Rutas portables y ajustes en archivo de texto simple (sin dependencias). |
| `umd-compat` | Modelos independientes del proveedor (`MediaInfo`, `MediaFormat`, `DownloadOption`) y selección en cascada compatible contenedor↔códec. |

Dependencias externas: `slint`, `rfd` (selector de carpeta), `serde_json` (solo para leer el JSON de yt-dlp).

## Qué hace y qué no

- Analiza una URL de YouTube y muestra título, canal, duración y miniatura.
- **Selectores en cascada** (nada preestablecido): Contenido (vídeo + audio / solo vídeo / solo audio) →
  Contenedor (MP4, MKV, WebM, AVI; en solo audio, los de la fuente) → Resolución → FPS → Códec de vídeo →
  Códec de audio. Cada lista solo contiene valores que **existen en el vídeo** y son **compatibles con lo
  elegido antes** (p. ej. AVI solo admite H.264 + AAC; WebM solo VP9/AV1 + Opus/Vorbis; MKV admite todo).
  Al cambiar un nivel se conservan las elecciones de abajo que sigan siendo válidas.
- El contenedor se obtiene combinando o remuxando pistas originales con FFmpeg, **sin recodificar**. Por eso
  no se ofrecen cambios de códec ni de FPS (no hay conversión a MP3, H.265 inexistente en la fuente, etc.).
  Las opciones que requieren FFmpeg se marcan si no se encuentra.
- Cola con estado, porcentaje, tamaño, velocidad, ETA, cancelación y errores comprensibles.
- No incluye (versiones posteriores): otras plataformas, listas de reproducción, lotes, conversión,
  perfiles de dispositivo, subtítulos, historial, actualizador, plugins. Sin telemetría.

## Pruebas

```
cargo test --workspace
cargo clippy --workspace --all-targets
```
