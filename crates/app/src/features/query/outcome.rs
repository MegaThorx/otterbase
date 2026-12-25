use std::{ops::Range, rc::Rc, time::SystemTime};

use gpui_kit::{
    assets::IconName,
    component::{
        ActiveTheme as _, Icon, Sizable as _,
        button::ButtonVariants as _,
        h_flex,
        menu::{ContextMenuExt as _, PopupMenuItem},
        tooltip::Tooltip,
        v_flex,
    },
    prelude::*,
    *,
};
use otterbase_core::{
    Connection, Notice, Origin, Query, QueryError, QueryEvent, Request, Session, StatementSummary,
    sql::params::Filled,
};

use crate::{
    state::work::{self, Work},
    ui::{
        self, ActiveLook as _, Results, Scene,
        grid::{self, GridEvent, GridView, TabSession},
        size,
    },
};

/// Older ones are dropped. A loop in a script can raise any number of them.
const MAX_MESSAGES: usize = 5_000;
/// Events handled before the window gets to draw again.
const EVENTS_AT_ONCE: usize = 64;

/// The lower half of an editor: one tab for each result, and one for messages.
///
/// The server sends rows only as they are wanted, and until a result is
/// complete it holds up the session. So a run cuts off all results but its
/// last after their first page, and the last one when the session is needed
/// for something else. Rows that arrived stay. The statement still takes
/// effect, see [`Query::finish`].
pub struct Outcome {
    sets: Vec<ResultSet>,
    shown: Shown,
    messages: Vec<Message>,
    /// Messages that were dropped.
    dropped: usize,
    list: ListState,
    /// The newest comes last. Those before it only wait for their end.
    runs: Vec<Run>,
    /// What the results are saved with.
    session: Option<Rc<TabSession>>,
    next_id: u64,
    /// Shown while there are neither results nor messages.
    hint: SharedString,
    tabs: ScrollHandle,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Shown {
    /// Waiting for the first result, or nothing ran yet.
    Nothing,
    Messages,
    Set(u64),
}

struct ResultSet {
    id: u64,
    view: Entity<Results>,
    /// The table it comes from, or the start of the statement.
    title: SharedString,
    /// The name the user gave it.
    name: Option<SharedString>,
    detail: SharedString,
    sql: SharedString,
    pinned: bool,
}

impl ResultSet {
    /// Whether it outlives the next run.
    fn stays(&self, cx: &App) -> bool {
        self.pinned || self.is_unsaved(cx)
    }

    fn is_unsaved(&self, cx: &App) -> bool {
        self.grid(cx).read(cx).is_unsaved(cx)
    }

    fn grid<'a>(&self, cx: &'a App) -> &'a Entity<GridView> {
        &self.view.read(cx).grid
    }
}

struct Message {
    time: SystemTime,
    kind: MessageKind,
    text: SharedString,
    /// What it is about, such as the statement.
    detail: SharedString,
    /// Where it leads to in the editor.
    place: Option<Place>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum MessageKind {
    Done,
    Notice,
    Warning,
    Error,
}

/// A position in the editor, with the text of that time to find out whether
/// it still means the same.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Place {
    pub offset: usize,
    pub sql: SharedString,
    /// Where `sql` started.
    pub base: usize,
}

/// Everything that is known before a run starts.
pub struct Prepared {
    /// What is sent.
    pub filled: Filled,
    /// The text in the editor it was made from, and where it started there.
    /// `None` if it comes from somewhere else, such as the history.
    pub source: Option<(SharedString, usize)>,
    pub statements: Vec<PreparedStatement>,
    /// It may change where names are looked for.
    pub sets_path: bool,
}

pub struct PreparedStatement {
    /// In what is sent.
    pub range: Range<usize>,
    pub title: SharedString,
    /// Values may be written differently after it.
    pub changes_text: bool,
}

struct Run {
    id: u64,
    session: Rc<TabSession>,
    query: Rc<Query>,
    prepared: Prepared,
    /// Statements that are over.
    done: usize,
    /// The result that gets the rows.
    open: Option<u64>,
    results: usize,
    paused: bool,
    /// There while the server works on it.
    work: Option<Work>,
    /// Another run has started since.
    released: bool,
    _reader: Task<()>,
}

