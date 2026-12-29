//! Vista previa en vivo para la ventana, sin archivos ni una llamada IPC por cuadro.
//!
//! ffmpeg (el de la grabación o el de la vista previa en reposo) manda cada
//! JPEG por UDP a 127.0.0.1 (ver `preview_args` en el core). Aquí se reciben y
//! se reenvían como MJPEG (`multipart/x-mixed-replace`) a la `<img>` de la
//! ventana, que los muestra sola en cuanto llegan.
//!
//! Antes la ventana leía un archivo por IPC: cada llamada pasaba por el hilo de
//! la ventana (4-50 ms) y, peor, leer el archivo hacía fallar a ffmpeg al
//! reemplazarlo, así que la miniatura iba a 10-15 fps y con retraso.
//!
//! El HTTP solo escucha en 127.0.0.1 y exige una clave aleatoria en la ruta.

use grabador_core::{self as core, vertical, PreviewPorts};
use std::collections::hash_map::RandomState;
use std::hash::{BuildHasher, Hasher};
use std::io::{BufRead, BufReader, Write};
use std::net::{TcpListener, TcpStream, UdpSocket};
use std::sync::{Arc, Condvar, Mutex};
use std::thread;
use std::time::{Duration, SystemTime};

const MAX_JPEG: usize = 4 << 20;
/// Cuadros seguidos con barras para dar la cámara por girada (~1/3 s): si no, un
/// cuadro oscuro suelto cambiaría la forma de la ventana.
const TURNED: u32 = 10;

/// Último cuadro de una fuente y su número de orden.
#[derive(Default)]
struct Latest {
    seq: u64,
    jpeg: Arc<Vec<u8>>,
}

#[derive(Default)]
struct Feed {
    latest: Mutex<Latest>,
    fresh: Condvar,
}

/// Abre los puertos UDP, los anuncia al core y levanta el HTTP local.
/// Devuelve la URL base (`http://127.0.0.1:puerto/clave`).
pub fn start() -> std::io::Result<String> {
    let screen = Arc::new(Feed::default());
    let camera = Arc::new(Feed::default());
    let ports = PreviewPorts { screen: receive(screen.clone(), false)?, camera: receive(camera.clone(), true)? };
    core::set_preview_ports(ports);

    let listener = TcpListener::bind("127.0.0.1:0")?;
    let port = listener.local_addr()?.port();
    let token = format!("{:016x}{:016x}", random(), random());
    let base = format!("http://127.0.0.1:{port}/{token}");
    thread::spawn(move || {
        for conn in listener.incoming().flatten() {
            let (token, screen, camera) = (token.clone(), screen.clone(), camera.clone());
            thread::spawn(move || {
                let _ = serve(conn, &token, &screen, &camera);
            });
        }
    });
    Ok(base)
}

/// Al cerrar la app: que las grabaciones siguientes vuelvan a escribir archivo.
pub fn stop() {
    core::set_preview_ports(PreviewPorts::default());
}

/// Quita las barras negras cuando la cámara está en vertical, igual que se hará con
/// el archivo ([`vertical`]): así el filtro y las miniaturas solo ven la imagen.
fn upright(jpeg: Vec<u8>, bars: &mut u32) -> Vec<u8> {
    match vertical::crop_jpeg(&jpeg) {
        None => *bars = 0,
        Some(c) => {
            if !c.blank {
                *bars = (*bars + 1).min(TURNED);
            }
            if *bars == TURNED {
                return c.jpeg;
            }
        }
    }
    jpeg
}

/// Hilo que recibe los JPEG de una fuente por UDP. Devuelve el puerto.
fn receive(feed: Arc<Feed>, camera: bool) -> std::io::Result<u16> {
    let socket = UdpSocket::bind("127.0.0.1:0")?;
    // El búfer por defecto (64 KB) no alcanza para un cuadro grande.
    let _ = socket2::SockRef::from(&socket).set_recv_buffer_size(4 << 20);
    let port = socket.local_addr()?.port();
    thread::spawn(move || {
        let mut buf = vec![0u8; 65536];
        let mut frame: Vec<u8> = vec![];
        let mut bars = 0;
        loop {
            // En Windows un UDP puede devolver errores sueltos (p. ej. WSAECONNRESET): se sigue.
            let Ok(n) = socket.recv(&mut buf) else { continue };
            // Un JPEG de más de 64 KB llega en varios datagramas: empieza en FFD8 y
            // termina en FFD9 (dentro de los datos, un FF siempre va seguido de 00).
            if buf[..n].starts_with(&[0xff, 0xd8]) {
                frame.clear();
            }
            frame.extend_from_slice(&buf[..n]);
            if frame.len() > MAX_JPEG {
                frame.clear();
            }
            if !frame.starts_with(&[0xff, 0xd8]) || !frame.ends_with(&[0xff, 0xd9]) {
                continue;
            }
            let mut jpeg = std::mem::take(&mut frame);
            if camera {
                jpeg = upright(jpeg, &mut bars);
            }
            let mut latest = feed.latest.lock().unwrap();
            latest.seq += 1;
            latest.jpeg = Arc::new(jpeg);
            feed.fresh.notify_all();
        }
    });
    Ok(port)
}

fn random() -> u64 {
    let mut h = RandomState::new().build_hasher();
    h.write_u128(SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0));
    h.finish()
}

/// `GET /<clave>/screen` o `/<clave>/camera`: MJPEG mientras la `<img>` siga conectada.
fn serve(mut conn: TcpStream, token: &str, screen: &Feed, camera: &Feed) -> std::io::Result<()> {
    let mut line = String::new();
    BufReader::new(&conn).read_line(&mut line)?;
    let path = line.split_whitespace().nth(1).unwrap_or("").split('?').next().unwrap_or("");
    let feed = match path.strip_prefix('/').and_then(|p| p.strip_prefix(token)) {
        Some("/screen") => screen,
        Some("/camera") => camera,
        _ => return conn.write_all(b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"),
    };
    conn.set_nodelay(true)?;
    conn.write_all(
        b"HTTP/1.1 200 OK\r\nContent-Type: multipart/x-mixed-replace; boundary=frame\r\n\
          Access-Control-Allow-Origin: http://tauri.localhost\r\nCache-Control: no-store\r\nConnection: close\r\n\r\n--frame\r\n",
    )?;
    let mut sent = 0;
    loop {
        // Espera un cuadro nuevo; el primero se manda al tiro si ya hay uno.
        let jpeg = {
            let latest = feed.latest.lock().unwrap();
            let (latest, _) = feed.fresh.wait_timeout_while(latest, Duration::from_secs(1), |l| l.seq == sent).unwrap();
            if latest.seq == sent {
                continue;
            }
            sent = latest.seq;
            latest.jpeg.clone()
        };
        // El separador va justo después del cuadro: así el navegador lo muestra
        // al instante en vez de esperar a que empiece el siguiente.
        write!(conn, "Content-Type: image/jpeg\r\nContent-Length: {}\r\n\r\n", jpeg.len())?;
        conn.write_all(&jpeg)?;
        conn.write_all(b"\r\n--frame\r\n")?;
    }
}
