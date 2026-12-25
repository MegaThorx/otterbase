//! The table designer: everything a table consists of, and the SQL that the
//! changes lead to.

mod fields;
mod sheet;
mod view;

use std::{rc::Rc, sync::Arc, time::Duration};

use gpui_kit::{assets::IconName, prelude::*, *};
use otterbase_core::{
    catalog::{Catalog, Introspect, ObjectKind, ObjectName, ObjectRef, RelationKind},
    ddl::{Baseline, Change, ChangeOptions, DdlWriter, Plan, Renames, TableDesign, same_objects},
};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use super::{
    form::{Form, FormChanged},
    pane::{Pane, review},
    runner::{Runner, RunnerEvent, Work},
};
use crate::{
    registry::{Document, DocumentEvent, Saved},
    shell,
    state::{State, catalogs::CatalogEvent, connections::ConnectionsEvent},
    ui,
};
#[cfg(test)]
pub use fields::Model as TestModel;
pub use fields::{Model, Page, condition};
pub use sheet::Sheet;

/// A pause in typing after which the SQL is written again.
const PAUSE: Duration = Duration::from_millis(80);
const UNDO: usize = 200;

/// Shows the designer for a table, in the tab it already has if there is one.
pub fn open(
    connection: Uuid,
    table: ObjectName,
    window: &mut Window,
    cx: &mut App,
) -> Entity<TableDesigner> {
    let known = shell::find::<TableDesigner>(cx, |tab| {
        tab.connection == Some(connection) && tab.table.as_ref() == Some(&table)
    });
    if let Some(tab) = known {
        shell::show(&tab, window, cx);
        return tab;
    }
    let kept = Kept {
        table: Some(table),
        design: None,
    };
    shell::open(kept.saved(Some(connection)), window, cx)
}

/// Shows the part of a table that a row of the tree stands for.
pub fn open_part(connection: Uuid, part: &ObjectRef, window: &mut Window, cx: &mut App) {
    let tab = open(connection, part.name.clone(), window, cx);
    tab.update(cx, |tab, cx| {
        tab.go_to = Some(part.clone());
        tab.find_part(window, cx);
    });
}

/// The same with one more column, index, or whatever is on this page.
pub fn add_part(
    connection: Uuid,
    table: &ObjectName,
    page: Page,
    window: &mut Window,
    cx: &mut App,
) {
    let tab = open(connection, table.clone(), window, cx);
    // After the menu it came from has given the focus back.
    window.defer(cx, move |window, cx| {
        window.defer(cx, move |window, cx| {
            tab.update(cx, |tab, cx| {
                tab.adding = Some(page);
                tab.add_wanted(window, cx);
            });
        });
    });
}

/// A designer for a new table.
pub fn create(
    connection: Uuid,
    schema: &str,
    window: &mut Window,
    cx: &mut App,
) -> Entity<TableDesigner> {
    let kept = Kept {
        table: None,
        design: Some(TableDesign::create(schema)),
    };
    let tab: Entity<TableDesigner> = shell::open(kept.saved(Some(connection)), window, cx);
    // After the menu it came from has given the focus back.
    let form = tab.read(cx).form.clone();
    window.defer(cx, move |window, cx| {
        window.defer(cx, move |window, cx| {
            if let Some(form) = form {
                form.update(cx, |form, cx| form.focus_first(window, cx));
            }
        });
    });
    tab
}

/// What comes back after a restart.
#[derive(Default, Serialize, Deserialize)]
#[serde(default)]
struct Kept {
    table: Option<ObjectName>,
    /// Only if there are changes.
    design: Option<TableDesign>,
}

impl Kept {
    fn saved(self, connection: Option<Uuid>) -> Saved {
        Saved {
            connection,
            state: serde_json::to_value(self).unwrap_or_default(),
            text: String::new(),
        }
    }
}