pub enum OutcomeEvent {
    /// Something in a run changed: it started, paused, or a statement ended.
    Progress,
    /// The statement at this place failed.
    Failed(Option<Place>, SharedString),
    /// Another result is on show.
    Shown(Entity<Results>),
    /// A statement may have changed where names are looked for.
    PathChanged,
    /// The user wants to see this in the editor.
    Jump(Place),
}

impl EventEmitter<OutcomeEvent> for Outcome {}

impl Outcome {
    pub fn new(hint: &str) -> Self {
        Self {
            sets: Vec::new(),
            shown: Shown::Nothing,
            messages: Vec::new(),
            dropped: 0,
            list: ListState::new(0, ListAlignment::Top, px(400.)),
            runs: Vec::new(),
            session: None,
            next_id: 1,
            hint: hint.to_owned().into(),
            tabs: ScrollHandle::new(),
        }
    }

    fn id(&mut self) -> u64 {
        self.next_id += 1;
        self.next_id
    }

    fn current(&self) -> Option<&Run> {
        self.runs.last().filter(|run| !run.released)
    }

    /// Whether the last run isn't over. It may only wait for somebody to
    /// scroll down.
    pub fn is_running(&self) -> bool {
        self.current().is_some()
    }

    /// Whether the server is working on something.
    pub fn is_busy(&self) -> bool {
        self.runs.iter().any(|run| !run.paused)
    }

    /// Whether rows of any result have changes that aren't saved.
    pub fn is_unsaved(&self, cx: &App) -> bool {
        self.sets.iter().any(|set| set.is_unsaved(cx))
    }

    /// Whether changed rows are being saved, or values read again.
    pub fn is_saving(&self, cx: &App) -> bool {
        let mut sets = self.sets.iter();
        sets.any(|set| set.grid(cx).read(cx).is_working())
    }

    /// Lets go of rows that would only arrive if somebody scrolled down, so
    /// that the session is free. Every statement still takes effect.
    pub fn release(&mut self, cx: &mut Context<Self>) {
        for run in self.runs.iter_mut().filter(|run| run.paused) {
            run.query.finish();
            run.paused = false;
            run.released = true;
            let open = self.sets.iter().find(|set| Some(set.id) == run.open);
            if let Some(set) = open {
                set.view.update(cx, |view, cx| {
                    let table = view.table.clone();
                    table.update(cx, |table, _| table.delegate_mut().set_more(None));
                });
            }
        }
        cx.emit(OutcomeEvent::Progress);
        cx.notify();
    }

    /// Stops the server. A result that only waits for more rows is just cut
    /// off, which can't undo anything.
    pub fn cancel(&mut self, cx: &mut Context<Self>) {
        if self.current().is_some_and(|run| run.paused) {
            return self.release(cx);
        }
        for run in &self.runs {
            run.query.cancel();
        }
        cx.notify();
    }

    /// The session is gone. Its results stay.
    pub fn disconnect(&mut self, lost: bool, cx: &mut Context<Self>) {
        let was_busy = self.is_busy();
        self.release(cx);
        if was_busy && !lost {
            for run in std::mem::take(&mut self.runs) {
                if let Some(set) = self.sets.iter().find(|set| Some(set.id) == run.open) {
                    set.view.update(cx, |view, cx| {
                        view.stop(cx);
                        view.fail("The connection was closed.", cx);
                    });
                }
            }
            self.fail("The connection was closed.", cx);
        }
        if let Some(session) = &self.session {
            session.let_go();
        }
        for set in &self.sets {
            set.view.update(cx, |view, cx| view.disconnect(cx));
        }
    }

    /// The tab has a session, which writes values with these settings.
    pub fn connected(
        &mut self,
        connection: &Connection,
        session: Session,
        settings: Option<Vec<String>>,
    ) {
        // Results from before a reconnect can be saved with it.
        let known = self.session.take();
        let shared = known.filter(|shared| shared.is_for(connection));
        let shared = shared.unwrap_or_else(|| Rc::new(TabSession::new(connection)));
        shared.renew(session, settings);
        self.session = Some(shared);
    }

    /// For committing by hand: what starts a transaction. Changed rows of
    /// results then wait for the commit, too.
    pub fn set_begin(&self, begin: Option<String>) {
        if let Some(session) = &self.session {
            session.set_begin(begin);
        }
    }

