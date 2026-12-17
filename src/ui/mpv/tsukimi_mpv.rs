use std::{
    cell::{Cell, RefCell},
    collections::HashMap,
    ffi::CString,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
};

use flume::{Receiver, Sender};
use gtk::glib::translate::FromGlib;
use libmpv2::{
    Format, Mpv, SetData,
    events::{Event, EventContext, PropertyData},
    mpv_node::MpvNode,
};
use tracing::warn;
use url::Url;

use super::options_matcher::{match_audio_channels, match_hwdec_interop, match_video_upscale};
use crate::{client::error::UserFacingError, ui::models::SETTINGS};

// GTK owns this facade. Only libmpv's thread-safe client handle crosses threads.
#[derive(Default)]
pub struct TsukimiMPV {
    worker: RefCell<Option<Worker>>,
    pub position: Cell<f64>,
    pub paused: Cell<bool>,
}

type Command = Box<dyn FnOnce(&Mpv, &Sender<ListenEvent>) + Send>;

struct Worker {
    // Drop our handle before disconnecting the queue. The worker owns the last
    // reference, so mpv_terminate_destroy never runs in the GTK close handler.
    mpv: Arc<Mpv>,
    commands: Sender<Command>,
    stopping: Arc<AtomicBool>,
}

impl Drop for Worker {
    fn drop(&mut self) {
        self.stopping.store(true, Ordering::Release);
        self.wake();
    }
}

impl Worker {
    fn wake(&self) {
        // mpv_wakeup also interrupts the next wait if we raced its entry.
        unsafe { libmpv2_sys::mpv_wakeup(self.mpv.ctx.as_ptr()) };
    }

    fn start(mpv: Mpv) -> anyhow::Result<(Self, Receiver<ListenEvent>)> {
        let mut events = EventContext::new(mpv.ctx);
        events
            .disable_deprecated_events()
            .map_err(|e| anyhow::anyhow!("mpv events: {e}"))?;
        for (id, (name, format)) in [
            ("duration", Format::Double),
            ("pause", Format::Flag),
            ("cache-speed", Format::Int64),
            ("track-list", Format::Node),
            ("paused-for-cache", Format::Flag),
            ("demuxer-cache-time", Format::Int64),
            ("time-pos", Format::Double),
            ("volume", Format::Int64),
            ("chapter-list", Format::Node),
            ("speed", Format::Double),
        ]
        .into_iter()
        .enumerate()
        {
            events
                .observe_property(name, format, id as u64)
                .map_err(|e| anyhow::anyhow!("mpv observe {name}: {e}"))?;
        }
        let (commands, rx) = flume::unbounded::<Command>();
        let (tx, updates) = flume::unbounded();
        let mpv = Arc::new(mpv);
        let stopping = Arc::new(AtomicBool::new(false));
        let worker = Self {
            mpv: mpv.clone(),
            commands,
            stopping: stopping.clone(),
        };
        std::thread::Builder::new()
            .name("mpv client".into())
            .spawn(move || {
                // One FIFO and one interruptible wait, even when playback is idle.
                // Never park a second time on an independent pause flag.
                while !stopping.load(Ordering::Acquire) {
                    if let Ok(command) = rx.try_recv() {
                        command(&mpv, &tx);
                        continue;
                    }
                    let event = events.wait_event(-1.0);
                    if stopping.load(Ordering::Acquire) {
                        break;
                    }
                    let update = match event {
                        Some(Ok(Event::Shutdown)) => {
                            let _ = tx.send(ListenEvent::Shutdown);
                            break;
                        }
                        Some(Ok(event)) => translate_event(event),
                        Some(Err(e)) => Some(ListenEvent::Error(e.to_user_facing())),
                        None => None,
                    };
                    if let Some(update) = update
                        && tx.send(update).is_err()
                    {
                        break;
                    }
                }
                // Discard queued work until GTK releases the renderer and handle.
                while rx.recv().is_ok() {}
                drop(events);
                drop(mpv);
            })?;
        Ok((worker, updates))
    }
}

pub enum TrackSelection {
    Track(i64),
    None,
}

impl std::fmt::Display for TrackSelection {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Track(id) => write!(f, "{id}"),
            Self::None => f.write_str("no"),
        }
    }
}

