# Universal Media Downloader (UMD) — v0.0.1 Alpha

Descargador multimedia para Windows en **Rust + Slint** (neumorfismo, tema claro/oscuro).
Soporta **YouTube** (vídeos y listas de reproducción) y **vídeos públicos de Facebook**, usando **yt-dlp** como motor externo.

## Puesta en marcha

1. Instala Rust (https://rustup.rs) en Windows (toolchain `stable-x86_64-pc-windows-msvc`).
2. Al abrir UMD por primera vez aparece el **instalador de dependencias**: pulsa «Instalar» en yt-dlp y
   en FFmpeg (incluye FFprobe). Se descargan de GitHub (BtbN/FFmpeg-Builds y yt-dlp/yt-dlp), se verifica su
   SHA-256 contra la lista oficial y se guardan en `tools\`. Usa el `curl.exe` y `tar.exe` de Windows 10/11.
   Puedes volver a abrirlo en Ajustes → «Instalar dependencias…». Si prefieres hacerlo a mano, copia
   `yt-dlp.exe`, `ffmpeg.exe` y `ffprobe.exe` en `tools\` (ver `tools\LEEME.txt`).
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

- Analiza una URL y muestra título, canal, duración y miniatura. URLs admitidas (solo estos servidores; la URL se
  reconstruye en forma canónica antes de llegar a yt-dlp):
  - **YouTube**: `watch?v=`, `youtu.be`, `shorts`, `live`, `embed`, `music.youtube.com` y `playlist?list=`.
    Un enlace de vídeo que además trae `list=` descarga **solo ese vídeo**; para la lista pega su enlace `playlist?list=`.
  - **Facebook** (solo contenido **público**, sin iniciar sesión): `facebook.com/watch/?v=`, `/<página>/videos/<id>`,
    `/reel/<id>`, `/share/v/…`, `/share/r/…`, `video.php?v=` y `fb.watch`.
- **Listas de reproducción de YouTube**: al analizar una lista se muestran su título, autor y una **checklist con todos
  sus vídeos** (todos marcados al empezar; «Marcar todos» / «Ninguno»). Arriba están los selectores de la
  **configuración general**, con lo que vale para todos los vídeos: Contenido (vídeo + audio / solo audio), Contenedor y
  Resolución máxima (la mayor disponible que no la supere; si todas la superan, la más baja). Los marcados sin
  configuración propia se analizan justo antes de añadirlos y usan la general con su códec original y su idioma por
  defecto, **sin recodificar**: el que no se pueda guardar así (p. ej. AVI sin H.264) se omite y el resumen final dice
  cuántos y por qué.
  - **Configuración por vídeo**: el botón «Configurar» de cada fila analiza ese vídeo (una sola vez) y abre la **cascada
    completa** de siempre (contenedor, resolución, códec de vídeo y de audio, idiomas), solo para él, partiendo de la
    configuración general. Aquí sí puedes elegir un códec que **recodifique** (con su aviso). «Listo» guarda y marca el
    vídeo; «Usar la general» descarta su configuración propia. Cambiar después la configuración general no modifica los
    vídeos que ya configuraste. La fila muestra un resumen de su configuración propia.
  - «Descargar lista (N)» descarga solo los N marcados, en una subcarpeta con el nombre de la lista, añadiéndolos a la
    cola. Opción **Numerar los archivos** (`01 - título`…; el número es la posición en la lista, no en lo marcado).
    Nunca se sobrescribe (los nombres repetidos llevan « (1)»). Los privados o eliminados se omiten. Se leen como
    máximo los **200 primeros** vídeos. «Detener» frena la incorporación de vídeos nuevos; lo ya añadido se cancela
    desde la lista de descargas.
- **Facebook**: yt-dlp suele dar `hd`/`sd` ya combinados y **sin declarar códecs**. UMD los ofrece tal cual (MP4) o
  pasados a MKV sin recodificar, con el códec mostrado como «Original»; si no trae altura aparece como «Calidad
  estándar». Si la publicación contiene varios vídeos, hay que abrir uno y pegar su enlace.
- **Selectores en cascada** (nada preestablecido): Contenido (vídeo + audio / solo vídeo / solo audio) →
  Contenedor (MP4, MKV, WebM, AVI; en solo audio, los de la fuente) → Resolución → Códec de vídeo →
  Códec de audio. Cada lista solo contiene valores que **existen en el vídeo** y son **compatibles con lo
  elegido antes** (p. ej. AVI solo admite H.264 + AAC; WebM solo VP9/AV1 + Opus/Vorbis; MKV admite todo).
  **No hay selector de FPS**: siempre se conservan los originales (los más altos de esa resolución).
- **Idioma del audio** (checklist): si el vídeo ofrece varias pistas de audio (doblajes), se listan los
  idiomas compatibles con el contenedor y puedes marcar varios; se guardan como pistas de audio separadas
  (MP4, MKV, WebM). AVI y «solo audio» admiten una sola pista, así que marcar otro idioma sustituye al anterior.
  Todas las pistas comparten el mismo códec de audio.
- **Pausar / Reanudar**: el botón Pausar detiene yt-dlp conservando lo descargado (`.part`); Reanudar continúa
  desde ahí. No se puede pausar mientras se combinan pistas o se recodifica.
- **Actualizaciones**: al abrir, UMD consulta GitHub (sin enviar datos tuyos) y, si hay un yt-dlp más nuevo
  (compara su versión con la última publicada) o un paquete de FFmpeg distinto del que UMD instaló
  (compara el SHA-256; si FFmpeg lo pusiste a mano no se puede saber), muestra un aviso con el botón
  «Actualizar», que abre el instalador de dependencias. Se puede desactivar en Ajustes.
- **GPU al recodificar**: la primera vez (en cuanto hay FFmpeg) UMD detecta si hay un codificador por GPU
  que **funciona** en tu equipo (NVIDIA NVENC, Intel Quick Sync o AMD AMF), probándolo con una codificación
  corta con los mismos parámetros que usará la recodificación real. Si lo hay, se usa para H.264/H.265;
  si no, se recodifica con la CPU. Se puede desactivar o volver a detectar en Ajustes. Los codificadores
  por GPU son mucho más rápidos pero a igual tamaño suelen dar algo menos de calidad que x264/x265.
- La barra del enlace tiene un botón con el símbolo de portapapeles que pega el contenido sin Ctrl+V.
- El botón de tema claro/oscuro es un icono (círculo medio relleno).
- Si el códec pedido ya existe en el vídeo, se usa tal cual (solo se combina/remuxa con FFmpeg, sin pérdida).
  En las calidades altas (p. ej. VP9/AV1 a 4K) también se ofrecen **H.264 y H.265 «· recodificar»**: UMD
  descarga la fuente y la recodifica con FFmpeg (libx264 CRF 20 / libx265 CRF 24, audio sin tocar). La opción
  se marca en la lista y un aviso en negrita lo indica antes de descargar; el botón pasa a «Descargar y
  recodificar». Es lento y usa mucha CPU. Requiere un FFmpeg completo con libx264/libx265.
- **Nombre del archivo**: antes de descargar se muestra el título del vídeo como nombre editable (se sanea para
  Windows). Si ya existe un archivo con ese nombre, UMD pregunta: *Sobrescribir*, *Conservar ambos*
  (añade « (1)», « (2)»…) o *Cancelar*.
- En Descargas, cada vídeo completado tiene un icono de **carpeta**: abre el Explorador con el archivo seleccionado.
- Logo propio en la ventana, cabecera y `umd.exe` (`crates/umd-app/assets`, regenerable con `scripts/make-logo.py`).
- Cola con estado, porcentaje, tamaño, velocidad, ETA, cancelación y errores comprensibles.
- No incluye (versiones posteriores): otras plataformas, inicio de sesión o cookies
  (vídeos privados, de miembros o con restricción de edad), conversión a otros formatos de audio, perfiles de dispositivo,
  subtítulos, historial, plugins. Sin telemetría.

## Pruebas

```
cargo test --workspace
cargo clippy --workspace --all-targets
```