    /// Frees the session for a run that begins. What this gives is closed once
    /// the results that stay know how their values were written, which the run
    /// may change.
    pub fn settle(&mut self, cx: &mut Context<Self>) -> Vec<async_channel::Receiver<()>> {
        self.release(cx);
        let stay = self.sets.iter().filter(|set| set.stays(cx));
        stay.filter_map(|set| set.grid(cx).read(cx).settling())
            .collect()
    }

    /// Clears the results for a run that begins, except those that are pinned
    /// or have changes that aren't saved.
    pub fn clear(&mut self, cx: &mut Context<Self>) {
        self.release(cx);
        let gone = self.sets.extract_if(.., |set| !set.stays(cx));
        let gone: Vec<_> = gone.map(|set| set.grid(cx).clone()).collect();
        grid::hand_over(&gone, None, cx);
        self.shown = Shown::Nothing;
        cx.notify();
    }

    pub fn start(
        &mut self,
        session: &Session,
        prepared: Prepared,
        page: usize,
        begin: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(shared) = self.session.clone() else {
            return self.fail("The connection was closed.", cx);
        };
        self.clear(cx);
        let id = self.id();
        shared.set_begin(begin.clone());
        let statements = &prepared.statements;
        if statements.iter().any(|statement| statement.changes_text) {
            // Until somebody asks again.
            shared.set_settings(None);
        }
        let query = Rc::new(session.run(Request {
            sql: prepared.filled.sql.clone(),
            origin: Origin::User,
            page,
            begin,
        }));
        let events = query.events();
        let reader = cx.spawn_in(window, async move |this, cx| {
            while let Ok(first) = events.recv().await {
                // Everything that has arrived is applied before the next frame.
                let more = std::iter::from_fn(|| events.try_recv().ok());
                let batch: Vec<_> = [first]
                    .into_iter()
                    .chain(more.take(EVENTS_AT_ONCE))
                    .collect();
                let applied = this.update_in(cx, |this, window, cx| {
                    for event in batch {
                        this.apply(id, event, window, cx);
                    }
                });
                if applied.is_err() {
                    return;
                }
            }
            let _ = this.update(cx, |this, cx| {
                // Normally it is gone by now.
                for run in this.runs.extract_if(.., |run| run.id == id) {
                    let open = this.sets.iter().find(|set| Some(set.id) == run.open);
                    if let Some(set) = open {
                        set.view.update(cx, |view, cx| view.disconnect(cx));
                    }
                }
                cx.emit(OutcomeEvent::Progress);
                cx.notify();
            });
        });
        self.runs.push(Run {
            id,
            session: shared,
            query,
            prepared,
            done: 0,
            open: None,
            results: 0,
            paused: false,
            work: Some(work::start(cx)),
            released: false,
            _reader: reader,
        });
        cx.emit(OutcomeEvent::Progress);
        cx.notify();
    }

    fn apply(&mut self, id: u64, event: QueryEvent, window: &mut Window, cx: &mut Context<Self>) {
        let Some(ix) = self.runs.iter().position(|run| run.id == id) else {
            return;
        };
        match event {
            QueryEvent::Columns(_) => {
                let set = self.new_set(ix, window, cx);
                self.pass_on(ix, event, cx);
                // Not if the user went somewhere else meanwhile.
                if self.shown == Shown::Nothing {
                    self.show(Shown::Set(set), cx);
                }
            }
            QueryEvent::Rows(_) => {
                let run = &mut self.runs[ix];
                run.paused = false;
                run.work.get_or_insert_with(|| work::start(cx));
                self.pass_on(ix, event, cx);
            }
            QueryEvent::Paused => {
                self.runs[ix].paused = true;
                self.runs[ix].work = None;
                self.pass_on(ix, event, cx);
                let open = self.runs[ix].open;
                if let Some(set) = self.sets.iter_mut().find(|set| Some(set.id) == open) {
                    let rows = set.view.read(cx).table.read(cx).delegate().rows();
                    set.detail = format!("{}+ rows", ui::grouped(rows)).into();
                }
                // Somebody may have started to save meanwhile.
                if self.runs[ix].released || self.is_saving(cx) {
                    self.release(cx);
                }
                cx.emit(OutcomeEvent::Progress);
            }
            QueryEvent::Notice(notice) => self.notice(&notice, cx),
            QueryEvent::StatementDone(done) => self.statement_done(ix, done, cx),
            QueryEvent::Failed(error) => self.run_failed(ix, &error, cx),
            QueryEvent::Finished { .. } => {
                let run = self.runs.remove(ix);
                // Nobody waits for more, so the session is free to ask.
                if run.prepared.sets_path {
                    cx.emit(OutcomeEvent::PathChanged);
                }
                if run.results == 0 && self.shown == Shown::Nothing {
                    self.show(Shown::Messages, cx);
                }
                cx.emit(OutcomeEvent::Progress);
            }
        }
        cx.notify();
    }

