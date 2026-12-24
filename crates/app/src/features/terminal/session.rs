//! A program that runs in a terminal, and what it has written.

use std::{
    any::Any,
    collections::HashMap,
    io,
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
};

use alacritty_terminal::{
    event::{Event, EventListener, WindowSize},
    event_loop::{EventLoop, EventLoopSender, Msg},
    grid::{Dimensions, Scroll},
    index::{Column, Point, Side},
    selection::{Selection, SelectionType},
    sync::FairMutex,
    term::{Config, Osc52, Term, TermMode, cell::Flags},
    tty::{self, Options, Shell},
    vte::ansi::Rgb,
};
use async_channel::{Receiver, Sender};
use gpui_kit::{Context, SharedString, Task};

use super::{colors, keys, links};

/// Lines that can be scrolled back to.
const HISTORY: usize = 10_000;

/// What to start.
pub struct Start {
    /// The program and its arguments. `None` for the user's shell.
    pub program: Option<(PathBuf, Vec<String>)>,
    pub environment: HashMap<String, String>,
    /// Variables it must not see.
    pub without: Vec<String>,
    /// Lives as long as the program.
    pub keep: Option<Box<dyn Any + Send + Sync>>,
}

/// How large the screen is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Extent {
    pub columns: usize,
    pub lines: usize,
    pub cell_width: u16,
    pub cell_height: u16,
}

impl Dimensions for Extent {
    fn total_lines(&self) -> usize {
        self.lines
    }

    fn screen_lines(&self) -> usize {
        self.lines
    }

    fn columns(&self) -> usize {
        self.columns
    }
}

impl From<Extent> for WindowSize {
    fn from(extent: Extent) -> Self {
        Self {
            num_lines: u16::try_from(extent.lines).unwrap_or(u16::MAX),
            num_cols: u16::try_from(extent.columns).unwrap_or(u16::MAX),
            cell_width: extent.cell_width,
            cell_height: extent.cell_height,
        }
    }
}

/// Passes on what the thread that reads from the program has to say.
#[derive(Clone)]
pub struct Listener {
    events: Sender<Event>,
    /// There is news already that nobody has looked at. Programs can write
    /// faster than anyone can draw.
    is_waiting: Arc<AtomicBool>,
}

impl EventListener for Listener {
    fn send_event(&self, event: Event) {
        if matches!(event, Event::Wakeup) && self.is_waiting.swap(true, Ordering::AcqRel) {
            return;
        }
        let _ = self.events.try_send(event);
    }
}

pub type Screen = Arc<FairMutex<Term<Listener>>>;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum State {
    Starting,
    Running,
    /// With the code, if it wasn't stopped by a signal.
    Ended(Option<i32>),
    Failed(SharedString),
}

pub struct Session {
    pub screen: Screen,
    pub state: State,
    /// What the program calls itself.
    pub title: Option<SharedString>,
    extent: Extent,
    /// Default colors, for programs that ask.
    palette: [Rgb; 3],
    program: Option<EventLoopSender>,
    keep: Option<Box<dyn Any + Send + Sync>>,
    /// Text that an input method is still working on.
    pub composing: String,
    work: Task<()>,
}