impl TsukimiMPV {
    pub fn start(&self) -> anyhow::Result<Receiver<ListenEvent>> {
        let mpv = Mpv::with_initializer(|init| {
            if SETTINGS.mpv_config() {
                init.set_property("config", true)?;
                init.set_property("config-dir", SETTINGS.mpv_config_dir())?;
            }
            // Native logs bypass the Rust diagnostic filter and can dump headers.
            init.set_property("terminal", false)?;
            init.set_property("log-file", "")?;
            init.set_property("input-vo-keyboard", true)?;
            init.set_property("input-default-bindings", true)?;
            // Some Emby servers filter stream requests by the leading product.
            // Name the upstream playback implementation and identify this fork too.
            let user_agent = format!(
                "Tsukimi/26.6.1 - {} ({}/{})",
                std::env::consts::OS,
                crate::CLIENT_ID,
                crate::config::version(),
            );
            init.set_property("user-agent", user_agent)?;
            init.set_property("video-timing-offset", 0)?;
            init.set_property("video-sync", "audio")?;
            match SETTINGS.mpv_video_output() {
                0 => {
                    init.set_property("vo", "libmpv")?;
                    init.set_property("osc", false)?;
                    init.set_property("osd-level", 0)?;
                }
                1 => init.set_property("vo", "gpu-next")?,
                2 => init.set_property("vo", "dmabuf-wayland")?,
                _ => return Err(libmpv2::Error::Raw(libmpv2::mpv_error::InvalidParameter)),
            }
            init.set_property(
                "demuxer-max-bytes",
                format!("{}MiB", SETTINGS.mpv_cache_size()),
            )?;
            init.set_property("cache-secs", (SETTINGS.mpv_cache_time()) as i64)?;
            init.set_property("volume", SETTINGS.mpv_default_volume() as i64)?;
            init.set_property("sub-font-size", SETTINGS.mpv_subtitle_size() as i64)?;
            init.set_property("sub-font", SETTINGS.mpv_subtitle_font())?;
            init.set_property("sub-scale", SETTINGS.mpv_subtitle_scale())?;
            init.set_property("hwdec", match_hwdec_interop(SETTINGS.mpv_hwdec()))?;
            init.set_property("scale", match_video_upscale(SETTINGS.mpv_video_scale()))?;
            if SETTINGS.mpv_action_after_video_end() == 1 {
                init.set_property("loop", "inf")?;
            } else {
                init.set_property("loop", "no")?;
            }
            init.set_property(
                "audio-channels",
                match_audio_channels(SETTINGS.mpv_audio_channel()),
            )?;
            if let Some(uri) = crate::client::proxy::get_proxy_settings() {
                let url =
                    Url::parse(&uri).map_or_else(|_| format!("http://{uri}"), |_| uri.to_string());
                init.set_property("http-proxy", url)?;
            }
            match SETTINGS.mpv_audio_preferred_lang() {
                1 => init.set_property("alang", "eng")?,
                2 => init.set_property("alang", "chs")?,
                3 => init.set_property("alang", "jpn")?,
                4 => init.set_property("alang", "chi")?,
                5 => init.set_property("alang", "ara")?,
                6 => init.set_property("alang", "nob")?,
                7 => init.set_property("alang", "por")?,
                8 => init.set_property("alang", "fre")?,
                _ => init.set_property("alang", "")?,
            }
            Ok(())
        })
        .map_err(|e| anyhow::anyhow!("mpv initialization: {e}"))?;
        let (worker, updates) = Worker::start(mpv)?;
        self.worker.replace(Some(worker));
        Ok(updates)
    }

    pub fn with_handle<T>(&self, f: impl FnOnce(&Mpv) -> anyhow::Result<T>) -> anyhow::Result<T> {
        let worker = self.worker.borrow();
        let worker = worker
            .as_ref()
            .ok_or_else(|| anyhow::anyhow!("mpv unavailable"))?;
        f(&worker.mpv)
    }

    pub fn shutdown(&self) {
        self.worker.take();
    }

    pub fn set_position(&self, value: f64) {
        self.set_property("time-pos", value);
    }

    pub fn position(&self) -> f64 {
        self.position.get()
    }

    pub fn paused(&self) -> bool {
        self.paused.get()
    }

    pub fn pause(&self, pause: bool) {
        self.set_property("pause", pause);
    }

    pub fn command_pause(&self) {
        self.command("cycle", &["pause"]);
    }

    pub fn add_sub(&self, url: &str) {
        self.command("sub-add", &[url, "select"]);
    }

    pub fn load_video(&self, url: &str) {
        self.command("loadfile", &[url, "replace"]);
    }

    pub fn set_start(&self, start_seconds: f64) {
        self.set_property("start", format!("{:.2}", start_seconds));
    }

    pub fn set_volume(&self, volume: i64) {
        self.set_property("volume", volume);
    }

