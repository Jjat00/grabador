//! Vista previa en vivo mientras no se graba: un ffmpeg ligero (30 fps, 480 px)
//! atado a la app con un Job object, así muere aunque la app se cierre de golpe.

use crate::{camera, ffmpeg, hidden, preview_args, preview_file, screen_source, Result, PREVIEW_FPS, PREVIEW_SCALE};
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
    child: Child,
    job: Option<HANDLE>,
}

// El HANDLE del job solo se usa para cerrarlo al soltar el stream.
unsafe impl Send for PreviewStream {}

impl PreviewStream {
    pub fn start(target: PreviewTarget) -> Result<Self> {
        let mut args: Vec<String> = vec![];
        if let Some(name) = &target.camera {
            // Mismo modo que la grabación (cambiar de modo corrompe cuadros), decodificado a 1/4.
            args.extend(camera::input_args(name, &camera::best_mode(name)?, true));
            args.extend(["-filter_complex".into(), format!("[0:v]{PREVIEW_SCALE}[pc]")]);
            args.extend(preview_args("[pc]", preview_file(false, true), &[]));
        }
        if let Some(m) = target.monitor {
            args.extend(["-filter_complex".into(), format!("{},{PREVIEW_SCALE}[ps]", screen_source(m, PREVIEW_FPS))]);
            args.extend(preview_args("[ps]", preview_file(false, false), &[]));
        }
        let child = hidden(&ffmpeg()?)
            .args(["-hide_banner", "-loglevel", "error", "-y"])
            .args(args)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|e| e.to_string())?;
        let job = unsafe { kill_on_close(&child) };
        Ok(Self { target, child, job })
    }

    pub fn target(&self) -> &PreviewTarget {
        &self.target
    }

    pub fn alive(&mut self) -> bool {
        matches!(self.child.try_wait(), Ok(None))
    }
}

impl Drop for PreviewStream {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
        if let Some(job) = self.job.take() {
            unsafe {
                let _ = CloseHandle(job);
            }
        }
        let _ = fs::remove_file(preview_file(false, false));
        let _ = fs::remove_file(preview_file(false, true));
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
