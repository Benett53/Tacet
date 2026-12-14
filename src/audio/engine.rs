//! The audio thread.
//!
//! libpulse runs its own event loop thread (the "threaded mainloop"); its
//! callbacks only turn what they get into owned values and push them into
//! channels. This thread owns all state and holds the mainloop lock only for
//! the moment a request is issued.
//!
//! Rules (blocking, routing, the level lock) are enforced here rather than in
//! the UI, so a blocked program is muted within milliseconds of opening its
//! stream even while the window is hidden and the UI thread sleeps.

use std::cell::RefCell;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use crossbeam_channel::{Receiver, RecvTimeoutError, Sender, select, unbounded};
use libpulse_binding as pulse;
use pulse::callbacks::ListResult;
use pulse::context::introspect::{SourceInfo as PaSourceInfo, SourceOutputInfo};
use pulse::context::subscribe::{Facility, InterestMaskSet, Operation as SubscribeOperation};
use pulse::context::{Context, FlagSet as ContextFlags, State};
use pulse::def::BufferAttr;
use pulse::mainloop::threaded::Mainloop;
use pulse::proplist::Proplist;
use pulse::sample::{Format, Spec};
use pulse::stream::{FlagSet as StreamFlags, PeekResult, Stream};
use pulse::volume::{ChannelVolumes, Volume};

use super::ledger::{Entry, Ledger, RESTORE_PROPERTIES};
use super::{Command, Event, Recorder, Rules, Snapshot, SourceInfo};
use crate::identity::{Resolver, StreamFacts};

const QUERY_TIMEOUT: Duration = Duration::from_secs(3);
/// Highest level the UI offers; PipeWire accepts more, nobody needs it.
pub const MAX_PERCENT: u16 = 400;

pub struct AudioHandle {
    pub commands: Sender<Command>,
    pub events: Receiver<Event>,
    thread: Option<JoinHandle<()>>,
}

impl AudioHandle {
    pub fn send(&self, command: Command) {
        let _ = self.commands.send(command);
    }
}