    /// Hands an event to the result that is being filled.
    fn pass_on(&self, ix: usize, event: QueryEvent, cx: &mut Context<Self>) {
        let open = self.runs[ix].open;
        if let Some(set) = self.sets.iter().find(|set| Some(set.id) == open) {
            set.view.update(cx, |view, cx| view.apply(event, cx));
        }
    }

    fn new_set(&mut self, ix: usize, window: &mut Window, cx: &mut Context<Self>) -> u64 {
        let id = self.id();
        let run = &mut self.runs[ix];
        run.open = Some(id);
        run.results += 1;
        let statement = run.prepared.statements.get(run.done);
        let sql = statement
            .and_then(|statement| run.prepared.filled.sql.get(statement.range.clone()))
            .unwrap_or_default();
        let shown = short(sql, 2_000).into();
        let title = statement.map_or("Result".into(), |statement| statement.title.clone());
        // The settings are only known at the end of the run.
        let statements = &run.prepared.statements;
        let is_last = run.done + 1 >= statements.len();
        let lock = (!is_last && statements.iter().any(|other| other.changes_text)).then_some(
            "Rows can't be changed because the script changes how the session writes values. \
             Run the query on its own.",
        );
        let query = run.query.clone();
        let view = cx.new(|cx| {
            let mut view = Results::new("", window, cx);
            view.attach(run.session.clone(), sql.to_owned(), query, lock, cx);
            view.grid.update(cx, |grid, _| grid.has_page_bar = true);
            view
        });
        let grid = view.read(cx).grid.clone();
        // The bar shows how it is.
        cx.observe(&grid, |_, _, cx| cx.notify()).detach();
        cx.subscribe(&grid, |this, _, event, cx| match event {
            GridEvent::NeedsSession => this.release(cx),
            // It may have become part of a transaction, or have started one.
            GridEvent::Changed => {
                cx.emit(OutcomeEvent::Progress);
                cx.notify();
            }
            _ => {}
        })
        .detach();
        self.sets.push(ResultSet {
            id,
            view,
            title,
            name: None,
            detail: "…".into(),
            sql: shown,
            pinned: false,
        });
        id
    }

    fn statement_done(&mut self, ix: usize, done: StatementSummary, cx: &mut Context<Self>) {
        let elapsed = done.elapsed;
        let time = ui::duration(elapsed);
        let what = match (&done.tag, done.cut_off) {
            (_, Some(cut)) => format!("First {}", ui::count(cut as usize, "row", "rows")),
            (Some(tag), None) => tag.clone(),
            (None, None) => ui::count(done.rows as usize, "row", "rows"),
        };
        let detail = match done.cut_off {
            Some(cut) => format!("first {} · {time}", ui::count(cut as usize, "row", "rows")),
            None => format!("{} · {time}", ui::count(done.rows as usize, "row", "rows")),
        };
        let text = &self.runs[ix].prepared.filled.sql[done.range.clone()];
        let sql = one_line(text);
        let place = self.place(ix, done.range.start);
        self.pass_on(ix, QueryEvent::StatementDone(done), cx);
        self.pass_on(ix, QueryEvent::Finished { elapsed }, cx);
        let run = &mut self.runs[ix];
        run.done += 1;
        run.paused = false;
        if let Some(open) = run.open.take()
            && let Some(set) = self.sets.iter_mut().find(|set| set.id == open)
        {
            set.detail = detail.into();
        }
        self.say(
            MessageKind::Done,
            format!("{what} · {time}"),
            sql,
            place,
            cx,
        );
        cx.emit(OutcomeEvent::Progress);
    }

