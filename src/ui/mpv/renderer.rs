//! GTK-thread-only libmpv renderer. libmpv2 4.1 constructs a drop guard even
//! for failed creates and drops callback data before freeing the context. Use
//! the C render API so both lifetimes and the complete FBO layout are explicit.
use std::{
    ffi::{CStr, c_char, c_void},
    ptr::{NonNull, null_mut},
};

use anyhow::{Context, Result, ensure};
use flume::Sender;
use gtk::{gdk::GLContext, prelude::*};
use libloading::Library;
use libmpv2_sys as sys;
use sys::{
    mpv_render_param as Param, mpv_render_param_type_MPV_RENDER_PARAM_API_TYPE as API_TYPE,
    mpv_render_param_type_MPV_RENDER_PARAM_BLOCK_FOR_TARGET_TIME as BLOCK,
    mpv_render_param_type_MPV_RENDER_PARAM_FLIP_Y as FLIP_Y,
    mpv_render_param_type_MPV_RENDER_PARAM_OPENGL_FBO as FBO,
    mpv_render_param_type_MPV_RENDER_PARAM_OPENGL_INIT_PARAMS as INIT,
};

const END: Param = Param {
    type_: 0,
    data: null_mut(),
};

type GetInteger = unsafe extern "system" fn(u32, *mut i32);
type GetString = unsafe extern "system" fn(u32) -> *const c_char;

pub struct Gl {
    library: Box<Library>,
    get_integer: GetInteger,
}

impl Gl {
    pub fn load(context: &GLContext) -> Result<Self> {
        #[cfg(windows)]
        let library: Library =
            libloading::os::windows::Library::open_already_loaded("libepoxy-0.dll")
                .or_else(|_| libloading::os::windows::Library::open_already_loaded("epoxy-0.dll"))?
                .into();
        #[cfg(target_os = "macos")]
        let library = unsafe { Library::new("libepoxy.0.dylib") }?;
        #[cfg(all(unix, not(target_os = "macos")))]
        let library = unsafe { Library::new("libepoxy.so.0") }?;

        // Epoxy exports pointer variables. Keep the library loaded until mpv
        // has released every GL entry point, including during teardown.
        let (get_integer, get_string) = unsafe {
            let int = library.get::<*const Option<GetInteger>>(b"epoxy_glGetIntegerv")?;
            let string = library.get::<*const Option<GetString>>(b"epoxy_glGetString")?;
            (
                (**int).context("missing glGetIntegerv")?,
                (**string).context("missing glGetString")?,
            )
        };
        let string = |key| -> Result<String> {
            let value = unsafe { get_string(key) };
            ensure!(!value.is_null(), "glGetString({key:#x}) returned NULL");
            Ok(unsafe { CStr::from_ptr(value) }
                .to_string_lossy()
                .into_owned())
        };
        tracing::info!(
            "Playback GL api={:?} vendor={} renderer={} version={}",
            context.api(),
            string(0x1F00)?,
            string(0x1F01)?,
            string(0x1F02)?
        );
        Ok(Self {
            library: Box::new(library),
            get_integer,
        })
    }

    #[cfg(windows)]
    pub fn viewport(&self) -> [i32; 4] {
        let mut viewport = [0; 4];
        unsafe { (self.get_integer)(0x0BA2, viewport.as_mut_ptr()) };
        viewport
    }
}

unsafe extern "C" fn get_proc_address(data: *mut c_void, name: *const c_char) -> *mut c_void {
    // libmpv supplies a NUL-terminated GL symbol and the boxed library below.
    let library = unsafe { &*data.cast::<Library>() };
    let name = unsafe { CStr::from_ptr(name) };
    let symbol = [b"epoxy_".as_slice(), name.to_bytes()].concat();
    unsafe {
        library
            .get::<*const *mut c_void>(symbol.as_slice())
            .map_or(null_mut(), |ptr| **ptr)
    }
}

