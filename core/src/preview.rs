//! Vista previa en vivo mientras no se graba: un ffmpeg ligero (30 fps, hasta 1280 px)
//! atado a la app con un Job object, así muere aunque la app se cierre de golpe.

use crate::{camera, ffmpeg, full_speed, hidden, preview_args, preview_file, screen_source, Result, CAMERA_PREVIEW_SCALE, PREVIEW_FPS, PREVIEW_SCALE};
use std::fs;
use std::os::windows::io::AsRawHandle;
use std::process::{Child, Stdio};
use windows::Win32::Foundation::{CloseHandle, HANDLE};
use windows::Win32::System::JobObjects::{
    AssignProcessToJobObject, CreateJobObjectW, JobObjectExtendedLimitInformation, SetInformationJobObject,
    JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
};

/// Qué muestra la vista previa: la pantalla, la cámara o ambas.
#[derive(Clone, Debug, PartialEq)]
pub struct PreviewTarget {
    pub monitor: Option<u32>,
    pub camera: Option<String>,
}

impl PreviewTarget {
    /// Lo que se grabaría ahora según la configuración. `cameras` son las
    /// conectadas (ver [`camera::camera_names`]); se pasan para no sondear cada vez.
    pub fn current(cameras: &[String]) -> Self {
        let cfg = crate::get_config();
        let camera = (cfg.source != "pantalla")
            .then(|| cameras.iter().find(|c| c.eq_ignore_ascii_case(&cfg.camera)).or(cameras.first()).cloned())
            .flatten();
        let monitor = (cfg.source != "camara" || camera.is_none()).then(crate::target_monitor);
        Self { monitor, camera }
    }
}

pub struct PreviewStream {
    target: PreviewTarget,
    /// Un ffmpeg por fuente: en el mismo proceso, ffmpeg frena a la que va adelante.
    children: Vec<(Child, KillOnClose)>,
}

impl PreviewStream {
    pub fn start(target: PreviewTarget) -> Result<Self> {
        let mut jobs: Vec<Vec<String>> = vec![];
        if let Some(name) = &target.camera {
            // Mismo modo que la grabación (cambiar de modo corrompe cuadros), decodificado a menor resolución.
            let mut args = camera::live_args(name, &camera::best_mode(name)?);
            args.extend(["-filter_complex".into(), format!("[0:v]{CAMERA_PREVIEW_SCALE}[pc]")]);
            args.extend(preview_args("[pc]", false, true));
            jobs.push(args);
        }
        if let Some(m) = target.monitor {
            let mut args = vec!["-filter_complex".into(), format!("{},{PREVIEW_SCALE}[ps]", screen_source(m, PREVIEW_FPS))];
            args.extend(preview_args("[ps]", false, false));
            jobs.push(args);
        }
        let ff = ffmpeg()?;
        let mut stream = Self { target, children: vec![] }; // si uno falla, Drop cierra los demás
        for args in jobs {
            let child = hidden(&ff)
                .args(["-hide_banner", "-loglevel", "error", "-y"])
                .args(args)
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
                .map_err(|e| e.to_string())?;
            // Sin esto Windows la manda a los núcleos lentos y no alcanza a ir en vivo.
            full_speed(HANDLE(child.as_raw_handle()));
            let job = KillOnClose::new(&child);
            stream.children.push((child, job));
        }
        Ok(stream)
    }

    pub fn target(&self) -> &PreviewTarget {
        &self.target
    }

    pub fn alive(&mut self) -> bool {
        self.children.iter_mut().all(|(c, _)| matches!(c.try_wait(), Ok(None)))
    }
}

impl Drop for PreviewStream {
    fn drop(&mut self) {
        for (child, _) in &mut self.children {
            let _ = child.kill();
            let _ = child.wait();
        }
        let _ = fs::remove_file(preview_file(false, false));
        let _ = fs::remove_file(preview_file(false, true));
    }
}

/// Mientras viva, ata el proceso a la app: si la app se cierra de golpe, muere con ella.
pub(crate) struct KillOnClose(Option<HANDLE>);

// El HANDLE solo se usa para cerrarlo.
unsafe impl Send for KillOnClose {}

impl KillOnClose {
    pub(crate) fn new(child: &Child) -> Self {
        Self(unsafe { kill_on_close(child) })
    }
}

impl Drop for KillOnClose {
    fn drop(&mut self) {
        if let Some(job) = self.0.take() {
            unsafe {
                let _ = CloseHandle(job);
            }
        }
    }
}

unsafe fn kill_on_close(child: &Child) -> Option<HANDLE> {
    let job = CreateJobObjectW(None, None).ok()?;
    let mut info = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
    info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
    let ok = SetInformationJobObject(
        job,
        JobObjectExtendedLimitInformation,
        &info as *const _ as *const _,
        std::mem::size_of_val(&info) as u32,
    )
    .is_ok()
        && AssignProcessToJobObject(job, HANDLE(child.as_raw_handle())).is_ok();
    if ok {
        Some(job)
    } else {
        let _ = CloseHandle(job);
        None
    }
}