    pub fn volume_scroll(&self, value: i64) {
        self.command("add", &["volume", &value.to_string()]);
    }

    pub fn set_speed(&self, speed: f64) {
        self.set_property("speed", speed);
    }

    pub fn set_aid(&self, aid: TrackSelection) {
        self.set_property("aid", aid.to_string());
    }

    pub fn set_sid(&self, sid: TrackSelection) {
        self.set_property("sid", sid.to_string());
    }

    pub fn seek_forward(&self, value: i64) {
        self.command("seek", &[&value.to_string()]);
    }

    pub fn seek_backward(&self, value: i64) {
        self.command("seek", &[&(-value).to_string()]);
    }

    pub fn press_key(&self, key: u32, state: gtk::gdk::ModifierType) {
        if let Some(keystr) = get_full_keystr(key, state) {
            self.command("keypress", &[&keystr]);
        }
    }

    pub fn release_key(&self, key: u32, state: gtk::gdk::ModifierType) {
        if let Some(keystr) = get_full_keystr(key, state) {
            self.command("keyup", &[&keystr]);
        }
    }

    pub fn stop(&self) {
        self.command("stop", &[]);
    }

    pub fn display_stats_toggle(&self) {
        self.command("script-binding", &["stats/display-stats-toggle"]);
    }

    pub fn set_slang(&self, value: String) {
        self.set_property("slang", value);
    }

    pub fn set_property<V>(&self, property: &str, value: V)
    where
        V: SetData + Send + 'static,
    {
        let property = property.to_owned();
        self.enqueue(move |mpv, _| {
            if let Err(e) = mpv.set_property(&property, value) {
                warn!("mpv set {property}: {e}");
            }
        });
    }

    fn enqueue(&self, command: impl FnOnce(&Mpv, &Sender<ListenEvent>) + Send + 'static) {
        if let Some(worker) = self.worker.borrow().as_ref()
            && worker.commands.send(Box::new(command)).is_ok()
        {
            worker.wake();
        }
    }

    fn command(&self, cmd: &'static str, args: &[&str]) {
        // The worker also handles external URLs. Explicitly reset any prior
        // server header before opening a different origin, including subtitles.
        let headers = matches!(cmd, "loadfile" | "sub-add").then(|| {
            crate::client::jellyfin_client::JELLYFIN_CLIENT
                .stream_token(args[0])
                .map(|token| format!("X-Emby-Token: {token}"))
                .unwrap_or_default()
        });
        // Use argv to keep server-provided URLs out of mpv's command language.
        let args = std::iter::once(cmd)
            .chain(args.iter().copied())
            .map(CString::new)
            .collect::<Result<Vec<_>, _>>();
        self.enqueue(move |mpv, tx| {
            if let Some(headers) = headers
                && mpv.set_property("http-header-fields", headers).is_err()
            {
                let _ = tx.send(ListenEvent::Error(
                    "Could not configure stream headers".into(),
                ));
                return;
            }
            let result = match args {
                Ok(args) => {
                    let mut argv: Vec<_> = args
                        .iter()
                        .map(|s| s.as_ptr())
                        .chain(std::iter::once(std::ptr::null()))
                        .collect();
                    // mpv_command borrows this null-terminated array for the call.
                    unsafe { libmpv2_sys::mpv_command(mpv.ctx.as_ptr(), argv.as_mut_ptr()) }
                }
                Err(_) => libmpv2::mpv_error::InvalidParameter,
            };
            if result < 0 {
                warn!("mpv command {cmd}: {result}");
                if cmd == "loadfile" {
                    let _ = tx.send(ListenEvent::Error(
                        libmpv2::Error::Raw(result).to_user_facing(),
                    ));
                }
            }
        });
    }
}

pub enum ListenEvent {
    Seek,
    PlaybackRestart,
    Eof(u32),
    FileLoaded,
    Duration(f64),
    Pause(bool),
    CacheSpeed(i64),
    Error(String),
    TrackList(MpvTracks),
    Volume(i64),
    Speed(f64),
    Shutdown,
    DemuxerCacheTime(i64),
    TimePos(f64),
    PausedForCache(bool),
    ChapterList(ChapterList),
}