impl Session {
    /// Starts the program, once `start` has everything it needs.
    pub fn new(
        start: impl Future<Output = Result<Start, SharedString>> + 'static,
        cx: &mut Context<Self>,
    ) -> Self {
        let extent = Extent {
            columns: 80,
            lines: 24,
            cell_width: 8,
            cell_height: 16,
        };
        let (events, news) = async_channel::unbounded();
        let is_waiting = Arc::new(AtomicBool::new(false));
        let listener = Listener {
            events,
            is_waiting: is_waiting.clone(),
        };
        let config = Config {
            scrolling_history: HISTORY,
            // What a server sends must not get into the clipboard by itself.
            osc52: Osc52::Disabled,
            ..Config::default()
        };
        let screen = Term::new(config, &extent, listener.clone());
        let screen = Arc::new(FairMutex::new(screen));
        let work = cx.spawn({
            let screen = screen.clone();
            async move |this, cx| {
                let started = match start.await {
                    Ok(mut start) => {
                        let keep = start.keep.take();
                        let Ok(extent) = this.read_with(cx, |this, _| this.extent) else {
                            return;
                        };
                        let open = cx.background_executor().spawn(async move {
                            open(start, extent, screen, listener).map_err(|error| {
                                format!("The program can't be started: {error}.").into()
                            })
                        });
                        open.await.map(|program| (program, keep))
                    }
                    Err(error) => Err(error),
                };
                let is_running = this.update(cx, |this, cx| this.on_start(started, cx));
                if matches!(is_running, Ok(true)) {
                    Self::listen(this, news, is_waiting, cx).await;
                }
            }
        });
        Self {
            screen,
            state: State::Starting,
            title: None,
            extent,
            palette: [Rgb::default(); 3],
            program: None,
            keep: None,
            composing: String::new(),
            work,
        }
    }

    fn on_start(
        &mut self,
        started: Result<(EventLoopSender, Option<Box<dyn Any + Send + Sync>>), SharedString>,
        cx: &mut Context<Self>,
    ) -> bool {
        let is_running = started.is_ok();
        match started {
            Ok((program, keep)) => {
                // The window may have changed in the meantime.
                let _ = program.send(Msg::Resize(self.extent.into()));
                self.program = Some(program);
                self.keep = keep;
                self.state = State::Running;
            }
            Err(error) => self.state = State::Failed(error),
        }
        cx.notify();
        is_running
    }

    async fn listen(
        this: gpui_kit::WeakEntity<Self>,
        news: Receiver<Event>,
        is_waiting: Arc<AtomicBool>,
        cx: &mut gpui_kit::AsyncApp,
    ) {
        while let Ok(event) = news.recv().await {
            if matches!(event, Event::Wakeup) {
                is_waiting.store(false, Ordering::Release);
            }
            if this
                .update(cx, |this, cx| this.on_event(event, cx))
                .is_err()
            {
                return;
            }
        }
    }

    fn on_event(&mut self, event: Event, cx: &mut Context<Self>) {
        match event {
            Event::Title(title) => {
                let title: String = title.chars().filter(|c| !c.is_control()).collect();
                self.title = Some(title.into()).filter(|title: &SharedString| !title.is_empty());
            }
            Event::ResetTitle => self.title = None,
            Event::PtyWrite(text) => return self.send(text.into_bytes()),
            Event::ColorRequest(index, answer) => {
                let known = self.screen.lock().colors()[index];
                let color = known.unwrap_or_else(|| match index {
                    256 | 267 => self.palette[0],
                    257 => self.palette[1],
                    258 => self.palette[2],
                    index => colors::indexed(u8::try_from(index).unwrap_or(0)),
                });
                return self.send(answer(color).into_bytes());
            }
            Event::TextAreaSizeRequest(answer) => {
                return self.send(answer(self.extent.into()).into_bytes());
            }
            Event::ChildExit(status) => {
                self.state = State::Ended(status.code());
                self.program = None;
                // Nothing needs the way to the server any longer.
                self.keep = None;
            }
            Event::Wakeup | Event::CursorBlinkingChange => {}
            Event::Bell
            | Event::Exit
            | Event::MouseCursorDirty
            | Event::ClipboardStore(..)
            | Event::ClipboardLoad(..) => return,
        }
        cx.notify();
    }

    pub fn is_running(&self) -> bool {
        self.program.is_some()
    }

    fn send(&self, bytes: Vec<u8>) {
        if let Some(program) = &self.program {
            let _ = program.send(Msg::Input(bytes.into()));
        }
    }

    pub fn mode(&self) -> TermMode {
        *self.screen.lock().mode()
    }

    /// Sends what the user typed, and goes back to where it appears.
    pub fn type_bytes(&mut self, bytes: Vec<u8>, cx: &mut Context<Self>) {
        {
            let mut screen = self.screen.lock();
            screen.selection = None;
            screen.scroll_display(Scroll::Bottom);
        }
        self.send(bytes);
        cx.notify();
    }