    fn run_failed(&mut self, ix: usize, error: &QueryError, cx: &mut Context<Self>) {
        self.pass_on(ix, QueryEvent::Failed(error.clone()), cx);
        let run = &self.runs[ix];
        let was_open = run.open;
        let statement = run.prepared.statements.get(run.done);
        let sql = statement
            .and_then(|statement| run.prepared.filled.sql.get(statement.range.clone()))
            .map(one_line)
            .unwrap_or_default();
        let place = self.place(ix, error.offset.unwrap_or(usize::MAX));
        let run = self.runs.remove(ix);
        if let Some(set) = self.sets.iter_mut().find(|set| Some(set.id) == was_open) {
            set.detail = "stopped".into();
        }
        let message: SharedString = error.message.clone().into();
        self.say(MessageKind::Error, message.clone(), sql, place.clone(), cx);
        // Rows that arrived before it are worth more, and say so themselves.
        if was_open.is_none() && !run.released {
            self.show(Shown::Messages, cx);
        }
        cx.emit(OutcomeEvent::Failed(place, message));
        cx.emit(OutcomeEvent::Progress);
    }

    /// Where a position in what was sent stands in the editor.
    fn place(&self, ix: usize, offset: usize) -> Option<Place> {
        let prepared = &self.runs[ix].prepared;
        let (sql, base) = prepared.source.clone()?;
        (offset <= prepared.filled.sql.len()).then(|| Place {
            offset: base + prepared.filled.original(offset),
            sql,
            base,
        })
    }

    fn notice(&mut self, notice: &Notice, cx: &mut Context<Self>) {
        let kind = match notice.severity.as_str() {
            "WARNING" => MessageKind::Warning,
            _ => MessageKind::Notice,
        };
        let text = format!("{}: {}", notice.severity, notice.message);
        self.say(kind, text, "", None, cx);
    }

    /// Tells about something that went wrong before anything ran.
    pub fn fail(&mut self, message: &str, cx: &mut Context<Self>) {
        self.say(MessageKind::Error, message.to_owned(), "", None, cx);
        self.show(Shown::Messages, cx);
    }

    /// Tells about something that isn't the outcome of a statement.
    pub fn tell(&mut self, message: &str, cx: &mut Context<Self>) {
        self.say(MessageKind::Done, message.to_owned(), "", None, cx);
    }

    fn say(
        &mut self,
        kind: MessageKind,
        text: impl Into<SharedString>,
        detail: impl Into<SharedString>,
        place: Option<Place>,
        cx: &mut Context<Self>,
    ) {
        if self.messages.len() >= MAX_MESSAGES {
            // Many at once, so that this doesn't happen for each new one.
            let old = MAX_MESSAGES / 5;
            self.messages.drain(..old);
            self.dropped += old;
            self.list.splice(0..old, 0);
        }
        let at = self.messages.len();
        self.messages.push(Message {
            time: SystemTime::now(),
            kind,
            text: text.into(),
            detail: detail.into(),
            place,
        });
        self.list.splice(at..at, 1);
        self.list.scroll_to_reveal_item(at);
        cx.notify();
    }

    fn show(&mut self, shown: Shown, cx: &mut Context<Self>) {
        self.shown = shown;
        let on_show = |set: &&ResultSet| Shown::Set(set.id) == shown;
        let next = self.sets.iter().find(on_show);
        let next = next.map(|set| set.grid(cx).clone());
        let others = self.sets.iter().filter(|set| !on_show(set));
        let others: Vec<_> = others.map(|set| set.grid(cx).clone()).collect();
        // Commands from the menu must not reach rows that nobody sees.
        grid::hand_over(&others, next.as_ref(), cx);
        if let Shown::Set(id) = shown
            && let Some(set) = self.sets.iter().find(|set| set.id == id)
        {
            cx.emit(OutcomeEvent::Shown(set.view.clone()));
        }
        cx.notify();
    }

    /// Closes one result, after asking if changes would get lost.
    fn ask_close(&mut self, id: u64, window: &mut Window, cx: &mut Context<Self>) {
        use gpui_kit::component::{WindowExt as _, button::ButtonVariant};
        let mut sets = self.sets.iter();
        if !sets.any(|set| set.id == id && set.is_unsaved(cx)) {
            return self.close(|set| set.id != id, cx);
        }
        let this = cx.weak_entity();
        window.open_alert_dialog(cx, move |alert, _, _| {
            let this = this.clone();
            alert
                .title("Close this result?")
                .description("It has changed rows that aren't saved.")
                .ok_text("Close")
                .ok_variant(ButtonVariant::Danger)
                .show_cancel(true)
                .on_ok(move |_, _, cx| {
                    let _ = this.update(cx, |this, cx| this.close(|set| set.id != id, cx));
                    true
                })
        });
    }