pub struct TableDesigner {
    connection: Option<Uuid>,
    /// `None` for a new one.
    table: Option<ObjectName>,
    /// Once there is something to design.
    pub(super) form: Option<Entity<Form<Model>>>,
    sheet: Option<Entity<Sheet>>,
    reading: Reading,
    pub(super) pane: Entity<Pane>,
    pub(super) runner: Entity<Runner>,
    undo: Vec<TableDesign>,
    redo: Vec<TableDesign>,
    /// The design before the last change, and the field that change was in.
    last: Option<TableDesign>,
    last_field: SharedString,
    pub(super) is_changed: bool,
    /// Saved, but not read again yet.
    is_stale: bool,
    concurrently: bool,
    /// What somebody else has made of the table meanwhile.
    pub(super) theirs: Option<Arc<Catalog>>,
    planning: Option<Task<()>>,
    /// Run the plan as soon as it is there.
    save_next: bool,
    /// The part to select once the table is there.
    go_to: Option<ObjectRef>,
    /// What to add as soon as the table has been read.
    adding: Option<Page>,
    focus_handle: FocusHandle,
    _events: Vec<Subscription>,
}

enum Reading {
    Offline,
    Now(#[allow(dead_code, reason = "dropping it stops the work")] Task<()>),
    Failed(SharedString),
    Done,
}

impl EventEmitter<DocumentEvent> for TableDesigner {}

impl Document for TableDesigner {
    const KIND: &'static str = "table-design";

    fn open(saved: Saved, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let kept: Kept = serde_json::from_value(saved.state).unwrap_or_default();
        let state = State::global(cx);
        let (connections, catalogs) = (state.connections.clone(), state.catalogs.clone());
        let runner = cx.new(|_| Runner::default());
        let events = vec![
            cx.subscribe_in(&connections, window, |this, _, event, window, cx| {
                if let ConnectionsEvent::Opened(id) = event
                    && this.connection == Some(*id)
                {
                    this.read(window, cx);
                }
            }),
            cx.subscribe_in(&catalogs, window, |this, _, event, window, cx| {
                let CatalogEvent::Changed(id) = event;
                if this.connection == Some(*id) {
                    this.learn(window, cx);
                }
            }),
            cx.subscribe_in(&runner, window, Self::ran),
            cx.observe(&runner, |this, _, cx| this.lock(cx)),
        ];
        let mut this = Self {
            connection: saved.connection,
            table: kept.table,
            form: None,
            sheet: None,
            reading: Reading::Offline,
            pane: cx.new(|cx| Pane::new(window, cx)),
            runner,
            undo: Vec::new(),
            redo: Vec::new(),
            last: None,
            last_field: SharedString::default(),
            is_changed: false,
            is_stale: false,
            concurrently: false,
            theirs: None,
            planning: None,
            save_next: false,
            go_to: None,
            adding: None,
            focus_handle: cx.focus_handle(),
            _events: events,
        };
        let is_new = this.table.is_none();
        let design = kept
            .design
            .or_else(|| is_new.then(|| TableDesign::create("public")));
        if let Some(design) = design {
            this.show(design, window, cx);
        }
        this.read(window, cx);
        this
    }

    fn save(&self, cx: &App) -> Saved {
        let design = self
            .design(cx)
            .filter(|_| self.is_changed || self.table.is_none());
        Kept {
            table: self.table.clone(),
            design: design.cloned(),
        }
        .saved(self.connection)
    }

    fn title(&self, cx: &App) -> SharedString {
        match (&self.table, self.design(cx)) {
            (Some(table), _) => table.name.clone().into(),
            (None, Some(design)) if !design.name.name.is_empty() => design.name.name.clone().into(),
            _ => "New table".into(),
        }
    }

    fn icon(&self) -> IconName {
        IconName::PencilRuler
    }

    fn closing(&self, cx: &App) -> Option<SharedString> {
        if self.runner.read(cx).is_running() {
            return Some("The changes are still being saved.".into());
        }
        self.is_changed.then(|| match &self.table {
            Some(table) => {
                format!("The changes of the table “{}” aren't saved.", table.name).into()
            }
            None => "The new table hasn't been created yet.".into(),
        })
    }

    fn is_kept(&self, cx: &App) -> bool {
        // Quitting would stop it.
        !self.runner.read(cx).is_running()
    }