    /// Sends something that isn't typing, such as what the mouse did.
    pub fn report(&self, bytes: Vec<u8>) {
        self.send(bytes);
    }

    pub fn paste(&mut self, text: &str, cx: &mut Context<Self>) {
        let bytes = keys::paste(text, self.mode());
        self.type_bytes(bytes, cx);
    }

    pub fn set_extent(&mut self, extent: Extent) {
        if extent == self.extent {
            return;
        }
        self.extent = extent;
        self.screen.lock().resize(extent);
        if let Some(program) = &self.program {
            let _ = program.send(Msg::Resize(extent.into()));
        }
    }

    pub fn set_palette(&mut self, palette: [Rgb; 3]) {
        self.palette = palette;
    }

    pub fn set_focused(&mut self, is_focused: bool, cx: &mut Context<Self>) {
        let mode = {
            let mut screen = self.screen.lock();
            screen.is_focused = is_focused;
            *screen.mode()
        };
        if mode.contains(TermMode::FOCUS_IN_OUT) {
            let report = if is_focused { "\x1b[I" } else { "\x1b[O" };
            self.send(report.into());
        }
        cx.notify();
    }

    pub fn scroll(&mut self, scroll: Scroll, cx: &mut Context<Self>) {
        self.screen.lock().scroll_display(scroll);
        cx.notify();
    }

    pub fn select(&mut self, how: SelectionType, at: Point, side: Side, cx: &mut Context<Self>) {
        self.screen.lock().selection = Some(Selection::new(how, at, side));
        cx.notify();
    }

    pub fn extend_selection(&mut self, to: Point, side: Side, cx: &mut Context<Self>) {
        if let Some(selection) = &mut self.screen.lock().selection {
            selection.update(to, side);
        }
        cx.notify();
    }

    pub fn select_all(&mut self, cx: &mut Context<Self>) {
        let mut screen = self.screen.lock();
        let start = Point::new(screen.topmost_line(), Column(0));
        let end = Point::new(screen.bottommost_line(), screen.last_column());
        let mut selection = Selection::new(SelectionType::Simple, start, Side::Left);
        selection.update(end, Side::Right);
        screen.selection = Some(selection);
        drop(screen);
        cx.notify();
    }

    pub fn selected_text(&self) -> Option<String> {
        let text = self.screen.lock().selection_to_string()?;
        Some(text).filter(|text| !text.is_empty())
    }

    pub fn clear(&mut self, cx: &mut Context<Self>) {
        self.screen.lock().grid_mut().clear_history();
        // The program draws its prompt again.
        self.type_bytes(b"\x0c".to_vec(), cx);
    }

    /// The address at this place, and where it stands.
    pub fn link_at(&self, at: Point) -> Option<(String, Point, Point)> {
        let screen = self.screen.lock();
        if let Some(link) = screen.grid()[at].hyperlink() {
            let is_same = |point: &Point| screen.grid()[*point].hyperlink().as_ref() == Some(&link);
            let columns = |column: usize| Point::new(at.line, Column(column));
            let start = (0..=at.column.0)
                .rev()
                .map(columns)
                .take_while(is_same)
                .last()?;
            let end = (at.column.0..screen.columns())
                .map(columns)
                .take_while(is_same)
                .last()?;
            let uri = link.uri().to_owned();
            return links::is_safe(&uri).then_some((uri, start, end));
        }
        // Long addresses go on in the next line.
        const LONGEST: usize = 8192;
        let start = screen.line_search_left(at);
        let end = screen.line_search_right(at);
        let mut chars = Vec::new();
        let mut points = Vec::new();
        for cell in screen.grid().iter_from(Point::new(start.line, Column(0))) {
            if cell.point > end || chars.len() > LONGEST {
                break;
            }
            if !cell
                .flags
                .intersects(Flags::WIDE_CHAR_SPACER | Flags::LEADING_WIDE_CHAR_SPACER)
            {
                chars.push(cell.c);
                points.push(cell.point);
            }
        }
        // `iter_from` starts behind the point it is given.
        if start.column.0 == 0 {
            chars.insert(0, screen.grid()[start].c);
            points.insert(0, start);
        }
        let ix = points.iter().position(|point| *point == at)?;
        let found = links::find(&chars, ix)?;
        let uri = chars[found.clone()].iter().collect();
        Some((uri, points[found.start], points[found.end - 1]))
    }

