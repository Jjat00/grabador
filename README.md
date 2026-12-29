# Grabador

Grabador de pantalla y cámara para Windows en alta resolución: app de escritorio minimalista, CLI y servidor MCP para agentes.

- Resolución nativa, 30/60 FPS, codificación por GPU (NVENC, Quick Sync o AMF; si no hay, x264) → MP4.
  - Con Quick Sync (Intel) la pantalla va por GPU de punta a punta, sin pasar por la CPU; si no se puede, vuelve sola a la ruta por CPU.
  - ffmpeg corre con prioridad alta y fuera del «modo de eficiencia» de Windows 11, para que en CPUs híbridas no lo manden a los núcleos lentos.
  - El audio tiene búfer grande y se corrige con sus marcas de tiempo: si se pierde un trozo, queda silencio en vez de desincronizar el resto.
  - Pantalla, cámara y audio se graban en procesos separados con un reloj común y se unen al terminar: ninguno frena a otro y todos empiezan en el mismo instante.
  - Si la grabación se corta de golpe, quedan los archivos sueltos (`.mkv` y `_audio.mka`) en la carpeta.
- Vista previa en vivo dentro de la app, también antes de grabar: ffmpeg manda los cuadros por UDP local y la ventana los muestra como MJPEG, a los FPS de la fuente.
- Modo **Auto**: graba (y previsualiza) el monitor donde está el puntero; o fija uno.
- Recuadro rojo sutil alrededor del monitor que se graba; **no sale en el video** (`WDA_EXCLUDEFROMCAPTURE`).
- **Cámaras** (webcam, USB como la DJI Osmo, virtuales): graba solo la cámara o **pantalla + cámara** a la vez, en dos archivos sincronizados con el mismo audio. La cámara se graba en su modo de máxima resolución y, a igual resolución, el de más FPS.
  - Si la cámara entrega MJPEG (la Osmo: 3840×2160 a 30 fps) se guarda **tal cual, sin recodificar**, en `.mov`, con los cuadros alineados a 30 fps según la hora a la que llegan, no según las marcas de la cámara (la Osmo manda ~29,97 fps marcados como 30 y la imagen se iba corriendo respecto a la voz) y el color marcado (BT.709): calidad original y casi sin costo, así la pantalla sigue a 60 fps aunque se graben las dos. Pesa ~650 MB/min en 4K.
  - Solo cámara con calidad «Ligera» la recodifica a H.264 (`.mp4`).
  - Con la DJI Osmo se compensa lo que tarda en mandar la imagen (0,13 s) y la voz (0,36 s) por USB.
- Botón de maximizar (o doble clic en la vista previa; Esc para volver): vista previa grande. Con «Ambas», un clic en la miniatura intercambia pantalla y cámara en la vista.
- Audio del sistema y micrófono, mezclados.
- App, CLI y MCP comparten estado: lo que inicia uno lo puede detener otro.

Requiere [ffmpeg](https://ffmpeg.org) en el `PATH` (`winget install ffmpeg`).

## Estructura

| Carpeta | Qué es |
|---|---|
| `core/` | Motor de grabación (ffmpeg + `ddagrab`), estado compartido y recuadro de grabación |
| `cli/` | Binario `grabador`: CLI con salida JSON y servidor MCP por stdio |
| `src-tauri/` + `ui/` | App de escritorio (Tauri 2, HTML/CSS/JS sin bundler) |

## Instalar

```sh
cargo install --path cli                  # CLI + MCP → ~/.cargo/bin/grabador.exe
npx @tauri-apps/cli@2 build               # instalador en target/release/bundle/nsis/
```

## CLI

```sh
grabador start [--source pantalla|camara|ambas] [--camera "OsmoPocket4"] [--fps 60] [--quality maxima|alta] [--monitor 0] [--audio "Dispositivo"]... [--no-audio] [--name x]
grabador stop                 # detiene y devuelve la ruta del MP4
grabador record 10            # graba 10 s y espera el archivo
grabador status
grabador screenshot
grabador list [-n 10]
grabador devices              # dispositivos de audio
grabador monitors             # monitores y el que se grabaría ahora
grabador cameras              # cámaras y el modo (máx. resolución y FPS) con que se grabarían
grabador config [--source ambas] [--camera ...] [--fps ...] [--monitor 1 | --follow-mouse]   # valores por defecto
```

Con `ambas` se guardan `nombre.mp4` (pantalla) y `nombre_camara.mov` (cámara); `stop` los devuelve en `last_file` y `last_camera_file`.

## MCP

```sh
claude mcp add grabador -s user -- grabador mcp
```

Herramientas: `start_recording`, `stop_recording`, `record_clip`, `recording_status`, `take_screenshot`, `list_recordings`, `list_audio_devices`, `list_monitors`, `list_cameras`. `start_recording` y `record_clip` aceptan `source` y `camera`.

Las grabaciones se guardan en `~/Videos/Grabador`; el estado y la configuración, en `%LOCALAPPDATA%\tech.jaimeaza.grabador`.