impl Drop for AudioHandle {
    /// Waits until the engine has given back every mute it holds.
    fn drop(&mut self) {
        let _ = self.commands.send(Command::Shutdown);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

/// Start the audio thread. `wake` runs after every event so the UI repaints
/// even when it is otherwise idle.
///
/// `ledger` is where the mutes Tacet holds are noted until they are undone.
pub fn spawn<F>(ledger: PathBuf, wake: F) -> AudioHandle
where
    F: Fn() + Send + 'static,
{
    let (command_tx, command_rx) = unbounded::<Command>();
    let (event_tx, event_rx) = unbounded::<Event>();

    let thread = std::thread::Builder::new()
        .name("tacet-audio".into())
        .spawn(move || {
            // Rules and the meter outlive a reconnect of the sound server.
            let mut rules = Rules::default();
            let mut meter = false;
            let mut mic_muted = false;
            let mut reported = false;
            let mut have_rules = false;
            // Mutes left behind by a run that did not end cleanly are undone
            // once it is known which programs are blocked.
            let mut recovered = false;
            loop {
                match Engine::connect(event_tx.clone(), &ledger) {
                    Ok(mut engine) => {
                        reported = false;
                        engine.rules = rules.clone();
                        engine.mic_muted_by_us = mic_muted;
                        engine.have_rules = have_rules;
                        engine.recovered = recovered;
                        engine.apply_rules_to_all();
                        engine.recover();
                        engine.set_meter(meter);
                        let exit = engine.run(&command_rx, &wake);
                        have_rules = engine.have_rules;
                        recovered = engine.recovered;
                        rules = engine.rules.clone();
                        meter = engine.meter_wanted;
                        mic_muted = engine.mic_muted_by_us;
                        if exit == Exit::Shutdown {
                            engine.release_all();
                            break;
                        }
                        let _ = event_tx.send(Event::Problem("Sound server disconnected".into()));
                        wake();
                    }
                    Err(error) => {
                        if !reported {
                            let _ =
                                event_tx.send(Event::Problem(format!("No sound server: {error}")));
                            wake();
                            reported = true;
                        }
                    }
                }
                // Commands sent while disconnected still count.
                loop {
                    match command_rx.recv_timeout(Duration::from_secs(2)) {
                        Ok(Command::Shutdown) | Err(RecvTimeoutError::Disconnected) => return,
                        Ok(Command::Rules(new)) => {
                            rules = new;
                            have_rules = true;
                        }
                        Ok(Command::Meter(on)) => meter = on,
                        Ok(Command::SetMicMuted(on)) => mic_muted = on,
                        Ok(_) => {}
                        Err(RecvTimeoutError::Timeout) => break,
                    }
                }
            }
        })
        .expect("audio thread must start");

    AudioHandle {
        commands: command_tx,
        events: event_rx,
        thread: Some(thread),
    }
}

#[derive(PartialEq, Eq)]
enum Exit {
    Shutdown,
    Disconnected,
}

/// A recording stream.
#[derive(Debug, Clone)]
struct Capture {
    index: u32,
    key: String,
    label: String,
    icon: Option<String>,
    detail: String,
    pid: u32,
    source: u32,
    muted: bool,
    /// Opened but paused: the program holds the microphone without
    /// recording. Games do this for voice chat.
    corked: bool,
    /// Where WirePlumber stores this stream's mute state.
    restore: Option<(&'static str, String)>,
    channels: u8,
}

/// A recording stream as the server describes it, before it is matched to
/// a program. Owned, so it can leave the libpulse callback.
#[derive(Debug, Clone)]
struct RawCapture {
    index: u32,
    pid: u32,
    binary: Option<String>,
    application: Option<String>,
    icon: Option<String>,
    node: Option<String>,
    /// Client that owns the stream; native PipeWire streams carry the
    /// process id only there.
    client: Option<u32>,
    source: u32,
    muted: bool,
    corked: bool,
    restore: Option<(&'static str, String)>,
    channels: u8,
}

#[derive(Debug, Clone)]
struct Source {
    index: u32,
    name: String,
    description: String,
    muted: bool,
    volume: u16,
    channels: u8,
    monitor: bool,
    virtual_source: bool,
}

#[derive(Debug, Clone, Copy)]
struct Notice {
    facility: Facility,
    operation: SubscribeOperation,
    index: u32,
}

fn to_percent(volumes: &ChannelVolumes) -> u16 {
    let ratio = f64::from(volumes.avg().0) / f64::from(Volume::NORMAL.0);
    (ratio * 100.0).round().clamp(0.0, f64::from(MAX_PERCENT)) as u16
}

fn to_volumes(percent: u16, channels: u8) -> ChannelVolumes {
    let raw =
        (f64::from(Volume::NORMAL.0) * f64::from(percent.min(MAX_PERCENT)) / 100.0).round() as u32;
    let mut volumes = ChannelVolumes::default();
    volumes.set(channels.max(1), Volume(raw));
    volumes
}

fn prop(list: &Proplist, key: &str) -> Option<String> {
    list.get_str(key)
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty())
}

/// Poll `done` for up to two seconds.
fn wait_until(mut done: impl FnMut() -> bool) -> bool {
    let deadline = Instant::now() + Duration::from_secs(2);
    while !done() {
        if Instant::now() > deadline {
            return false;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    true
}

/// Streams that are not a program listening to the microphone: Tacet's own
/// meter, the sound server's own modules (filter chains, loopbacks, echo
/// cancellation) and level meters of mixers.
fn is_internal(props: &Proplist, pid: u32) -> bool {
    if pid == std::process::id() {
        return true;
    }
    if prop(props, "application.process.binary").as_deref() == Some("pipewire") {
        return true;
    }
    if prop(props, "node.passive").as_deref() == Some("true") {
        return true;
    }
    // Recorders of program output (screen-share audio, visualisers).
    if prop(props, "stream.capture.sink").as_deref() == Some("true") {
        return true;
    }
    // Peak-detect streams of pavucontrol, plasma-pa and the like.
    prop(props, "stream.monitor").as_deref() == Some("true")
        || prop(props, "media.name").as_deref() == Some("Peak detect")
}

fn stream_from(info: &SourceOutputInfo) -> Option<RawCapture> {
    let props = &info.proplist;
    let pid: u32 = prop(props, "application.process.id")
        .and_then(|pid| pid.parse().ok())
        .unwrap_or(0);
    if is_internal(props, pid) {
        return None;
    }
    Some(RawCapture {
        index: info.index,
        pid,
        binary: prop(props, "application.process.binary"),
        application: prop(props, "application.name"),
        icon: prop(props, "application.icon_name"),
        node: prop(props, "node.name"),
        client: info.client,
        source: info.source,
        muted: info.mute,
        corked: info.corked,
        restore: restore_key(props),
        channels: info.sample_spec.channels,
    })
}

fn restore_key(props: &Proplist) -> Option<(&'static str, String)> {
    RESTORE_PROPERTIES
        .iter()
        .find_map(|&name| props.get_str(name).map(|value| (name, value)))
}

fn source_from(info: &PaSourceInfo) -> Option<Source> {
    let name = info.name.as_deref()?.to_string();
    let props = &info.proplist;
    let monitor = info.monitor_of_sink.is_some() || name.ends_with(".monitor");
    // Hardware inputs carry a device; filter chains, loopbacks and null
    // sinks do not.
    let virtual_source = prop(props, "device.api").is_none() && !monitor;
    Some(Source {
        index: info.index,
        description: info
            .description
            .as_deref()
            .map(str::to_string)
            .unwrap_or_else(|| name.clone()),
        name,
        muted: info.mute,
        volume: to_percent(&info.volume),
        channels: info.volume.len(),
        monitor,
        virtual_source,
    })
}

/// Level meter: a peak-detect recording stream on the default input.
struct Meter {
    stream: Rc<RefCell<Stream>>,
    source: String,
}

struct Engine {
    events: Sender<Event>,
    notices: Receiver<Notice>,
    peaks: Receiver<f32>,
    peak_tx: Sender<f32>,

    meter: Option<Meter>,
    // Declared before the mainloop so they are dropped first.
    context: Context,
    mainloop: Mainloop,

    sources: HashMap<u32, Source>,
    default_source: String,
    streams: HashMap<u32, Capture>,
    resolver: Resolver,
    /// Programs with at least one stream that is really recording.
    active: HashSet<String>,

    rules: Rules,
    /// Streams this engine already moved for a route, so a program the user
    /// moves elsewhere by hand is not dragged back on every change.
    routed: HashSet<u32>,
    /// Set while Tacet holds the microphone muted.
    mic_muted_by_us: bool,
    meter_wanted: bool,
    last_peak_sent: Instant,

    ledger: Ledger,
    have_rules: bool,
    recovered: bool,
}

impl Drop for Engine {
    fn drop(&mut self) {
        self.stop_meter();
        self.mainloop.lock();
        self.context.set_subscribe_callback(None);
        self.context.disconnect();
        self.mainloop.unlock();
        self.mainloop.stop();
    }
}

impl Engine {
    fn connect(events: Sender<Event>, ledger: &Path) -> Result<Self, String> {
        let mut mainloop = Mainloop::new().ok_or("mainloop")?;
        let mut properties = Proplist::new().ok_or("proplist")?;
        let _ = properties.set_str("application.name", "Tacet");
        let _ = properties.set_str("application.id", "tacet");
        let _ = properties.set_str("application.icon_name", "tacet");
        let mut context =
            Context::new_with_proplist(&mainloop, "Tacet", &properties).ok_or("context")?;

        context
            .connect(None, ContextFlags::NOAUTOSPAWN, None)
            .map_err(|error| error.to_string().unwrap_or_else(|| format!("{error:?}")))?;
        mainloop
            .start()
            .map_err(|error| error.to_string().unwrap_or_else(|| format!("{error:?}")))?;

        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            mainloop.lock();
            let state = context.get_state();
            mainloop.unlock();
            match state {
                State::Ready => break,
                State::Failed | State::Terminated => {
                    mainloop.stop();
                    return Err("connection refused".into());
                }
                _ if Instant::now() > deadline => {
                    mainloop.stop();
                    return Err("connection timed out".into());
                }
                _ => std::thread::sleep(Duration::from_millis(10)),
            }
        }

        let (notice_tx, notice_rx) = unbounded::<Notice>();
        mainloop.lock();
        context.set_subscribe_callback(Some(Box::new(move |facility, operation, index| {
            if let (Some(facility), Some(operation)) = (facility, operation) {
                let _ = notice_tx.send(Notice {
                    facility,
                    operation,
                    index,
                });
            }
        })));
        let _ = context.subscribe(
            InterestMaskSet::SOURCE | InterestMaskSet::SOURCE_OUTPUT | InterestMaskSet::SERVER,
            |_| {},
        );
        mainloop.unlock();

        let (peak_tx, peak_rx) = unbounded::<f32>();
        let mut engine = Self {
            events,
            notices: notice_rx,
            peaks: peak_rx,
            peak_tx,
            meter: None,
            context,
            mainloop,
            sources: HashMap::new(),
            default_source: String::new(),
            streams: HashMap::new(),
            resolver: Resolver::new(),
            active: HashSet::new(),
            rules: Rules::default(),
            routed: HashSet::new(),
            mic_muted_by_us: false,
            meter_wanted: false,
            last_peak_sent: Instant::now(),
            ledger: Ledger::load(ledger),
            have_rules: false,
            recovered: false,
        };
        engine.reload();
        Ok(engine)
    }

    fn connected(&mut self) -> bool {
        self.mainloop.lock();
        let state = self.context.get_state();
        self.mainloop.unlock();
        state == State::Ready
    }

    // --- Queries -----------------------------------------------------------

    fn collect<T: Send + 'static>(
        &mut self,
        issue: impl FnOnce(&Context, Sender<Option<T>>),
    ) -> Vec<T> {
        let (tx, rx) = unbounded::<Option<T>>();
        self.mainloop.lock();
        issue(&self.context, tx);
        self.mainloop.unlock();

        let mut items = Vec::new();
        let deadline = Instant::now() + QUERY_TIMEOUT;
        while let Ok(Some(item)) = rx.recv_deadline(deadline) {
            items.push(item);
        }
        items
    }

    fn all_streams(&mut self) -> Vec<RawCapture> {
        self.collect(|context, tx| {
            context
                .introspect()
                .get_source_output_info_list(move |result| match result {
                    ListResult::Item(info) => {
                        if let Some(stream) = stream_from(info) {
                            let _ = tx.send(Some(stream));
                        }
                    }
                    _ => {
                        let _ = tx.send(None);
                    }
                });
        })
    }

    fn stream(&mut self, index: u32) -> Option<RawCapture> {
        self.collect(|context, tx| {
            context
                .introspect()
                .get_source_output_info(index, move |result| match result {
                    ListResult::Item(info) => {
                        if let Some(stream) = stream_from(info) {
                            let _ = tx.send(Some(stream));
                        }
                    }
                    _ => {
                        let _ = tx.send(None);
                    }
                });
        })
        .pop()
    }

    /// Process id and executable of a client.
    fn client_process(&mut self, index: u32) -> Option<(u32, Option<String>)> {
        self.collect(|context, tx| {
            context
                .introspect()
                .get_client_info(index, move |result| match result {
                    ListResult::Item(info) => {
                        let pid = prop(&info.proplist, "application.process.id")
                            .and_then(|pid| pid.parse::<u32>().ok());
                        let binary = prop(&info.proplist, "application.process.binary");
                        if let Some(pid) = pid {
                            let _ = tx.send(Some((pid, binary)));
                        }
                    }
                    _ => {
                        let _ = tx.send(None);
                    }
                });
        })
        .pop()
    }

    fn all_sources(&mut self) -> Vec<Source> {
        self.collect(|context, tx| {
            context
                .introspect()
                .get_source_info_list(move |result| match result {
                    ListResult::Item(info) => {
                        if let Some(source) = source_from(info) {
                            let _ = tx.send(Some(source));
                        }
                    }
                    _ => {
                        let _ = tx.send(None);
                    }
                });
        })
    }

    fn source(&mut self, index: u32) -> Option<Source> {
        self.collect(|context, tx| {
            context
                .introspect()
                .get_source_info_by_index(index, move |result| match result {
                    ListResult::Item(info) => {
                        if let Some(source) = source_from(info) {
                            let _ = tx.send(Some(source));
                        }
                    }
                    _ => {
                        let _ = tx.send(None);
                    }
                });
        })
        .pop()
    }

    fn default_source_name(&mut self) -> String {
        self.collect(|context, tx| {
            context.introspect().get_server_info(move |info| {
                let _ = tx.send(info.default_source_name.as_deref().map(str::to_string));
                let _ = tx.send(None);
            });
        })
        .pop()
        .unwrap_or_default()
    }

    fn reload(&mut self) {
        self.sources = self
            .all_sources()
            .into_iter()
            .map(|source| (source.index, source))
            .collect();
        self.default_source = self.default_source_name();
        let streams = self.all_streams();
        let live: HashSet<u32> = streams.iter().map(|stream| stream.index).collect();
        self.routed.retain(|index| live.contains(index));
        self.streams = streams
            .into_iter()
            .filter_map(|raw| self.capture(raw))
            .map(|stream| (stream.index, stream))
            .collect();
        // What already records at startup is not news.
        self.active = self.active_programs();
    }

    /// Whether `index` is a microphone or other input. Monitors of outputs
    /// and streams linked straight to other programs (no source at all) are
    /// not, so they are not listed.
    fn is_input(&self, index: u32) -> bool {
        self.sources
            .get(&index)
            .is_some_and(|source| !source.monitor)
    }

    /// Match a raw stream to its program, if it records from an input.
    fn capture(&mut self, mut raw: RawCapture) -> Option<Capture> {
        if !self.is_input(raw.source) {
            return None;
        }
        if raw.pid == 0
            && let Some(client) = raw.client
            && let Some((pid, binary)) = self.client_process(client)
        {
            if pid == std::process::id() {
                return None;
            }
            raw.pid = pid;
            if raw.binary.is_none() {
                raw.binary = binary;
            }
        }
        let identity = self.resolver.resolve(&StreamFacts {
            pid: raw.pid,
            binary: raw.binary.as_deref(),
            application: raw.application.as_deref(),
            icon: raw.icon.as_deref(),
            node: raw.node.as_deref(),
        })?;
        Some(Capture {
            index: raw.index,
            key: identity.key,
            label: identity.label,
            icon: identity.icon,
            detail: identity.detail,
            pid: raw.pid,
            source: raw.source,
            muted: raw.muted,
            corked: raw.corked,
            restore: raw.restore,
            channels: raw.channels,
        })
    }

    fn active_programs(&self) -> HashSet<String> {
        self.streams
            .values()
            .filter(|stream| !stream.corked)
            .map(|stream| stream.key.clone())
            .collect()
    }

    /// Report programs that started recording since the last call.
    fn announce_started<F: Fn()>(&mut self, wake: &F) {
        let now = self.active_programs();
        for key in now.difference(&self.active) {
            let Some(stream) = self.streams.values().find(|s| &s.key == key && !s.corked) else {
                continue;
            };
            let _ = self.events.send(Event::Started {
                key: key.clone(),
                label: stream.label.clone(),
                blocked: self.rules.blocked.contains(key),
            });
            wake();
        }
        self.active = now;
    }

    fn source_by_name(&self, name: &str) -> Option<&Source> {
        self.sources.values().find(|source| source.name == name)
    }

    // --- Main loop ---------------------------------------------------------

    fn run<F: Fn()>(&mut self, commands: &Receiver<Command>, wake: &F) -> Exit {
        self.publish(wake);
        let heartbeat = Duration::from_secs(5);

        loop {
            select! {
                recv(commands) -> command => match command {
                    Ok(Command::Shutdown) | Err(_) => return Exit::Shutdown,
                    Ok(command) => self.handle_command(command, wake),
                },
                recv(self.notices) -> notice => {
                    if let Ok(notice) = notice {
                        self.handle_notice(notice);
                        // Several notices usually come in a burst; one
                        // snapshot for all of them is enough.
                        while let Ok(notice) = self.notices.try_recv() {
                            self.handle_notice(notice);
                        }
                        self.announce_started(wake);
                        self.publish(wake);
                    }
                },
                recv(self.peaks) -> peak => {
                    if let Ok(mut peak) = peak {
                        while let Ok(next) = self.peaks.try_recv() {
                            peak = peak.max(next);
                        }
                        if self.last_peak_sent.elapsed() >= Duration::from_millis(30) {
                            self.last_peak_sent = Instant::now();
                            let _ = self.events.send(Event::Peak(peak.clamp(0.0, 1.0)));
                            wake();
                        }
                    }
                },
                default(heartbeat) => {
                    if !self.connected() {
                        return Exit::Disconnected;
                    }
                }
            }
        }
    }

    fn handle_command<F: Fn()>(&mut self, command: Command, wake: &F) {
        match command {
            Command::Rules(rules) => {
                let unblocked: Vec<String> = self
                    .rules
                    .blocked
                    .difference(&rules.blocked)
                    .cloned()
                    .collect();
                let route_changed = self.rules.routes != rules.routes;
                self.rules = rules;
                if route_changed {
                    self.routed.clear();
                }
                // A program taken off the block list may speak again.
                for key in unblocked {
                    self.set_app_muted(&key, false);
                    // It may not be running any more.
                    self.release(|entry| entry.program == key);
                }
                self.apply_rules_to_all();
                if !self.have_rules {
                    self.have_rules = true;
                    self.recover();
                }
                self.publish(wake);
            }
            Command::SetAppMuted { key, muted } => {
                self.set_app_muted(&key, muted);
                self.publish(wake);
            }
            Command::MoveApp { key, source } => {
                let target = source.unwrap_or_else(|| self.default_source.clone());
                self.move_app(&key, &target);
                self.publish(wake);
            }
            Command::SetMicMuted(muted) => {
                self.mic_muted_by_us = muted;
                let names: Vec<String> = self
                    .sources
                    .values()
                    .filter(|source| !source.monitor && source.muted != muted)
                    .map(|source| source.name.clone())
                    .collect();
                self.mainloop.lock();
                let mut introspect = self.context.introspect();
                for name in &names {
                    let _ = introspect.set_source_mute_by_name(name, muted, None);
                }
                self.mainloop.unlock();
                for source in self.sources.values_mut().filter(|s| !s.monitor) {
                    source.muted = muted;
                }
                self.publish(wake);
            }
            Command::SetSourceVolume { name, percent } => {
                self.set_source_volume(&name, percent);
                self.publish(wake);
            }
            Command::SetDefaultSource(name) => {
                // Streams that follow the default move with it; the server
                // answers with change notices.
                self.mainloop.lock();
                let _ = self.context.set_default_source(&name, |_| {});
                self.mainloop.unlock();
            }
            Command::Meter(on) => self.set_meter(on),
            Command::Refresh => {
                self.reload();
                self.apply_rules_to_all();
                self.publish(wake);
            }
            Command::Shutdown => {}
        }
    }

    fn handle_notice(&mut self, notice: Notice) {
        use SubscribeOperation as Op;

        match (notice.facility, notice.operation) {
            (Facility::SourceOutput, Op::New | Op::Changed) => {
                // A stream may be linked to its input only after it appears,
                // so both cases decide afresh whether it is a recorder.
                let Some(raw) = self.stream(notice.index) else {
                    return;
                };
                match self.capture(raw) {
                    Some(stream) => {
                        self.streams.insert(stream.index, stream);
                        self.enforce(notice.index);
                    }
                    None => {
                        self.streams.remove(&notice.index);
                    }
                }
            }
            (Facility::SourceOutput, Op::Removed) => {
                self.streams.remove(&notice.index);
                self.routed.remove(&notice.index);
            }
            (Facility::Source, Op::Removed) => {
                self.sources.remove(&notice.index);
            }
            (Facility::Source, _) => {
                let Some(source) = self.source(notice.index) else {
                    return;
                };
                let new = notice.operation == Op::New;
                let name = source.name.clone();
                let monitor = source.monitor;
                let muted = source.muted;
                self.sources.insert(source.index, source);
                if new && !monitor && self.mic_muted_by_us && !muted {
                    // An input plugged in while the microphone is muted.
                    self.mainloop.lock();
                    let _ = self
                        .context
                        .introspect()
                        .set_source_mute_by_name(&name, true, None);
                    self.mainloop.unlock();
                }
                if new {
                    // A route may name an input that only just appeared.
                    self.apply_rules_to_all();
                } else {
                    self.hold_level(&name);
                }
            }
            (Facility::Server, _) => {
                let default = self.default_source_name();
                if default != self.default_source {
                    self.default_source = default;
                    if self.meter_wanted {
                        self.set_meter(true);
                    }
                }
            }
            _ => {}
        }
    }

    // --- Rules -------------------------------------------------------------

    /// Apply blocking and routing to one stream. Returns whether it is blocked.
    fn enforce(&mut self, index: u32) -> bool {
        let Some(stream) = self.streams.get(&index).cloned() else {
            return false;
        };
        let blocked = self.rules.blocked.contains(&stream.key);
        if blocked {
            // Also when it arrives muted: that is the stored state of an
            // earlier block.
            self.note_mute(&stream);
        }
        if blocked && !stream.muted {
            self.mainloop.lock();
            let _ = self
                .context
                .introspect()
                .set_source_output_mute(index, true, None);
            self.mainloop.unlock();
            if let Some(stream) = self.streams.get_mut(&index) {
                stream.muted = true;
            }
        }
        if let Some(target) = self.rules.routes.get(&stream.key).cloned()
            && !self.routed.contains(&index)
            && let Some(source) = self.source_by_name(&target)
        {
            let target_index = source.index;
            self.routed.insert(index);
            if stream.source != target_index {
                self.mainloop.lock();
                let _ = self
                    .context
                    .introspect()
                    .move_source_output_by_name(index, &target, None);
                self.mainloop.unlock();
                if let Some(stream) = self.streams.get_mut(&index) {
                    stream.source = target_index;
                }
            }
        }
        blocked
    }

    fn apply_rules_to_all(&mut self) {
        let indexes: Vec<u32> = self.streams.keys().copied().collect();
        for index in indexes {
            self.enforce(index);
        }
        let names: Vec<String> = self
            .sources
            .values()
            .map(|source| source.name.clone())
            .collect();
        for name in names {
            self.hold_level(&name);
        }
    }

    /// Put a held input level back if something changed it.
    fn hold_level(&mut self, name: &str) {
        let Some((held, percent)) = self.rules.level.clone() else {
            return;
        };
        let target = if held == name {
            percent
        } else if self.rules.filter_source.as_deref() == Some(name) {
            100
        } else {
            return;
        };
        if self
            .source_by_name(name)
            .is_some_and(|source| source.volume != target)
        {
            self.set_source_volume(name, target);
        }
    }

    fn set_source_volume(&mut self, name: &str, percent: u16) {
        let Some(source) = self.sources.values_mut().find(|s| s.name == name) else {
            return;
        };
        source.volume = percent.min(MAX_PERCENT);
        let volumes = to_volumes(percent, source.channels);
        self.mainloop.lock();
        let _ = self
            .context
            .introspect()
            .set_source_volume_by_name(name, &volumes, None);
        self.mainloop.unlock();
    }

    fn set_app_muted(&mut self, key: &str, muted: bool) {
        // A blocked program stays muted whatever the button says.
        let muted = muted || self.rules.blocked.contains(key);
        let streams: Vec<Capture> = self
            .streams
            .values()
            .filter(|stream| stream.key == key)
            .cloned()
            .collect();
        for stream in &streams {
            if muted {
                self.note_mute(stream);
            } else if let Some((property, value)) = &stream.restore {
                self.ledger.remove_key(property, value);
            }
        }
        let targets: Vec<u32> = self
            .streams
            .values_mut()
            .filter(|stream| stream.key == key && stream.muted != muted)
            .map(|stream| {
                stream.muted = muted;
                stream.index
            })
            .collect();
        if targets.is_empty() {
            return;
        }
        self.mainloop.lock();
        let mut introspect = self.context.introspect();
        for index in targets {
            let _ = introspect.set_source_output_mute(index, muted, None);
        }
        self.mainloop.unlock();
    }

    // --- Giving mutes back ---------------------------------------------------

    /// Note a mute before it is set, so it survives a crash.
    fn note_mute(&mut self, stream: &Capture) {
        if let Some((property, value)) = &stream.restore {
            self.ledger.add(Entry {
                program: stream.key.clone(),
                property: (*property).to_string(),
                value: value.clone(),
                channels: stream.channels,
            });
        }
    }

    /// Undo the mutes a previous run left behind for programs that are not
    /// blocked (any more).
    fn recover(&mut self) {
        if !self.have_rules || self.recovered {
            return;
        }
        self.recovered = true;
        let blocked = self.rules.blocked.clone();
        self.release(|entry| !blocked.contains(&entry.program));
    }

    /// Before Tacet goes away: nothing it muted may stay muted.
    fn release_all(&mut self) {
        if !self.connected() {
            // The notes stay; the next start takes care of them.
            return;
        }
        self.release(|_| true);
    }

    fn release(&mut self, wanted: impl Fn(&Entry) -> bool) {
        let entries: Vec<Entry> = self.ledger.entries().into_iter().filter(wanted).collect();
        if entries.is_empty() {
            return;
        }
        let live = self.all_streams();
        for entry in entries {
            // An earlier entry with the same key has already done it.
            if !self.ledger.entries().contains(&entry) {
                continue;
            }
            let indexes: Vec<u32> = live
                .iter()
                .filter(|stream| {
                    stream.restore.as_ref().is_some_and(|(property, value)| {
                        *property == entry.property && *value == entry.value
                    })
                })
                .map(|stream| stream.index)
                .collect();
            let done = if !indexes.is_empty() {
                indexes.iter().all(|&index| {
                    if let Some(stream) = self.streams.get_mut(&index) {
                        stream.muted = false;
                    }
                    self.unmute_and_confirm(index)
                })
            } else {
                entry.reproducible() && self.unmute_stored(&entry)
            };
            if done {
                self.ledger.remove_key(&entry.property, &entry.value);
            }
        }
    }

    /// Mute state of a recording stream, including Tacet's own.
    fn stream_muted(&mut self, index: u32) -> Option<bool> {
        self.collect(|context, tx| {
            context
                .introspect()
                .get_source_output_info(index, move |result| match result {
                    ListResult::Item(info) => {
                        let _ = tx.send(Some(info.mute));
                    }
                    _ => {
                        let _ = tx.send(None);
                    }
                });
        })
        .pop()
    }

    fn wait_for_mute(&mut self, index: u32, muted: bool, patience: Duration) -> bool {
        let deadline = Instant::now() + patience;
        loop {
            if self.stream_muted(index) == Some(muted) {
                return true;
            }
            if Instant::now() > deadline {
                return false;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    fn unmute_and_confirm(&mut self, index: u32) -> bool {
        self.mainloop.lock();
        let _ = self
            .context
            .introspect()
            .set_source_output_mute(index, false, None);
        self.mainloop.unlock();
        self.wait_for_mute(index, false, Duration::from_secs(1))
    }

    /// The program is not running, so its stored state is out of reach. Open
    /// a paused stream under the same key: WirePlumber applies the stored mute
    /// to it, and unmuting it stores the new state. Nothing is recorded.
    fn unmute_stored(&mut self, entry: &Entry) -> bool {
        let Some(mut properties) = Proplist::new() else {
            return false;
        };
        if properties.set_str(&entry.property, &entry.value).is_err() {
            return false;
        }
        // A separate connection, so Tacet's own application id and name do
        // not become the key.
        let Some(mut mainloop) = Mainloop::new() else {
            return false;
        };
        let name = if entry.property == "application.name" {
            entry.value.as_str()
        } else {
            "Tacet"
        };
        let Some(mut context) = Context::new_with_proplist(&mainloop, name, &properties) else {
            return false;
        };
        if context
            .connect(None, ContextFlags::NOAUTOSPAWN, None)
            .is_err()
            || mainloop.start().is_err()
        {
            return false;
        }
        let ready = wait_until(|| {
            mainloop.lock();
            let state = context.get_state();
            mainloop.unlock();
            state == State::Ready
        });

        let mut done = false;
        if ready {
            let spec = Spec {
                format: Format::F32le,
                channels: entry.channels.max(1),
                rate: 48_000,
            };
            mainloop.lock();
            let stream = Stream::new(&mut context, "Restore", &spec, None);
            let mut stream = stream.and_then(|mut stream| {
                stream
                    .connect_record(None, None, StreamFlags::START_CORKED)
                    .ok()
                    .map(|()| stream)
            });
            mainloop.unlock();
            if let Some(stream) = stream.as_mut() {
                let ready = wait_until(|| {
                    mainloop.lock();
                    let state = stream.get_state();
                    mainloop.unlock();
                    state == pulse::stream::State::Ready
                });
                mainloop.lock();
                let index = ready.then(|| stream.get_index()).flatten();
                mainloop.unlock();
                if let Some(index) = index {
                    // Give WirePlumber time to apply what it stored.
                    self.wait_for_mute(index, true, Duration::from_millis(500));
                    done = self.unmute_and_confirm(index);
                    // And time to store the new state.
                    std::thread::sleep(Duration::from_millis(100));
                }
                mainloop.lock();
                let _ = stream.disconnect();
                mainloop.unlock();
            }
        }
        mainloop.lock();
        context.disconnect();
        mainloop.unlock();
        mainloop.stop();
        done
    }

    fn move_app(&mut self, key: &str, target: &str) {
        let Some(target_index) = self.source_by_name(target).map(|source| source.index) else {
            return;
        };
        let targets: Vec<u32> = self
            .streams
            .values_mut()
            .filter(|stream| stream.key == key && stream.source != target_index)
            .map(|stream| {
                stream.source = target_index;
                stream.index
            })
            .collect();
        self.mainloop.lock();
        let mut introspect = self.context.introspect();
        for index in targets {
            let _ = introspect.move_source_output_by_name(index, target, None);
        }
        self.mainloop.unlock();
    }

    // --- Meter -------------------------------------------------------------

    fn set_meter(&mut self, on: bool) {
        self.meter_wanted = on;
        if !on {
            self.stop_meter();
            return;
        }
        if self
            .meter
            .as_ref()
            .is_some_and(|meter| meter.source == self.default_source)
        {
            return;
        }
        self.stop_meter();
        if self.default_source.is_empty() {
            return;
        }

        let spec = Spec {
            format: Format::F32le,
            channels: 1,
            rate: 30,
        };
        self.mainloop.lock();
        let Some(stream) = Stream::new(&mut self.context, "Level meter", &spec, None) else {
            self.mainloop.unlock();
            return;
        };
        let stream = Rc::new(RefCell::new(stream));
        let attr = BufferAttr {
            maxlength: u32::MAX,
            tlength: u32::MAX,
            prebuf: u32::MAX,
            minreq: u32::MAX,
            fragsize: 4,
        };
        let tx = self.peak_tx.clone();
        let reader = Rc::clone(&stream);
        stream
            .borrow_mut()
            .set_read_callback(Some(Box::new(move |_| {
                // Runs on the mainloop thread with the lock held.
                let Ok(mut stream) = reader.try_borrow_mut() else {
                    return;
                };
                let mut peak = None;
                match stream.peek() {
                    Ok(PeekResult::Data(data)) => {
                        peak = data
                            .as_chunks::<4>()
                            .0
                            .iter()
                            .map(|bytes| f32::from_le_bytes(*bytes).abs())
                            .reduce(f32::max);
                        let _ = stream.discard();
                    }
                    Ok(PeekResult::Hole(_)) => {
                        let _ = stream.discard();
                    }
                    _ => {}
                }
                if let Some(peak) = peak {
                    let _ = tx.send(peak);
                }
            })));
        let connected = stream.borrow_mut().connect_record(
            Some(&self.default_source),
            Some(&attr),
            StreamFlags::PEAK_DETECT | StreamFlags::ADJUST_LATENCY | StreamFlags::DONT_MOVE,
        );
        self.mainloop.unlock();
        if connected.is_ok() {
            self.meter = Some(Meter {
                stream,
                source: self.default_source.clone(),
            });
        }
    }

    fn stop_meter(&mut self) {
        if let Some(meter) = self.meter.take() {
            self.mainloop.lock();
            {
                let mut stream = meter.stream.borrow_mut();
                stream.set_read_callback(None);
                let _ = stream.disconnect();
            }
            self.mainloop.unlock();
        }
    }

    // --- Publishing --------------------------------------------------------

    fn publish<F: Fn()>(&self, wake: &F) {
        let mut sources: Vec<SourceInfo> = self
            .sources
            .values()
            .filter(|source| !source.monitor)
            .map(|source| SourceInfo {
                name: source.name.clone(),
                description: source.description.clone(),
                muted: source.muted,
                volume: source.volume,
                virtual_source: source.virtual_source,
            })
            .collect();
        sources.sort_by(|a, b| a.description.cmp(&b.description));

        let mut programs: BTreeMap<&str, Vec<&Capture>> = BTreeMap::new();
        for stream in self.streams.values() {
            programs
                .entry(stream.key.as_str())
                .or_default()
                .push(stream);
        }
        let mut recorders: Vec<Recorder> = programs
            .into_values()
            .map(|mut streams| {
                streams.sort_by_key(|stream| (stream.pid, stream.index));
                let first = streams[0];
                Recorder {
                    key: first.key.clone(),
                    label: first.label.clone(),
                    icon: first.icon.clone(),
                    detail: first.detail.clone(),
                    active: streams.iter().any(|stream| !stream.corked),
                    pid: first.pid,
                    source: self
                        .sources
                        .get(&first.source)
                        .map(|source| source.name.clone())
                        .unwrap_or_default(),
                    muted: streams.iter().all(|stream| stream.muted),
                    streams: streams.len(),
                }
            })
            .collect();
        recorders.sort_by_key(|recorder| recorder.label.to_lowercase());

        let _ = self.events.send(Event::Snapshot(Snapshot {
            sources,
            default_source: self.default_source.clone(),
            recorders,
        }));
        wake();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn volumes_round_trip_above_one_hundred() {
        for percent in [0u16, 1, 50, 100, 150, 250, 400] {
            assert_eq!(to_percent(&to_volumes(percent, 1)), percent);
        }
        assert_eq!(to_percent(&to_volumes(900, 2)), MAX_PERCENT);
    }

    #[test]
    fn internal_streams_are_recognised() {
        let mut props = Proplist::new().unwrap();
        props
            .set_str("application.process.binary", "pipewire")
            .unwrap();
        assert!(is_internal(&props, 1));

        let mut props = Proplist::new().unwrap();
        props
            .set_str("application.process.binary", "vesktop")
            .unwrap();
        assert!(!is_internal(&props, 1));
        assert!(is_internal(&props, std::process::id()));
    }
}