unsafe extern "C" fn update(data: *mut c_void) {
    // The callback can run on any thread. Coalesce frames without waiting for GTK.
    let tx = unsafe { &*data.cast::<Sender<()>>() };
    let _ = tx.try_send(());
}

pub struct Renderer {
    ctx: NonNull<sys::mpv_render_context>,
    pub gl: Gl,
    _updates: Box<Sender<()>>,
}

impl Renderer {
    pub fn new(
        mpv: &libmpv2::Mpv, mut gl: Gl, _context: &GLContext, tx: Sender<()>,
    ) -> Result<Self> {
        let mut init = sys::mpv_opengl_init_params {
            get_proc_address: Some(get_proc_address),
            get_proc_address_ctx: std::ptr::from_mut(&mut *gl.library).cast(),
        };
        let mut params = [
            Param {
                type_: API_TYPE,
                data: sys::MPV_RENDER_API_TYPE_OPENGL.as_ptr().cast_mut().cast(),
            },
            Param {
                type_: INIT,
                data: std::ptr::from_mut(&mut init).cast(),
            },
            END,
            END,
        ];
        #[cfg(target_os = "linux")]
        {
            use gdk_wayland::{WaylandDisplay, wayland_client::Proxy};
            use gdk_x11::X11Display;
            let display = _context.display();
            if let Some(x) = display.downcast_ref::<X11Display>() {
                params[2] = Param {
                    type_: sys::mpv_render_param_type_MPV_RENDER_PARAM_X11_DISPLAY,
                    data: unsafe { x.xdisplay() } as *mut c_void,
                };
            } else if let Some(wl) = display.downcast_ref::<WaylandDisplay>()
                && let Some(connection) = wl.wl_display()
            {
                params[2] = Param {
                    type_: sys::mpv_render_param_type_MPV_RENDER_PARAM_WL_DISPLAY,
                    data: connection.id().as_ptr().cast(),
                };
            }
        }
        let mut raw = null_mut();
        // Stack parameters are borrowed only during create. Both callback
        // targets have stable addresses and outlive mpv_render_context_free.
        let rc = unsafe {
            sys::mpv_render_context_create(&mut raw, mpv.ctx.as_ptr(), params.as_mut_ptr())
        };
        ensure!(rc >= 0, "mpv_render_context_create: {rc}");
        let ctx = NonNull::new(raw).context("NULL mpv render context")?;
        let mut tx = Box::new(tx);
        unsafe {
            sys::mpv_render_context_set_update_callback(
                raw,
                Some(update),
                std::ptr::from_mut(&mut *tx).cast(),
            );
        }
        Ok(Self {
            ctx,
            gl,
            _updates: tx,
        })
    }

    pub fn render(&self, w: i32, h: i32) -> Result<()> {
        let mut target = sys::mpv_opengl_fbo {
            fbo: 0,
            w,
            h,
            internal_format: 0,
        };
        unsafe { (self.gl.get_integer)(0x8CA6, &mut target.fbo) }; // GL_FRAMEBUFFER_BINDING
        let mut flip = 1_i32;
        let mut block = 0_i32;
        // GTK schedules presentation. Don't stall popup input on the video clock.
        let mut params = [
            Param {
                type_: FBO,
                data: std::ptr::from_mut(&mut target).cast(),
            },
            Param {
                type_: FLIP_Y,
                data: std::ptr::from_mut(&mut flip).cast(),
            },
            Param {
                type_: BLOCK,
                data: std::ptr::from_mut(&mut block).cast(),
            },
            END,
        ];
        let rc = unsafe { sys::mpv_render_context_render(self.ctx.as_ptr(), params.as_mut_ptr()) };
        ensure!(rc >= 0, "mpv_render_context_render: {rc} ({w}x{h})");
        Ok(())
    }
}

impl Drop for Renderer {
    fn drop(&mut self) {
        // Called with the owning GLArea current, before GTK tears it down.
        unsafe {
            sys::mpv_render_context_set_update_callback(self.ctx.as_ptr(), None, null_mut());
            sys::mpv_render_context_free(self.ctx.as_ptr());
        }
    }
}
