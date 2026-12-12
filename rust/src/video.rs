//! The video surface: mpv renders into an offscreen OpenGL framebuffer inside
//! egui's paint callback, which is then copied into the video's rectangle. egui
//! keeps drawing on top, so controls and badges can overlay the picture.

use std::ffi::{CStr, c_void};
use std::sync::{Arc, Mutex};

use eframe::egui;
use eframe::egui_glow::CallbackFn;
use eframe::glow::{self, HasContext};

use crate::mpv::{Mpv, RenderContext};

struct Surface {
    // Declared first, so it is freed before the framebuffer it draws into.
    render: RenderContext,
    fbo: glow::Framebuffer,
    texture: glow::Texture,
    size: (i32, i32),
}

// SAFETY: a Surface is only touched inside paint callbacks and `destroy`,
// which all run on the GL thread.
unsafe impl Send for Surface {}

type ProcAddress = Arc<dyn Fn(&CStr) -> *const c_void + Send + Sync>;

#[derive(Clone)]
pub struct VideoView {
    mpv: Arc<Mpv>,
    get_proc_address: ProcAddress,
    egui: egui::Context,
    surface: Arc<Mutex<Option<Surface>>>,
}

impl VideoView {
    /// Needs eframe's glow renderer, for its `get_proc_address`.
    pub fn new(cc: &eframe::CreationContext, mpv: Arc<Mpv>) -> Result<Self, String> {
        let get_proc_address = cc.get_proc_address.clone().ok_or("the OpenGL renderer is required")?;
        Ok(Self { mpv, get_proc_address, egui: cc.egui_ctx.clone(), surface: Arc::default() })
    }

    /// Whether mpv can draw yet. A stream opened before this sits at 0:00
    /// until the connect timeout, so open streams only once it holds.
    pub fn ready(&self) -> bool {
        self.surface.lock().unwrap().is_some()
    }

    pub fn paint(&self, ui: &egui::Ui, rect: egui::Rect) {
        let view = self.clone();
        let callback = CallbackFn::new(move |info, painter| {
            let px = info.viewport_in_pixels();
            let clip = info.clip_rect_in_pixels();
            // SAFETY: egui calls this on the GL thread with its context current.
            unsafe {
                view.render(painter.gl(), (px.left_px, px.from_bottom_px, px.width_px, px.height_px), clip);
            }
        });
        ui.painter().add(egui::PaintCallback { rect, callback: Arc::new(callback) });
    }

    unsafe fn render(&self, gl: &glow::Context, (x, y, w, h): (i32, i32, i32, i32), clip: egui::epaint::ViewportInPixels) {
        if w <= 0 || h <= 0 {
            return;
        }
        let mut slot = self.surface.lock().unwrap();
        if slot.is_none() {
            let egui = self.egui.clone();
            match RenderContext::new(self.mpv.clone(), self.get_proc_address.clone(), Box::new(move || egui.request_repaint())) {
                // SAFETY: on the GL thread, per this function's contract.
                Ok(render) => *slot = unsafe { Some(Surface::new(gl, render)) },
                Err(e) => {
                    log_once(&e);
                    return;
                }
            }
        }
        let surface = slot.as_mut().unwrap();
        // SAFETY: on the GL thread with the context current; state that egui
        // relies on is restored by egui_glow after every callback.
        unsafe {
            // Read before resizing, which binds the offscreen framebuffer.
            let target = gl.get_parameter_i32(glow::DRAW_FRAMEBUFFER_BINDING);
            if surface.size != (w, h) {
                surface.resize(gl, w, h);
            }
            gl.disable(glow::SCISSOR_TEST);
            surface.render.render(surface.fbo.0.get(), w, h);
            let target = std::num::NonZeroU32::new(target as u32).map(glow::NativeFramebuffer);
            gl.bind_framebuffer(glow::READ_FRAMEBUFFER, Some(surface.fbo));
            gl.bind_framebuffer(glow::DRAW_FRAMEBUFFER, target);
            gl.enable(glow::SCISSOR_TEST);
            gl.scissor(clip.left_px, clip.from_bottom_px, clip.width_px, clip.height_px);
            gl.blit_framebuffer(0, 0, w, h, x, y, x + w, y + h, glow::COLOR_BUFFER_BIT, glow::NEAREST);
            gl.bind_framebuffer(glow::FRAMEBUFFER, target);
        }
    }

    /// Frees the GL objects. Call from `eframe::App::on_exit`, which runs with
    /// the context current.
    pub fn destroy(&self, gl: Option<&glow::Context>) {
        if let (Some(surface), Some(gl)) = (self.surface.lock().unwrap().take(), gl) {
            // SAFETY: on the GL thread, from on_exit.
            unsafe {
                gl.delete_framebuffer(surface.fbo);
                gl.delete_texture(surface.texture);
            }
        }
    }
}

impl Surface {
    unsafe fn new(gl: &glow::Context, render: RenderContext) -> Self {
        // SAFETY: on the GL thread, per the caller.
        unsafe {
            let fbo = gl.create_framebuffer().expect("framebuffer");
            let texture = gl.create_texture().expect("texture");
            Self { render, fbo, texture, size: (0, 0) }
        }
    }

    unsafe fn resize(&mut self, gl: &glow::Context, w: i32, h: i32) {
        // SAFETY: on the GL thread, per the caller.
        unsafe {
            gl.bind_texture(glow::TEXTURE_2D, Some(self.texture));
            gl.tex_image_2d(
                glow::TEXTURE_2D,
                0,
                glow::RGBA8 as i32,
                w,
                h,
                0,
                glow::RGBA,
                glow::UNSIGNED_BYTE,
                glow::PixelUnpackData::Slice(None),
            );
            gl.tex_parameter_i32(glow::TEXTURE_2D, glow::TEXTURE_MIN_FILTER, glow::LINEAR as i32);
            gl.tex_parameter_i32(glow::TEXTURE_2D, glow::TEXTURE_MAG_FILTER, glow::LINEAR as i32);
            gl.bind_framebuffer(glow::FRAMEBUFFER, Some(self.fbo));
            gl.framebuffer_texture_2d(glow::FRAMEBUFFER, glow::COLOR_ATTACHMENT0, glow::TEXTURE_2D, Some(self.texture), 0);
            gl.bind_texture(glow::TEXTURE_2D, None);
        }
        self.size = (w, h);
    }
}

fn log_once(error: &str) {
    static LOGGED: std::sync::Once = std::sync::Once::new();
    LOGGED.call_once(|| eprintln!("video: {error}"));
}