    /// Closes many, but none with changes that aren't saved.
    fn close_saved(&mut self, keep: impl Fn(&ResultSet) -> bool, cx: &mut Context<Self>) {
        let unsaved = self.sets.iter().filter(|set| set.is_unsaved(cx));
        let unsaved: Vec<_> = unsaved.map(|set| set.id).collect();
        self.close(|set| keep(set) || unsaved.contains(&set.id), cx);
    }

    fn close(&mut self, keep: impl Fn(&ResultSet) -> bool, cx: &mut Context<Self>) {
        let shown = self.shown_ix();
        let is_open = |id: u64| {
            self.runs
                .iter()
                .any(|run| run.open == Some(id) && run.paused)
        };
        // Closing a result says that no more rows are wanted.
        if self.sets.iter().any(|set| !keep(set) && is_open(set.id)) {
            self.release(cx);
        }
        self.sets.retain(|set| keep(set));
        if let Some(ix) = shown
            && !self.sets.iter().any(|set| Shown::Set(set.id) == self.shown)
        {
            let next = self.sets.get(ix).or(self.sets.last());
            let next = next.map_or(Shown::Messages, |set| Shown::Set(set.id));
            self.show(next, cx);
        }
        cx.notify();
    }

    fn shown_ix(&self) -> Option<usize> {
        self.sets
            .iter()
            .position(|set| Shown::Set(set.id) == self.shown)
    }

    fn toggle_pin(&mut self, id: u64, cx: &mut Context<Self>) {
        if let Some(set) = self.sets.iter_mut().find(|set| set.id == id) {
            set.pinned = !set.pinned;
        }
        // Pinned ones stand first, in the order they came.
        self.sets.sort_by_key(|set| !set.pinned);
        cx.notify();
    }

    fn rename(&mut self, id: u64, window: &mut Window, cx: &mut Context<Self>) {
        let Some(set) = self.sets.iter().find(|set| set.id == id) else {
            return;
        };
        let name = set.name.clone().unwrap_or(set.title.clone());
        let this = cx.weak_entity();
        ui::ask_text(
            "Rename result",
            &name,
            "Rename",
            move |name, _, cx| {
                let _ = this.update(cx, |this, cx| {
                    if let Some(set) = this.sets.iter_mut().find(|set| set.id == id) {
                        set.name = Some(name.into());
                    }
                    cx.notify();
                });
            },
            window,
            cx,
        );
    }

    /// What there is to look at on the left, how it is, and what can be done
    /// with it on the right.
    fn bar(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let grid = self
            .on_show()
            .map(|(_, _, view)| view.read(cx).grid.clone());
        let look = *cx.look();
        ui::bar()
            .min_h(size(42.))
            .child(
                h_flex()
                    .id("results")
                    .role(Role::TabList)
                    // The rest of the bar has to stay in view.
                    .max_w(relative(0.6))
                    .min_w_0()
                    .flex_shrink(1.)
                    .gap(size(2.))
                    .p(size(3.))
                    .rounded(size(13.))
                    .bg(look.field)
                    .overflow_x_scroll()
                    .track_scroll(&self.tabs)
                    .children(self.names(cx)),
            )
            .children(grid.as_ref().map(|grid| grid.read(cx).note(cx)))
            .child(ui::gap())
            .children(
                grid.into_iter()
                    .flat_map(|grid| grid.update(cx, |grid, cx| grid.tools(|_| Vec::new(), cx))),
            )
    }

