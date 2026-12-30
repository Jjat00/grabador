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
  - **En vertical**: la Osmo girada sigue mandando un cuadro horizontal, con la imagen 9:16 al centro y barras negras. La vista previa las quita y, al guardar, el archivo queda solo vertical (1216×2160) **sin recodificar**: se reescriben los bloques JPEG del centro, con los píxeles idénticos. En «Ligera» se recodifica solo esa franja, porque Windows no abre un H.264 con ese recorte anotado. Si giras la cámara a mitad de la grabación, se guarda el cuadro completo.
  - Con la DJI Osmo se compensa lo que tarda en mandar la imagen (0,13 s) y la voz (0,56 s) por USB.
- Botón de maximizar (o doble clic en la vista previa; Esc para volver): vista previa grande. Con «Ambas», un clic en la miniatura intercambia pantalla y cámara en la vista.
- Audio del sistema y micrófono, mezclados.
- **Editor de video** incluido: botón «Editar» junto a la última grabación.
- App, CLI y MCP comparten estado: lo que inicia uno lo puede detener otro.

Requiere [ffmpeg](https://ffmpeg.org) en el `PATH` (`winget install ffmpeg`).

## Editor

Abre la grabación ya montada: la pantalla abajo y la cámara encima, vinculadas (lo que cortas en una se corta en la otra). Los proyectos se guardan solos y los originales nunca se tocan.

- **Cortar** (S), quitar lo de antes o después del cursor (Q / W), borrar cerrando el hueco (Supr), recortar arrastrando los bordes, mover entre pistas (pantalla y cámara juntas o por separado, con el botón «Juntas»), velocidad de 0,25× a 8×, deshacer.
- **Quitar silencios**: busca las pausas sin voz, las muestra en rojo y las quita todas de una vez.
- **Cámara encima**: arrástrala o cámbiale el tamaño en la vista previa; esquinas, mitad y mitad, círculo, bordes redondeados, recorte y opacidad. «Aplicar a toda la pista» copia el diseño a los demás cortes.
- **Agregar** (o arrastrar) videos, música, voces e imágenes; volumen y fundidos por clip. **Textos** con fondo, color y tamaño.
- Formatos 16:9, 9:16, 1:1 y 4:5. Exporta de 720p a 4K con la GPU, siempre desde los originales, y puede nivelar el volumen a −14 LUFS.

Para que la vista previa vaya fluida, los videos que Windows no reproduce bien (como el 4K MJPEG de la Osmo) usan una copia ligera que se borra sola a los 30 días sin uso.

## Filtros de color

Con la cámara activa, el botón «Filtros» sobre la vista previa abre una galería con miniaturas en vivo e intensidad:

- **Podcast y tutoriales**: ocho filtros para una persona hablando a cámara en interior (Piel natural, Estudio cálido, Entrevista de cine, LED suave…). Mantienen la piel en su tono, aunque una luz LED la ponga rosada, suavizan los brillos y controlan el color de las luces del fondo.
- **Cine**: ocho filtros incluidos (Teal & Orange, Bleach Bypass, Noir…).
- **Tus LUTs**: los `.cube` 3D que estén en `~/Videos/LUTs`; cada subcarpeta es un grupo. Los de D-Log van aparte: sobre video normal queman la imagen.

El video **se guarda original**, con el filtro anotado en el archivo. El editor lo aplica al abrirlo, se puede cambiar o quitar ahí, y queda en la imagen al exportar.

## Estructura

| Carpeta | Qué es |
|---|---|
| `core/` | Motor de grabación (ffmpeg + `ddagrab`), estado compartido, recuadro de grabación, filtros de color (`looks.rs`) y, en `editor/`, copias ligeras y exportación |
| `cli/` | Binario `grabador`: CLI con salida JSON y servidor MCP por stdio |
| `src-tauri/` + `ui/` | App de escritorio (Tauri 2, HTML/CSS/JS sin bundler); el editor está en `ui/editor/` |
| `ui-tests/` | Pruebas de la edición: `node --test "ui-tests/*.mjs"` |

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

Las grabaciones se guardan en `~/Videos/Grabador`; el estado, la configuración y los proyectos del editor, en `%LOCALAPPDATA%\tech.jaimeaza.grabador`.