fn translate_event(event: Event<'_>) -> Option<ListenEvent> {
    use PropertyData::{Double, Flag, Int64, Node};
    Some(match event {
        Event::PropertyChange { name, change, .. } => match (name, change) {
            ("duration", Double(v)) => ListenEvent::Duration(v),
            ("pause", Flag(v)) => ListenEvent::Pause(v),
            ("cache-speed", Int64(v)) => ListenEvent::CacheSpeed(v),
            ("track-list", Node(v)) => ListenEvent::TrackList(node_to_tracks(v)),
            ("chapter-list", Node(v)) => ListenEvent::ChapterList(node_to_chapter_list(v)),
            ("volume", Int64(v)) => ListenEvent::Volume(v),
            ("speed", Double(v)) => ListenEvent::Speed(v),
            ("demuxer-cache-time", Int64(v)) => ListenEvent::DemuxerCacheTime(v),
            ("time-pos", Double(v)) => ListenEvent::TimePos(v),
            ("paused-for-cache", Flag(v)) => ListenEvent::PausedForCache(v),
            _ => return None,
        },
        Event::Seek => ListenEvent::Seek,
        Event::PlaybackRestart => ListenEvent::PlaybackRestart,
        Event::EndFile(reason) => ListenEvent::Eof(reason),
        Event::FileLoaded => ListenEvent::FileLoaded,
        _ => return None,
    })
}

#[derive(Debug)]
pub struct MpvTrack {
    pub id: i64,
    pub title: String,
    pub lang: String,
    pub selected: bool,
}

pub struct MpvTracks {
    pub audio_tracks: Vec<MpvTrack>,
    pub sub_tracks: Vec<MpvTrack>,
}

fn entries(node: MpvNode) -> impl Iterator<Item = HashMap<String, MpvNode>> {
    node.array()
        .into_iter()
        .flatten()
        .filter_map(MpvNode::map)
        .map(Iterator::collect)
}

fn node_to_tracks(node: MpvNode) -> MpvTracks {
    let mut audio_tracks = Vec::new();
    let mut sub_tracks = Vec::new();
    for range in entries(node) {
        let Some(id) = range.get("id").and_then(MpvNode::i64) else {
            continue;
        };
        let track = MpvTrack {
            id,
            title: range
                .get("title")
                .and_then(MpvNode::str)
                .unwrap_or("unknown")
                .to_owned(),
            lang: range
                .get("lang")
                .and_then(MpvNode::str)
                .unwrap_or("unknown")
                .to_owned(),
            selected: range
                .get("selected")
                .and_then(MpvNode::bool)
                .unwrap_or(false),
        };
        match range.get("type").and_then(MpvNode::str) {
            Some("audio") => audio_tracks.push(track),
            Some("sub") => sub_tracks.push(track),
            _ => {}
        }
    }
    MpvTracks {
        audio_tracks,
        sub_tracks,
    }
}

pub struct ChapterList(pub Vec<Chapter>);

impl IntoIterator for ChapterList {
    type Item = Chapter;
    type IntoIter = std::vec::IntoIter<Chapter>;

    fn into_iter(self) -> Self::IntoIter {
        self.0.into_iter()
    }
}

pub struct Chapter {
    pub title: String,
    pub time: f64,
}

fn node_to_chapter_list(node: MpvNode) -> ChapterList {
    let mut chapters = Vec::new();
    for range in entries(node) {
        let Some(time) = range.get("time").and_then(MpvNode::f64) else {
            continue;
        };
        let title = range
            .get("title")
            .and_then(MpvNode::str)
            .unwrap_or("unknown")
            .to_owned();
        chapters.push(Chapter { title, time });
    }
    ChapterList(chapters)
}

fn get_full_keystr(key: u32, state: gtk::gdk::ModifierType) -> Option<String> {
    let modstr = get_modstr(state);
    let keystr = keyval_to_keystr(key);
    if let Some(keystr) = keystr {
        return Some(format!("{modstr}{keystr}"));
    }
    None
}

fn get_modstr(state: gtk::gdk::ModifierType) -> String {
    struct ModMap {
        mask: gtk::gdk::ModifierType,
        str: &'static str,
    }

    let mod_map = [
        ModMap {
            mask: gtk::gdk::ModifierType::SHIFT_MASK,
            str: "Shift+",
        },
        ModMap {
            mask: gtk::gdk::ModifierType::CONTROL_MASK,
            str: "Ctrl+",
        },
        ModMap {
            mask: gtk::gdk::ModifierType::ALT_MASK,
            str: "Alt+",
        },
        ModMap {
            mask: gtk::gdk::ModifierType::SUPER_MASK,
            str: "Meta+",
        },
    ];

    let mut result = String::new();

    for mod_item in &mod_map {
        if state.contains(mod_item.mask) {
            result.push_str(mod_item.str);
        }
    }

    result
}