    fn names(&self, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let look = *cx.look();
        let failed = matches!(self.messages.last(), Some(last) if last.kind == MessageKind::Error);
        let this = cx.weak_entity();
        let dot = |color: Hsla| {
            div()
                .size(size(7.))
                .flex_shrink_0()
                .rounded_full()
                .bg(color)
        };
        let is_on = self.shown == Shown::Messages;
        let messages = ui::segment("messages", "Messages".into(), is_on, cx)
            .when(failed, |name| name.child(dot(look.danger)))
            .on_click(cx.listener(|this, _, _, cx| this.show(Shown::Messages, cx)))
            .context_menu({
                let this = this.clone();
                move |menu, _, cx| tab_menu(None, &this, menu, cx)
            });
        let sets = self.sets.iter().map(|set| {
            let (id, this) = (set.id, this.clone());
            let title = set.name.clone().unwrap_or(set.title.clone());
            let is_on = self.shown == Shown::Set(id);
            let detail = SharedString::from(format!("{title}, {}", set.detail));
            ui::segment(("result", id), title, is_on, cx)
                .max_w(size(220.))
                .overflow_hidden()
                .when(set.pinned, |name| {
                    name.child(
                        Icon::new(IconName::Pin)
                            .size(size(12.))
                            .text_color(look.accent),
                    )
                })
                .when(set.is_unsaved(cx), |name| {
                    name.child(
                        dot(look.key)
                            .id(("unsaved-result", id))
                            .aria_label("Not saved"),
                    )
                })
                // One result alone goes with the next run.
                .when(is_on && self.sets.len() > 1, |name| {
                    name.pr(size(4.)).child(
                        ui::button(("close-result", id))
                            .icon(IconName::X)
                            .xsmall()
                            .ghost()
                            .tooltip("Close this result")
                            .on_click(cx.listener(move |this, _, window, cx| {
                                cx.stop_propagation();
                                this.ask_close(id, window, cx);
                            })),
                    )
                })
                .tooltip(move |window, cx| Tooltip::new(detail.clone()).build(window, cx))
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.show(Shown::Set(id), cx);
                    if let Some(set) = this.sets.iter().find(|set| set.id == id) {
                        let grid = set.grid(cx).clone();
                        grid.update(cx, |grid, cx| grid.become_current(cx));
                    }
                }))
                .context_menu(move |menu, _, cx| tab_menu(Some(id), &this, menu, cx))
                .into_any_element()
        });
        let sets: Vec<_> = sets.collect();
        [messages.into_any_element()]
            .into_iter()
            .chain(sets)
            .collect()
    }

    fn message(&self, ix: usize, cx: &mut Context<Self>) -> AnyElement {
        let Some(message) = self.messages.get(ix) else {
            return div().into_any_element();
        };
        let theme = cx.theme();
        let color = match message.kind {
            MessageKind::Done => theme.foreground,
            MessageKind::Notice => theme.muted_foreground,
            MessageKind::Warning => theme.warning,
            MessageKind::Error => theme.danger,
        };
        let place = message.place.clone();
        h_flex()
            .id(("message", ix))
            .w_full()
            .items_start()
            .gap_3()
            .px_3()
            .py_1()
            .text_sm()
            .child(
                div()
                    .flex_shrink_0()
                    .text_color(theme.muted_foreground)
                    .child(ui::clock(message.time)),
            )
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .child(div().text_color(color).child(message.text.clone()))
                    .when(!message.detail.is_empty(), |this| {
                        this.child(
                            div()
                                .truncate()
                                .text_xs()
                                .font_family(theme.mono_font_family.clone())
                                .text_color(theme.muted_foreground)
                                .child(message.detail.clone()),
                        )
                    }),
            )
            .when_some(place, |this, place| {
                this.cursor_pointer()
                    .hover(|style| style.bg(cx.theme().list_hover))
                    .on_click(cx.listener(move |_, _, _, cx| {
                        cx.emit(OutcomeEvent::Jump(place.clone()));
                    }))
            })
            .into_any_element()
    }

    fn body(&self, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme();
        let hint = |text: SharedString| {
            div()
                .p_4()
                .text_color(theme.muted_foreground)
                .child(text)
                .into_any_element()
        };
        match self.shown {
            Shown::Set(id) => match self.sets.iter().find(|set| set.id == id) {
                Some(set) => set.view.clone().into_any_element(),
                None => hint("".into()),
            },
            Shown::Nothing if self.is_busy() => {
                ui::empty(Scene::Peek, "Running…", "The rows show up here.").into_any_element()
            }
            Shown::Nothing => {
                ui::empty(Scene::Peek, "Nothing run yet", self.hint.clone()).into_any_element()
            }
            Shown::Messages if self.messages.is_empty() => hint(
                "Messages from the database and the outcome of each statement show up here.".into(),
            ),
            Shown::Messages => {
                let dropped = (self.dropped > 0).then(|| {
                    let count = ui::count(self.dropped, "older message", "older messages");
                    div()
                        .px_3()
                        .py_1()
                        .text_xs()
                        .text_color(theme.muted_foreground)
                        .child(format!("{count} not shown"))
                });
                v_flex()
                    .size_full()
                    .children(dropped)
                    .child(
                        list(
                            self.list.clone(),
                            cx.processor(|this, ix, _, cx| this.message(ix, cx)),
                        )
                        .flex_1()
                        .py_1(),
                    )
                    .into_any_element()
            }
        }
    }

    /// The result on show: its title, its statement, and its rows.
    pub fn on_show(&self) -> Option<(SharedString, SharedString, Entity<Results>)> {
        let Shown::Set(id) = self.shown else {
            return None;
        };
        let set = self.sets.iter().find(|set| set.id == id)?;
        let title = set.name.clone().unwrap_or(set.title.clone());
        Some((title, set.sql.clone(), set.view.clone()))
    }

    #[cfg(test)]
    pub fn titles(&self) -> Vec<String> {
        let sets = self.sets.iter();
        sets.map(|set| set.name.clone().unwrap_or(set.title.clone()).to_string())
            .collect()
    }

    #[cfg(test)]
    pub fn texts(&self) -> Vec<String> {
        self.messages.iter().map(|m| m.text.to_string()).collect()
    }

    #[cfg(test)]
    pub fn views(&self) -> Vec<Entity<Results>> {
        self.sets.iter().map(|set| set.view.clone()).collect()
    }

    #[cfg(test)]
    pub fn pin(&mut self, ix: usize, cx: &mut Context<Self>) {
        self.toggle_pin(self.sets[ix].id, cx);
    }

    #[cfg(test)]
    pub fn close_result(&mut self, ix: usize, cx: &mut Context<Self>) {
        let id = self.sets[ix].id;
        self.close(|set| set.id != id, cx);
    }
}