    fn connection(&self) -> Option<Uuid> {
        self.connection
    }
}

impl TableDesigner {
    pub fn design<'a>(&self, cx: &'a App) -> Option<&'a TableDesign> {
        Some(&self.form.as_ref()?.read(cx).model.design)
    }

    fn ddl(&self, cx: &App) -> Option<&'static dyn DdlWriter> {
        super::writer(self.connection?, cx)
    }

    fn major(&self, cx: &App) -> u32 {
        let connections = State::global(cx).connections.read(cx);
        let open = self.connection.and_then(|id| connections.connection(id));
        open.map_or(u32::MAX, |open| open.server().major)
    }

    fn what(table: &ObjectName) -> Introspect {
        let kind = ObjectKind::Relation(RelationKind::Table);
        Introspect::with_dependents(&ObjectRef::new(kind, table.clone()))
    }

    /// Starts again with this design.
    fn show(&mut self, design: TableDesign, window: &mut Window, cx: &mut Context<Self>) {
        let (Some(connection), Some(ddl)) = (self.connection, self.ddl(cx)) else {
            self.reading = Reading::Failed("The connection of this table is gone.".into());
            return;
        };
        self.is_changed = design.is_changed();
        self.last = Some(design.clone());
        self.last_field = SharedString::default();
        let major = self.major(cx);
        if let Some(form) = &self.form {
            form.update(cx, |form, cx| {
                form.model.design = design;
                form.model.major = major;
                let rows = form.model.rows(form.model.page).len();
                form.model.selected = form.model.selected.min(rows.saturating_sub(1));
                form.refresh(window, cx);
            });
        } else {
            let model = Model {
                connection: Some(connection),
                dialect: ui::dialect(connection, cx),
                page: match design.baseline {
                    Some(_) => Page::Columns,
                    // The name comes first.
                    None if design.name.name.is_empty() => Page::Table,
                    None => Page::Columns,
                },
                design,
                ddl,
                known: Arc::default(),
                major,
                selected: 0,
            };
            let sheet = cx.new(|cx| Sheet::new(model, window, cx));
            let form = sheet.read(cx).form.clone();
            let events = cx.subscribe_in(&form, window, |this, _, event: &FormChanged, _, cx| {
                this.changed(&event.0, cx);
            });
            self._events.push(events);
            self._events.push(cx.observe(&form, |_, _, cx| cx.notify()));
            self.form = Some(form);
            self.sheet = Some(sheet);
        }
        self.learn(window, cx);
        self.find_part(window, cx);
        self.write(cx);
        self.add_wanted(window, cx);
        cx.notify();
    }

    fn add_wanted(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(sheet) = &self.sheet else {
            return;
        };
        let Some(page) = self.adding.take() else {
            return;
        };
        sheet.update(cx, |sheet, cx| sheet.add(page, window, cx));
    }

    fn find_part(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let (Some(form), Some(part)) = (&self.form, self.go_to.take()) else {
            return;
        };
        let name = part.short_name().to_owned();
        let at = form.update(cx, |form, cx| {
            let table = &form.model.design.table;
            let is_primary = table.primary_key().is_some_and(|key| key.name == name);
            let own_keys = form.model.has().unique_constraints;
            let page = match part.kind {
                ObjectKind::Constraint | ObjectKind::Index if is_primary && !own_keys => {
                    Page::Columns
                }
                ObjectKind::ForeignKey => Page::ForeignKeys,
                ObjectKind::Index => Page::Indexes,
                ObjectKind::Policy => Page::Policies,
                ObjectKind::Constraint => {
                    let mut all = table.constraints.iter();
                    match all.any(|c| c.name == name && fields::is_key(c.kind)) {
                        true if !own_keys => Page::Indexes,
                        true => Page::Keys,
                        false => Page::Checks,
                    }
                }
                _ => Page::Columns,
            };
            let mut rows = form.model.rows(page).into_iter();
            let at = rows.position(|ix| match page {
                Page::Columns => form.model.design.names[ix] == name,
                _ => form.model.title(page, ix).0 == name,
            });
            form.model.page = page;
            form.model.selected = at.unwrap_or(0);
            form.refresh(window, cx);
            form.model.selected
        });
        if let Some(sheet) = &self.sheet {
            sheet.read(cx).scroll_to(at);
        }
        cx.notify();
    }

    /// Passes on what the connection has, for suggestions.
    fn learn(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let (Some(form), Some(connection)) = (&self.form, self.connection) else {
            return;
        };
        let catalogs = State::global(cx).catalogs.clone();
        let Some(known) = catalogs.read(cx).catalog(connection) else {
            return;
        };
        let schema = form.read(cx).model.design.name.schema.clone();
        let is_new = !Arc::ptr_eq(&known, &form.read(cx).model.known);
        if is_new {
            // Only now it is sure which server this is.
            let ddl = super::writer(connection, cx);
            form.update(cx, |form, cx| {
                form.model.ddl = ddl.unwrap_or(form.model.ddl);
                form.model.known = known;
                form.refresh(window, cx);
            });
        }
        catalogs.update(cx, |catalogs, cx| {
            catalogs.want_schema(connection, &schema, cx);
            catalogs.want_server(connection, cx);
        });
    }

    /// What it is busy with, for tests that wait in vain.
    #[cfg(test)]
    pub fn doing(&self, cx: &App) -> String {
        let reading = match &self.reading {
            Reading::Offline => "offline",
            Reading::Now(_) => "reading",
            Reading::Failed(error) => error,
            Reading::Done => "read",
        };
        let (changed, stale) = (self.is_changed, self.is_stale);
        let running = self.runner.read(cx).is_running();
        format!("{reading}; changed: {changed}, stale: {stale}, saving: {running}")
    }

    /// Why there is nothing to work with.
    #[cfg(test)]
    pub fn problem(&self) -> Option<SharedString> {
        match &self.reading {
            Reading::Failed(error) => Some(error.clone()),
            _ => None,
        }
    }

    /// Reads the table, or looks whether it is still the same.
    fn read(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(text) = self.connection.and_then(|id| super::unavailable(id, cx)) {
            self.reading = Reading::Failed(text);
            return cx.notify();
        }
        let connections = State::global(cx).connections.read(cx);
        let open = self.connection.and_then(|id| connections.connection(id));
        let Some(open) = open.cloned() else {
            self.reading = Reading::Offline;
            return cx.notify();
        };
        let Some(table) = self.table.clone() else {
            self.reading = Reading::Done;
            self.learn(window, cx);
            self.write(cx);
            return cx.notify();
        };
        let pending = open.introspect(Self::what(&table));
        let baseline = self.design(cx).and_then(|design| design.baseline.clone());
        let work = cx.spawn_in(window, async move |this, cx| {
            let result = pending.recv().await;
            // Takes a while if thousands of others use the table.
            let result = cx
                .background_spawn(async move {
                    result.map(|read| {
                        read.map(|now| {
                            let is_same = baseline.is_some_and(|old| same_objects(&old, &now));
                            (Arc::new(now), is_same)
                        })
                    })
                })
                .await;
            let _ = this.update_in(cx, |this, window, cx| {
                this.reading = Reading::Done;
                match result {
                    Ok(Ok((now, is_same))) => this.arrived(&table, now, is_same, window, cx),
                    Ok(Err(error)) => this.reading = Reading::Failed(error.message.into()),
                    Err(_) => this.reading = Reading::Offline,
                }
                this.lock(cx);
            });
        });
        self.reading = Reading::Now(work);
        cx.notify();
    }

    fn arrived(
        &mut self,
        table: &ObjectName,
        now: Arc<Catalog>,
        is_same: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.is_changed && self.design(cx).is_some_and(|d| d.baseline.is_some()) {
            if !is_same {
                self.theirs = Some(now);
            }
            return self.write(cx);
        }
        match TableDesign::open(now, table) {
            Some(design) => {
                self.is_stale = false;
                self.undo.clear();
                self.redo.clear();
                self.theirs = None;
                self.show(design, window, cx);
            }
            None => self.reading = Reading::Failed("There is no such table any longer.".into()),
        }
    }

    fn changed(&mut self, field: &SharedString, cx: &mut Context<Self>) {
        let Some(design) = self.design(cx).cloned() else {
            return;
        };
        if self.last.as_ref() == Some(&design) {
            return cx.notify();
        }
        // Typing in one field is one change.
        if let Some(last) = self.last.replace(design)
            && (*field != self.last_field || self.undo.is_empty())
        {
            self.undo.push(last);
            if self.undo.len() > UNDO {
                self.undo.remove(0);
            }
        }
        self.redo.clear();
        self.last_field = field.clone();
        self.touched(cx);
    }

    fn touched(&mut self, cx: &mut Context<Self>) {
        self.is_changed = self.design(cx).is_some_and(TableDesign::is_changed);
        self.runner.update(cx, Runner::clear);
        self.write(cx);
        cx.emit(DocumentEvent::Changed);
        cx.notify();
    }

    pub(super) fn step(&mut self, back: bool, window: &mut Window, cx: &mut Context<Self>) {
        if self.is_locked(cx) {
            return;
        }
        let (from, to) = match back {
            true => (&mut self.undo, &mut self.redo),
            false => (&mut self.redo, &mut self.undo),
        };
        let Some(design) = from.pop() else {
            return;
        };
        to.extend(self.last.take());
        self.show(design, window, cx);
        self.touched(cx);
    }

    /// Goes back to what the server has.
    fn reset(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(design) = self.design(cx) else {
            return;
        };
        let fresh = match &design.baseline {
            Some(baseline) => TableDesign::open(baseline.clone(), &design.original),
            None => Some(TableDesign::create(&design.name.schema)),
        };
        if let Some(fresh) = fresh {
            self.undo.extend(self.last.take());
            self.redo.clear();
            self.show(fresh, window, cx);
            self.touched(cx);
        }
    }

    /// Works out the SQL on another thread, after a pause in typing.
    fn write(&mut self, cx: &mut Context<Self>) {
        let (Some(design), Some(ddl)) = (self.design(cx).cloned(), self.ddl(cx)) else {
            return;
        };
        let options = ChangeOptions {
            major: self.major(cx),
            concurrently: self.concurrently && design.baseline.is_some(),
            ..ChangeOptions::default()
        };
        let is_changed = self.is_changed;
        let pause = cx.background_executor().timer(PAUSE);
        self.planning = Some(cx.spawn(async move |this, cx| {
            pause.await;
            let plan = cx.background_spawn(async move {
                if !is_changed {
                    return Ok(Plan::default());
                }
                let problems = design.problems(ddl);
                if !problems.is_empty() {
                    let lines = problems.iter().map(ToString::to_string);
                    return Err(lines.collect::<Vec<_>>().join("\n"));
                }
                let plan = design.plan(ddl, &options);
                plan.ok_or_else(|| "This table can't be changed like that.".into())
            });
            let plan = plan.await.map(Rc::new).map_err(SharedString::from);
            let _ = this.update(cx, |this, cx| {
                this.planning = None;
                let Some(window) = shell::window(cx) else {
                    return;
                };
                let this = cx.entity();
                cx.defer(move |cx| {
                    let _ = window.update(cx, |_, window, cx| {
                        this.update(cx, |this, cx| this.planned(plan, window, cx));
                    });
                });
            });
        }));
    }

    fn planned(
        &mut self,
        plan: Result<Rc<Plan>, SharedString>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // Something newer is on its way.
        if self.planning.is_some() {
            return;
        }
        let nothing = match self.table {
            Some(_) => "No changes yet. The SQL for them will be here.",
            None => "The SQL for the new table will be here.",
        };
        self.pane
            .update(cx, |pane, cx| pane.set(plan, nothing, window, cx));
        if std::mem::take(&mut self.save_next) {
            self.save_now(window, cx);
        }
        cx.notify();
    }

    /// Nothing can be changed while it is being saved, nor until it has been
    /// read again. What one did would be lost, or compared with the past.
    fn lock(&mut self, cx: &mut Context<Self>) {
        let locked = self.is_locked(cx);
        if let Some(form) = &self.form {
            form.update(cx, |form, cx| form.lock(locked, cx));
        }
        cx.notify();
    }

    pub(super) fn is_locked(&self, cx: &App) -> bool {
        self.is_stale || self.runner.read(cx).is_running()
    }

    fn is_busy(&self, cx: &App) -> bool {
        self.is_stale || self.is_working(cx)
    }

    /// If reading after saving has failed, one can still try again.
    fn is_working(&self, cx: &App) -> bool {
        self.runner.read(cx).is_running() || matches!(self.reading, Reading::Now(_))
    }

    /// Runs the SQL that is shown.
    pub fn save_changes(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.is_busy(cx) || self.theirs.is_some() || !self.is_changed {
            return;
        }
        match self.planning {
            Some(_) => self.save_next = true,
            None => self.save_now(window, cx),
        }
    }

    fn save_now(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(plan) = self.pane.read(cx).plan.clone() else {
            return;
        };
        if !self.pane.read(cx).is_serious() {
            return self.run(&plan, false, cx);
        }
        let this = cx.weak_entity();
        let name = self.title(cx);
        let title = format!("Change the table “{name}”?");
        review(
            title,
            "Change the table",
            self.connection,
            plan.clone(),
            window,
            cx,
            move |seen, cx| {
                let _ = this.update(cx, |this, cx| this.run(&plan, seen, cx));
            },
        );
    }

    fn run(&mut self, plan: &Plan, seen: bool, cx: &mut Context<Self>) {
        let (Some(connection), Some(design)) = (self.connection, self.design(cx)) else {
            return;
        };
        let baseline = design.baseline.clone().map(|catalog| Baseline {
            what: Self::what(&design.original),
            catalog,
        });
        let work = Work {
            connection,
            plan: plan.clone(),
            baseline,
            seen,
        };
        self.runner.update(cx, |runner, cx| runner.start(work, cx));
    }

    fn ran(
        &mut self,
        _: &Entity<Runner>,
        event: &RunnerEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match event {
            RunnerEvent::Done => {
                self.table = self.design(cx).map(|design| design.name.clone());
                self.is_changed = false;
                self.is_stale = true;
                self.read(window, cx);
                cx.emit(DocumentEvent::Changed);
            }
            RunnerEvent::Changed(now) => self.theirs = Some(now.clone()),
            // The rest of the changes goes on top of what is there now.
            RunnerEvent::Failed(failure) if failure.partly => self.continue_from_now(window, cx),
            RunnerEvent::Failed(_) => {}
        }
        self.lock(cx);
    }

    fn continue_from_now(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let (Some(id), Some(design)) = (self.connection, self.design(cx)) else {
            return;
        };
        let connections = State::global(cx).connections.read(cx);
        let Some(open) = connections.connection(id).cloned() else {
            return;
        };
        let (old, new) = (design.original.clone(), design.name.clone());
        let is_new = design.baseline.is_none();
        let work = cx.spawn_in(window, async move |this, cx| {
            let mut found = None;
            for name in [old, new] {
                if name.name.is_empty() || is_new && found.is_some() {
                    continue;
                }
                let read = open.introspect(Self::what(&name)).recv().await;
                if let Ok(Ok(catalog)) = read
                    && catalog.relation(&name).is_some()
                {
                    found = Some((name, Arc::new(catalog)));
                    break;
                }
            }
            let _ = this.update_in(cx, |this, window, cx| {
                this.reading = Reading::Done;
                if let Some((name, now)) = found {
                    this.table = Some(name.clone());
                    match is_new {
                        true => {
                            this.is_changed = false;
                            this.arrived(&name, now, false, window, cx);
                        }
                        false => this.go_on(now, window, cx),
                    }
                }
                cx.notify();
            });
        });
        self.reading = Reading::Now(work);
    }

    /// Puts the changes on top of what somebody else has made of the table.
    fn go_on(&mut self, now: Arc<Catalog>, window: &mut Window, cx: &mut Context<Self>) {
        let Some(mut design) = self.design(cx).cloned() else {
            return;
        };
        self.theirs = None;
        self.undo.clear();
        self.redo.clear();
        if design.rebase(now) {
            self.table = Some(design.original.clone());
            self.show(design, window, cx);
        } else {
            // It is gone, so it would be a new table.
            design.baseline = None;
            self.table = None;
            self.show(design, window, cx);
        }
        let error = self.runner.read(cx).error().cloned();
        self.touched(cx);
        if let Some(error) = error {
            self.runner.update(cx, |runner, cx| runner.fail(error, cx));
        }
    }

    pub(super) fn keep_mine(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(now) = self.theirs.clone() {
            self.go_on(now, window, cx);
        }
    }

    pub(super) fn take_theirs(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let (Some(now), Some(table)) = (self.theirs.take(), self.table.clone()) else {
            return;
        };
        self.is_changed = false;
        self.arrived(&table, now, false, window, cx);
        cx.emit(DocumentEvent::Changed);
    }

    /// What the others did, as the SQL they could have run.
    fn show_theirs(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let (Some(now), Some(design), Some(ddl)) = (&self.theirs, self.design(cx), self.ddl(cx))
        else {
            return;
        };
        let Some(baseline) = &design.baseline else {
            return;
        };
        let options = ChangeOptions {
            major: self.major(cx),
            ..ChangeOptions::default()
        };
        let plan = ddl.alter(Change {
            from: baseline,
            to: now,
            renames: &Renames::default(),
            options: &options,
        });
        super::pane::look_at(
            "What others have changed",
            plan.unwrap_or_default(),
            window,
            cx,
        );
    }

    fn connect(&mut self, cx: &mut Context<Self>) {
        if let Some(id) = self.connection {
            let connections = State::global(cx).connections.clone();
            connections.update(cx, |connections, cx| drop(connections.open(id, cx)));
        }
    }
}

impl Focusable for TableDesigner {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}