const KEYSTRING_MAP: &[(&str, &str)] = &[
    ("PGUP", "Page_Up"),
    ("PGDWN", "Page_Down"),
    ("BS", "\x08"),
    ("SHARP", "#"),
    ("UP", "KP_Up"),
    ("DOWN", "KP_Down"),
    ("RIGHT", "KP_Right"),
    ("LEFT", "KP_Left"),
    ("RIGHT", "Right"),
    ("LEFT", "Left"),
    ("UP", "Up"),
    ("DOWN", "Down"),
    ("ESC", "\x1b"),
    ("DEL", "\x7f"),
    ("ENTER", "\r"),
    ("ENTER", "Return"),
    ("INS", "Insert"),
    ("VOLUME_LOWER", "AudioLowerVolume"),
    ("MUTE", "AudioMute"),
    ("VOLUME_UP", "AudioRaiseVolume"),
    ("PLAY", "AudioPlay"),
    ("STOP", "AudioStop"),
    ("PREV", "AudioPrev"),
    ("NEXT", "AudioNext"),
    ("FORWARD", "AudioForward"),
    ("REWIND", "AudioRewind"),
    ("MENU", "Menu"),
    ("HOMEPAGE", "HomePage"),
    ("MAIL", "Mail"),
    ("FAVORITES", "Favorites"),
    ("SEARCH", "Search"),
    ("SLEEP", "Sleep"),
    ("CANCEL", "Cancel"),
    ("RECORD", "AudioRecord"),
    ("", "Control_L"),
    ("", "Control_R"),
    ("", "Alt_L"),
    ("", "Alt_R"),
    ("", "Meta_L"),
    ("", "Meta_R"),
    ("", "Shift_L"),
    ("", "Shift_R"),
    ("", "grave"),
    ("SPACE", " "),
];

fn keyval_to_keystr(keyval: u32) -> Option<String> {
    let key = unsafe { gtk::gdk::Key::from_glib(keyval) };

    let key_name = if let Some(c) = key.to_unicode() {
        c.to_string()
    } else {
        key.name()?.to_string()
    };

    KEYSTRING_MAP
        .iter()
        .find(|(_, keyval_str)| **keyval_str == key_name)
        .map(|(keystr, _)| keystr.to_string())
        .or(Some(key_name))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration, Instant};

    fn player() -> (TsukimiMPV, Receiver<ListenEvent>) {
        let mpv = Mpv::with_initializer(|init| {
            init.set_property("config", false)?;
            init.set_property("vo", "null")?;
            init.set_property("ao", "null")
        })
        .unwrap();
        let (worker, updates) = Worker::start(mpv).unwrap();
        let player = TsukimiMPV::default();
        player.worker.replace(Some(worker));
        (player, updates)
    }

    fn assert_closed(events: Receiver<ListenEvent>) {
        let deadline = Instant::now() + Duration::from_secs(3);
        while events.recv_deadline(deadline).is_ok() {}
        assert!(events.is_disconnected(), "mpv worker did not exit");
    }

    #[test]
    fn ordered_commands_and_idle_shutdown() {
        let (player, events) = player();
        let (tx, rx) = flume::unbounded();
        for i in 1..=32 {
            player.set_volume(i);
            let tx = tx.clone();
            player.enqueue(move |mpv, _| {
                tx.send(mpv.get_property::<i64>("volume").unwrap()).unwrap();
            });
        }
        for i in 1..=32 {
            assert_eq!(rx.recv_timeout(Duration::from_secs(3)).unwrap(), i);
        }
        player.shutdown();
        player.shutdown();
        assert_closed(events);
    }

    #[test]
    fn shutdown_does_not_wait_for_command_or_execute_pending_work() {
        let (player, events) = player();
        let (entered, started) = flume::bounded(1);
        let (release, wait) = flume::bounded(1);
        player.enqueue(move |_, _| {
            entered.send(()).unwrap();
            let _ = wait.recv_timeout(Duration::from_secs(5));
        });
        started.recv_timeout(Duration::from_secs(3)).unwrap();
        let (sent, pending) = flume::bounded(1);
        player.enqueue(move |_, _| sent.send(()).unwrap());
        player.shutdown();
        release.send(()).unwrap();
        assert_closed(events);
        assert!(pending.is_empty());
    }

    #[test]
    fn unavailable_metadata_is_empty() {
        let tracks = node_to_tracks(MpvNode::None);
        assert!(tracks.audio_tracks.is_empty() && tracks.sub_tracks.is_empty());
        assert!(node_to_chapter_list(MpvNode::None).0.is_empty());
    }
}