fn tab_menu(
    set: Option<u64>,
    this: &WeakEntity<Outcome>,
    menu: gpui_kit::component::menu::PopupMenu,
    cx: &mut App,
) -> gpui_kit::component::menu::PopupMenu {
    let item = |label: &'static str,
                act: fn(&mut Outcome, u64, &mut Window, &mut Context<Outcome>)| {
        let this = this.clone();
        PopupMenuItem::new(label).on_click(move |_, window, cx| {
            let _ = this.update(cx, |this, cx| act(this, set.unwrap_or(0), window, cx));
        })
    };
    let Some(id) = set else {
        return menu
            .item(item("Clear messages", |this, _, _, cx| {
                this.messages.clear();
                this.dropped = 0;
                this.list.reset(0);
                cx.notify();
            }))
            .item(item("Close all results", |this, _, _, cx| {
                this.close_saved(|set| set.pinned, cx);
            }));
    };
    let pinned = this.read_with(cx, |this, _| {
        this.sets.iter().any(|set| set.id == id && set.pinned)
    });
    let pin = match pinned.unwrap_or(false) {
        true => "Unpin",
        false => "Pin",
    };
    menu.item(item(pin, |this, id, _, cx| this.toggle_pin(id, cx)))
        .item(item("Rename…", |this, id, window, cx| {
            this.rename(id, window, cx);
        }))
        .item(item("Copy statement", |this, id, _, cx| {
            if let Some(set) = this.sets.iter().find(|set| set.id == id) {
                cx.write_to_clipboard(ClipboardItem::new_string(set.sql.to_string()));
            }
        }))
        .separator()
        .item(item("Close", |this, id, window, cx| {
            this.ask_close(id, window, cx);
        }))
        .item(item("Close others", |this, id, _, cx| {
            this.close_saved(|set| set.id == id || set.pinned, cx);
        }))
}

impl Drop for Outcome {
    /// Closing a tab doesn't undo a change whose rows weren't all looked at.
    fn drop(&mut self) {
        for run in self.runs.iter().filter(|run| run.paused) {
            run.query.finish();
        }
    }
}

/// The start of a text without line breaks.
pub fn one_line(text: &str) -> String {
    let words: Vec<&str> = text.split_whitespace().take(60).collect();
    short(&words.join(" "), 200)
}

/// The beginning of a statement, for the name of a tab.
pub fn beginning(text: &str) -> String {
    short(&one_line(text), 24)
}

fn short(text: &str, chars: usize) -> String {
    match text.char_indices().nth(chars) {
        Some((end, _)) => format!("{}…", &text[..end]),
        None => text.to_owned(),
    }
}

impl Render for Outcome {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let has_tabs = !self.sets.is_empty() || !self.messages.is_empty();
        v_flex()
            .size_full()
            .when(has_tabs, |this| this.child(self.bar(cx)))
            .child(div().flex_1().min_h_0().child(self.body(cx)))
    }
}
