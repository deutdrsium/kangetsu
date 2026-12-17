use glib::Object;
use gtk::{gio, glib, subclass::prelude::*};
use libmpv2::SetData;

use super::tsukimi_mpv::TrackSelection;

mod imp {
    use std::cell::{Cell, RefCell};

    use anyhow::{Context, Result, ensure};
    use gtk::{gdk::GLContext, glib, prelude::*, subclass::prelude::*};

    use crate::ui::mpv::{
        page::MPVPage,
        renderer::{Gl, Renderer},
        tsukimi_mpv::TsukimiMPV,
    };

    #[derive(Default)]
    pub struct MPVGLArea {
        renderer: RefCell<Option<Renderer>>,
        mpv: TsukimiMPV,
        buffer_size: Cell<(i32, i32)>,
        events: RefCell<Option<glib::JoinHandle<()>>>,
        failed: Cell<bool>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for MPVGLArea {
        const NAME: &'static str = "MPVGLArea";
        type Type = super::MPVGLArea;
        type ParentType = gtk::GLArea;
    }

    impl ObjectImpl for MPVGLArea {
        fn dispose(&self) {
            self.shutdown();
        }
    }

    impl WidgetImpl for MPVGLArea {
        fn unrealize(&self) {
            self.shutdown();
            self.buffer_size.set((0, 0));
            self.parent_unrealize();
        }
    }

    impl GLAreaImpl for MPVGLArea {
        fn resize(&self, width: i32, height: i32) {
            // GTK reports device pixels, including fractional scale and rounding.
            self.parent_resize(width, height);
            self.buffer_size.set((width, height));

            #[cfg(windows)]
            if std::env::var_os("KANGETSU_DPI_LOG").is_some()
                && let Some(renderer) = self.renderer.borrow().as_ref()
            {
                tracing::info!(
                    "GLArea logical={}x{} buffer={width}x{height} viewport={:?}",
                    self.obj().width(),
                    self.obj().height(),
                    renderer.gl.viewport(),
                );
            }
        }

        fn render(&self, context: &GLContext) -> glib::Propagation {
            let (width, height) = self.buffer_size.get();
            if width <= 0 || height <= 0 || self.failed.get() {
                return glib::Propagation::Stop;
            }
            if let Some(renderer) = self.renderer.borrow().as_ref() {
                let result = if GLContext::current().as_ref() == Some(context) {
                    renderer.render(width, height)
                } else {
                    Err(anyhow::anyhow!("GLArea context is no longer current"))
                };
                if let Err(error) = result {
                    tracing::error!("Playback render api={:?}: {error}", context.api());
                    self.failed.set(true);
                    // Changing the stack or freeing the renderer during snapshot
                    // would re-enter GTK with the renderer still borrowed.
                    let weak = self.obj().downgrade();
                    glib::idle_add_local_once(move || {
                        if let Some(area) = weak.upgrade()
                            && area.imp().failed.get()
                        {
                            area.imp().shutdown();
                            if let Some(page) = area
                                .ancestor(MPVPage::static_type())
                                .and_downcast::<MPVPage>()
                            {
                                page.playback_failed();
                            }
                        }
                    });
                }
            }
            glib::Propagation::Stop
        }
    }

    impl MPVGLArea {
        pub fn mpv(&self) -> &TsukimiMPV {
            &self.mpv
        }

        pub fn prepare(&self, page: &MPVPage) -> Result<()> {
            if self.renderer.borrow().is_some() {
                return Ok(());
            }
            let obj = self.obj();
            // The stack has made the player visible. The top-level renderer can
            // be Vulkan or software. Always use GLArea's own GDK GL context.
            if !obj.is_realized() {
                WidgetExt::realize(&*obj);
            }
            if let Some(error) = obj.error() {
                anyhow::bail!("GTK GLArea: {error}");
            }
            let context = obj.context().context("missing GLArea context")?;
            obj.make_current();
            ensure!(
                GLContext::current().as_ref() == Some(&context),
                "could not make GLArea current"
            );
            let gl = Gl::load(&context)?;
            let events = self.mpv.start()?;
            let (tx, rx) = flume::bounded(1);
            let renderer = self
                .mpv
                .with_handle(|mpv| Renderer::new(mpv, gl, &context, tx))?;
            self.renderer.replace(Some(renderer));
            self.events.replace(Some(page.listen_events(events)));
            let weak = obj.downgrade();
            glib::spawn_future_local(async move {
                while rx.recv_async().await.is_ok() {
                    let Some(obj) = weak.upgrade() else { break };
                    obj.queue_render();
                }
            });
            Ok(())
        }

        pub fn shutdown(&self) {
            if let Some(events) = self.events.take() {
                events.abort();
            }
            self.failed.set(false);
            if let Some(renderer) = self.renderer.take() {
                let obj = self.obj();
                obj.make_current();
                drop(renderer);
            }
            self.mpv.shutdown();
        }
    }
}

glib::wrapper! {
    pub struct MPVGLArea(ObjectSubclass<imp::MPVGLArea>)
        @extends gtk::Widget ,gtk::GLArea,
        @implements gio::ActionGroup, gio::ActionMap, gtk::Accessible, gtk::Buildable,
                    gtk::ConstraintTarget, gtk::Native, gtk::ShortcutManager;
}

impl Default for MPVGLArea {
    fn default() -> Self {
        Self::new()
    }
}

impl MPVGLArea {
    pub fn new() -> Self {
        Object::builder().build()
    }

    pub fn play(&self, url: &str, start_seconds: f64) {
        let mpv = self.imp().mpv();
        tracing::info!("Starting video playback");
        mpv.set_start(start_seconds);
        mpv.load_video(url);
        mpv.pause(false);
    }

    pub fn add_sub(&self, url: &str) {
        self.imp().mpv().add_sub(url)
    }

    pub fn seek_forward(&self, value: i64) {
        self.imp().mpv().seek_forward(value)
    }

    pub fn seek_backward(&self, value: i64) {
        self.imp().mpv().seek_backward(value)
    }

    pub fn set_position(&self, value: f64) {
        self.imp().mpv().set_position(value)
    }

    pub fn position(&self) -> f64 {
        self.imp().mpv().position()
    }

    pub fn set_aid(&self, value: TrackSelection) {
        self.imp().mpv().set_aid(value)
    }

    pub fn set_sid(&self, value: TrackSelection) {
        self.imp().mpv().set_sid(value)
    }

    pub fn press_key(&self, key: u32, state: gtk::gdk::ModifierType) {
        self.imp().mpv().press_key(key, state)
    }

    pub fn release_key(&self, key: u32, state: gtk::gdk::ModifierType) {
        self.imp().mpv().release_key(key, state)
    }

    pub fn set_speed(&self, value: f64) {
        self.imp().mpv().set_speed(value)
    }

    pub fn set_volume(&self, value: i64) {
        self.imp().mpv().set_volume(value)
    }

    pub fn display_stats_toggle(&self) {
        self.imp().mpv().display_stats_toggle()
    }

    pub fn paused(&self) -> bool {
        self.imp().mpv().paused()
    }

    pub fn pause(&self) {
        self.imp().mpv().command_pause();
    }

    pub fn volume_scroll(&self, value: i64) {
        self.imp().mpv().volume_scroll(value)
    }

    pub fn set_slang(&self, value: String) {
        self.imp().mpv().set_slang(value)
    }

    pub fn set_property<V>(&self, property: &str, value: V)
    where
        V: SetData + Send + 'static,
    {
        self.imp().mpv().set_property(property, value)
    }
}