    /// What is on the screen right now, line by line.
    #[cfg(test)]
    pub fn text(&self) -> String {
        let screen = self.screen.lock();
        let start = Point::new(alacritty_terminal::index::Line(0), Column(0));
        let end = Point::new(screen.bottommost_line(), screen.last_column());
        screen.bounds_to_string(start, end)
    }

    pub fn stop(&mut self) {
        if let Some(program) = self.program.take() {
            // The thread hangs up on the program and waits for its end.
            let _ = program.send(Msg::Shutdown);
        }
        self.keep = None;
        self.work = Task::ready(());
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        self.stop();
    }
}

fn open(
    start: Start,
    extent: Extent,
    screen: Screen,
    listener: Listener,
) -> io::Result<EventLoopSender> {
    let mut environment = start.environment;
    environment.insert("TERM".into(), "xterm-256color".into());
    environment.insert("COLORTERM".into(), "truecolor".into());
    environment.insert("TERM_PROGRAM".into(), "Otterbase".into());
    // What we set ourselves stays.
    let mut without = start.without;
    without.retain(|name| !environment.contains_key(name));
    let shell = start
        .program
        .map(|(program, arguments)| shell(&program.display().to_string(), arguments, &without));
    let options = Options {
        shell,
        working_directory: std::env::home_dir(),
        // Otherwise the last words of a program can be lost.
        drain_on_exit: true,
        env: environment,
        #[cfg(windows)]
        escape_args: true,
    };
    let terminal = start_without(&without, || tty::new(&options, extent.into(), 0))?;
    let work = EventLoop::new(screen, listener, terminal, options.drain_on_exit, false)?;
    let program = work.channel();
    drop(work.spawn());
    Ok(program)
}

/// The library can only add variables, so another program takes these away.
#[cfg(unix)]
fn shell(program: &str, arguments: Vec<String>, without: &[String]) -> Shell {
    if without.is_empty() {
        return Shell::new(program.into(), arguments);
    }
    let without = without.iter().flat_map(|name| ["-u", name]);
    let mut all: Vec<_> = without.map(ToOwned::to_owned).collect();
    all.push(program.into());
    all.extend(arguments);
    Shell::new("/usr/bin/env".into(), all)
}

#[cfg(unix)]
fn start_without<T>(_: &[String], start: impl FnOnce() -> T) -> T {
    start()
}

/// The library quotes the arguments, but not the program.
#[cfg(windows)]
fn shell(program: &str, arguments: Vec<String>, _: &[String]) -> Shell {
    Shell::new(format!("\"{program}\""), arguments)
}

/// The library can only add variables, and there is no program here that takes
/// them away. So they are gone for the moment in which the program starts.
#[cfg(windows)]
fn start_without<T>(without: &[String], start: impl FnOnce() -> T) -> T {
    use std::sync::{Mutex, PoisonError};

    static ONE: Mutex<()> = Mutex::new(());
    let _one = ONE.lock().unwrap_or_else(PoisonError::into_inner);
    let kept: Vec<_> = without
        .iter()
        .filter_map(|name| Some((name, std::env::var_os(name)?)))
        .collect();
    for (name, _) in &kept {
        // SAFETY: on Windows, this is fine at any time.
        unsafe { std::env::remove_var(name) };
    }
    let result = start();
    for (name, value) in kept {
        // SAFETY: as above.
        unsafe { std::env::set_var(name, value) };
    }
    result
}
