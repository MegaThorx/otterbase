use std::{collections::BTreeSet, sync::Arc, time::Duration};

use gpui_kit::{
    assets::IconName,
    component::{
        ActiveTheme as _, Disableable as _, Sizable as _,
        menu::{DropdownMenu as _, PopupMenu, PopupMenuItem},
        resizable::{resizable_panel, v_resizable},
        spinner::Spinner,
        v_flex,
    },
    prelude::*,
    *,
};
use otterbase_core::{
    catalog::ObjectName,
    ddl::TableDesign,
    diagram::{Contents, Graph, Link, Look},
    driver,
    model::Model,
};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use super::{
    CONTEXT, What, can_model, compare::Compare, driver_of, drivers, files::plain_name, read,
};
use crate::{
    features::{
        design::{
            form::FormChanged,
            table::{self, Page, Sheet},
        },
        diagram::{
            export::{self, Format},
            picker,
        },
        query::{self, files},
    },
    registry::{Document, DocumentEvent, Saved, commands},
    state::{State, notices},
    ui::{
        self, DraggedObject, Letters as _, NoteKind, Scene,
        diagram::{DiagramEvent, DiagramView, TAB, Target},
        menus::{self, Entry},
    },
};

/// A pause in typing after which the model follows.
const PAUSE: Duration = Duration::from_millis(80);
const UNDO: usize = 200;

/// What comes back besides the model itself, which is the text.
#[derive(Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Kept {
    pub name: Option<String>,
    pub file: Option<files::FileLink>,
}

pub fn saved(model: &Model, name: Option<String>, connection: Option<Uuid>) -> Saved {
    let kept = Kept { name, file: None };
    Saved {
        connection,
        state: serde_json::to_value(kept).unwrap_or_default(),
        text: model.to_text(),
    }
}

pub struct ModelDocument {
    name: Option<String>,
    pub(super) file: Option<files::FileLink>,
    /// The database it was compared with last.
    connection: Option<Uuid>,
    model: Arc<Model>,
    /// If the text can't be read, it stays as it is.
    broken: Option<(SharedString, String)>,
    /// The text of which model, as writing it takes a moment.
    text: Option<(Arc<Model>, Arc<str>)>,
    writing: Option<Task<()>>,
    /// Whether the file has something else.
    pub(super) is_unsaved: bool,
    problems: Vec<String>,
    pub view: Entity<DiagramView>,
    editing: Option<Editing>,
    /// Brings what was typed into the model.
    applying: Option<(SharedString, Task<()>)>,
    undo: Vec<Arc<Model>>,
    redo: Vec<Arc<Model>>,
    /// Typing in one field is one change.
    last_field: SharedString,
    reading: Option<Task<()>>,
    pub(super) compare: Option<Entity<Compare>>,
    focus: FocusHandle,
    _changes: Vec<Subscription>,
}

/// The table whose fields are shown.
struct Editing {
    /// What it was called when its fields came up. `base` is the model at that
    /// time, and every change starts from there.
    opened: ObjectName,
    base: Arc<Model>,
    /// What it is called now.
    table: ObjectName,
    sheet: Entity<Sheet>,
    /// Why the last changes aren't in the model.
    problems: Vec<SharedString>,
    _changes: Subscription,
}

impl EventEmitter<DocumentEvent> for ModelDocument {}

impl Document for ModelDocument {
    const KIND: &'static str = "model";

    fn open(saved: Saved, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let kept: Kept = serde_json::from_value(saved.state).unwrap_or_default();
        let (model, broken) = match Model::from_text(&saved.text) {
            Ok(model) => (model, None),
            Err(_) if saved.text.is_empty() => {
                let usual = drivers().next().map_or("postgres", |driver| driver.id());
                (Model::new(usual, "public"), None)
            }
            Err(error) => (Model::default(), Some((error.into(), saved.text))),
        };
        let this = cx.weak_entity();
        let look = model.look.clone();
        let view = cx.new(|cx| {
            DiagramView::new(look, window, cx)
                .menu(move |target, _| target_entries(&this, target))
                .drawable()
        });
        let changes = vec![
            cx.subscribe_in(&view, window, Self::on_view),
            cx.observe_in(&view, window, |this, _, window, cx| {
                this.follow_selection(window, cx);
            }),
        ];
        let mut this = Self {
            name: kept.name,
            file: kept.file,
            connection: saved.connection,
            model: Arc::new(model),
            broken,
            text: None,
            writing: None,
            is_unsaved: false,
            problems: Vec::new(),
            view,
            editing: None,
            applying: None,
            undo: Vec::new(),
            redo: Vec::new(),
            last_field: SharedString::default(),
            reading: None,
            compare: None,
            focus: cx.focus_handle(),
            _changes: changes,
        };
        this.show(cx);
        this.write(cx);
        this
    }

    fn save(&self, cx: &App) -> Saved {
        let kept = Kept {
            name: self.name.clone(),
            file: self.file.clone(),
        };
        let text = match (&self.broken, &self.text) {
            (Some((_, text)), _) => text.clone(),
            (None, Some((model, text)))
                if Arc::ptr_eq(model, &self.model) && self.applying.is_none() =>
            {
                text.to_string()
            }
            _ => match self.typed(cx) {
                Some(Ok(model)) => model.to_text(),
                _ => self.model.to_text(),
            },
        };
        Saved {
            connection: self.connection,
            state: serde_json::to_value(kept).unwrap_or_default(),
            text,
        }
    }

    /// Two with the same file would overwrite each other's changes.
    fn copy(&self, cx: &App) -> Saved {
        let kept = Kept {
            name: Some(format!("{} (copy)", self.plain_title())),
            file: None,
        };
        Saved {
            state: serde_json::to_value(kept).unwrap_or_default(),
            ..self.save(cx)
        }
    }

    fn title(&self, _: &App) -> SharedString {
        let mark = if self.is_unsaved { " •" } else { "" };
        format!("{}{mark}", self.plain_title()).into()
    }

    fn icon(&self) -> IconName {
        IconName::DraftingCompass
    }

    fn closing(&self, cx: &App) -> Option<SharedString> {
        if let Some(compare) = &self.compare
            && compare.read(cx).is_running(cx)
        {
            return Some("The database is still being changed.".into());
        }
        let title = self.plain_title();
        match &self.file {
            Some(file) if self.is_unsaved => {
                let path = file.path.display();
                Some(format!("Changes to the model “{title}” aren't saved to {path}.").into())
            }
            None if self.model.tables().next().is_some() => {
                Some(format!("The model “{title}” isn't saved to a file.").into())
            }
            _ => None,
        }
    }

    fn is_kept(&self, cx: &App) -> bool {
        let compare = self.compare.as_ref();
        !compare.is_some_and(|compare| compare.read(cx).is_running(cx))
    }

    fn connection(&self) -> Option<Uuid> {
        self.connection
    }
}

fn graph_of(model: &Model) -> Graph {
    let tables = model.tables().map(|(name, _)| name);
    Graph::read(&model.catalog, &Contents::tables(tables))
}

/// Without what is nobody else's concern.
fn plain(mut look: Look) -> Look {
    look.camera = None;
    look
}

impl ModelDocument {
    pub fn model(&self) -> &Arc<Model> {
        &self.model
    }

    pub fn plain_title(&self) -> String {
        let file = self.file.as_ref().and_then(|file| file.path.file_name());
        let file = file.map(|name| plain_name(&name.to_string_lossy()).to_owned());
        file.or_else(|| self.name.clone())
            .unwrap_or_else(|| "Model".into())
    }

    #[cfg(test)]
    pub fn sheet(&self) -> Option<Entity<Sheet>> {
        Some(self.editing.as_ref()?.sheet.clone())
    }

    /// Whether nothing is under way.
    #[cfg(test)]
    pub fn is_ready(&self, cx: &App) -> bool {
        self.applying.is_none()
            && self.writing.is_none()
            && self.reading.is_none()
            && self.view.read(cx).is_ready()
    }

    // --- Changes ---

    /// The model with what stands in the fields of the table.
    fn typed(&self, cx: &App) -> Option<Result<Model, Vec<SharedString>>> {
        let editing = self.editing.as_ref()?;
        let design = &editing.sheet.read(cx).form.read(cx).model.design;
        Some(typed(
            &editing.base,
            &editing.opened,
            design,
            &editing.table,
            &self.model.look,
        ))
    }

    fn on_field(&mut self, field: &SharedString, cx: &mut Context<Self>) {
        // Another field starts another change.
        if self
            .applying
            .as_ref()
            .is_some_and(|(last, _)| last != field)
        {
            self.settle(cx);
        }
        let Some(editing) = &self.editing else {
            return;
        };
        let (base, opened) = (editing.base.clone(), editing.opened.clone());
        let sheet = editing.sheet.clone();
        let named = field.clone();
        let pause = cx.background_executor().timer(PAUSE);
        let work = cx.spawn(async move |this, cx| {
            pause.await;
            let asked = this.read_with(cx, |this, cx| {
                let design = sheet.read(cx).form.read(cx).model.design.clone();
                let table = this.editing.as_ref()?.table.clone();
                Some((design, table, this.model.look.clone()))
            });
            let Ok(Some((design, table, look))) = asked else {
                return;
            };
            let made =
                cx.background_spawn(async move { typed(&base, &opened, &design, &table, &look) });
            let made = made.await;
            let _ = this.update(cx, |this, cx| {
                this.applying = None;
                this.arrived(Some(made), &named, cx);
            });
        });
        self.applying = Some((field.clone(), work));
    }

    fn arrived(
        &mut self,
        made: Option<Result<Model, Vec<SharedString>>>,
        field: &SharedString,
        cx: &mut Context<Self>,
    ) {
        let (Some(made), Some(editing)) = (made, &mut self.editing) else {
            return;
        };
        match made {
            Err(problems) => {
                editing.problems = problems;
                cx.notify();
            }
            Ok(model) => {
                editing.problems.clear();
                let design = &editing.sheet.read(cx).form.read(cx).model.design;
                let now = design.name.clone();
                if now != editing.table {
                    let old = std::mem::replace(&mut editing.table, now.clone());
                    self.view.update(cx, |view, _| view.rename(&old, &now));
                }
                // A later change is waiting already if this one is late.
                self.commit(model, field.clone(), cx);
            }
        }
    }

    /// Everything that was typed is in the model afterwards, unless there is
    /// something wrong with it.
    pub fn settle(&mut self, cx: &mut Context<Self>) {
        if let Some((field, _)) = self.applying.take() {
            let made = self.typed(cx);
            self.arrived(made, &field, cx);
        }
    }

    /// Takes over a changed model, as a step that can be undone.
    fn commit(&mut self, model: Model, field: SharedString, cx: &mut Context<Self>) {
        if model == *self.model {
            return cx.notify();
        }
        let old = std::mem::replace(&mut self.model, Arc::new(model));
        if field != self.last_field || self.undo.is_empty() || field.is_empty() {
            self.undo.push(old);
            if self.undo.len() > UNDO {
                self.undo.remove(0);
            }
        }
        self.redo.clear();
        self.last_field = field;
        self.show(cx);
        self.touched(cx);
    }

    /// Changes the model other than by the fields of a table.
    pub fn change(
        &mut self,
        change: impl FnOnce(&mut Model) -> Result<(), String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        self.settle(cx);
        let mut model = (*self.model).clone();
        change(&mut model)?;
        self.commit(model, SharedString::default(), cx);
        self.reopen(window, cx);
        Ok(())
    }

    /// Shows the fields as they are in the model now.
    fn reopen(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(editing) = &mut self.editing else {
            return;
        };
        let table = editing.table.clone();
        let Some(design) = self.model.design(&table) else {
            self.editing = None;
            return cx.notify();
        };
        editing.base = self.model.clone();
        editing.opened = table;
        editing.problems.clear();
        let known = Arc::new(self.model.catalog.clone());
        let form = editing.sheet.read(cx).form.clone();
        form.update(cx, |form, cx| {
            form.model.design = design;
            form.model.known = known;
            let rows = form.model.rows(form.model.page).len();
            form.model.selected = form.model.selected.min(rows.saturating_sub(1));
            form.refresh(window, cx);
        });
        cx.notify();
    }

    pub fn step(&mut self, back: bool, window: &mut Window, cx: &mut Context<Self>) {
        self.settle(cx);
        let (from, to) = match back {
            true => (&mut self.undo, &mut self.redo),
            false => (&mut self.redo, &mut self.undo),
        };
        let Some(model) = from.pop() else {
            return;
        };
        to.push(std::mem::replace(&mut self.model, model));
        self.last_field = SharedString::default();
        // A table may have its old name again.
        if let Some(editing) = &mut self.editing
            && self.model.catalog.relation(&editing.table).is_none()
        {
            let before = to.last().map(|model| &model.renames.objects);
            let first = before.and_then(|all| {
                let known = all.iter().find(|(_, now)| *now == editing.table);
                known.map(|(old, _)| old.name.clone())
            });
            let names = self.model.renames.objects.iter();
            let first = first.unwrap_or_else(|| editing.table.clone());
            let now = names.clone().find(|(old, _)| old.name == first);
            let now = now.map_or(first, |(_, now)| now.clone());
            if self.model.catalog.relation(&now).is_some() {
                self.view
                    .update(cx, |view, _| view.rename(&editing.table, &now));
                editing.table = now;
            }
        }
        self.reopen(window, cx);
        self.show(cx);
        self.touched(cx);
    }

    fn show(&self, cx: &mut Context<Self>) {
        let (graph, look) = (graph_of(&self.model), self.model.look.clone());
        self.view
            .update(cx, |view, cx| view.show_state(graph, look, cx));
    }

    /// Something that is worth keeping is different.
    pub(super) fn touched(&mut self, cx: &mut Context<Self>) {
        self.write(cx);
        cx.emit(DocumentEvent::Changed);
        cx.notify();
    }

    /// Works out the text, and what is wrong with the model.
    fn write(&mut self, cx: &mut Context<Self>) {
        let (model, link) = (self.model.clone(), self.file.clone());
        let pause = cx.background_executor().timer(PAUSE);
        self.writing = Some(cx.spawn(async move |this, cx| {
            pause.await;
            let of = model.clone();
            let work = cx.background_spawn(async move {
                let text = of.to_text();
                let is_unsaved = link.is_some_and(|link| link.hash != files::hash(&text));
                (Arc::from(text), is_unsaved, of.problems())
            });
            let (text, is_unsaved, problems) = work.await;
            let _ = this.update(cx, |this, cx| {
                this.writing = None;
                this.text = Some((model, text));
                this.problems = problems;
                if this.is_unsaved != is_unsaved {
                    this.is_unsaved = is_unsaved;
                    cx.emit(DocumentEvent::Changed);
                }
                cx.notify();
            });
        }));
    }

    // --- The diagram ---

    fn on_view(
        &mut self,
        _: &Entity<DiagramView>,
        event: &DiagramEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match event {
            DiagramEvent::Changed => self.look_changed(cx),
            DiagramEvent::Open(_) => {
                if let Some(editing) = &self.editing {
                    focus_name(&editing.sheet, window, cx);
                }
            }
            DiagramEvent::Draw { from, to } => {
                let (from, to) = (from.clone(), to.clone());
                let made = self.change(
                    |model| {
                        let to = (&to.0, to.1.as_deref());
                        let from = (&from.0, Some(from.1.as_str()));
                        // Drawn the other way round, it means the same.
                        model.relate(from, to).or_else(|error| {
                            let turned = to.1.map(|column| (to.0, Some(column)));
                            match turned {
                                Some(turned) => model.relate(turned, from).map_err(|_| error),
                                None => Err(error),
                            }
                        })
                    },
                    window,
                    cx,
                );
                if let Err(error) = made {
                    notices::info("No relation was added", error, cx);
                }
            }
            DiagramEvent::Remove(tables) => self.remove(tables.clone(), window, cx),
            DiagramEvent::RemoveLink(link) => self.remove_link(link, window, cx),
        }
    }

    /// Tables were moved or colored. Where new ones were put is no change of
    /// the user.
    fn look_changed(&mut self, cx: &mut Context<Self>) {
        let look = plain(self.view.read(cx).look().clone());
        let old = &self.model.look;
        if look == *old {
            return;
        }
        let is_moved = look.detail == old.detail
            && (look.colors != old.colors
                || old
                    .spots()
                    .iter()
                    .any(|(table, spot)| look.spots().get(table) != Some(spot)));
        let model = Model {
            look,
            ..(*self.model).clone()
        };
        if is_moved {
            return self.commit(model, SharedString::default(), cx);
        }
        self.model = Arc::new(model);
        self.touched(cx);
    }

    fn follow_selection(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let selected = self.view.read(cx).selected();
        let one = match selected.len() {
            1 => selected.first().cloned(),
            _ => None,
        };
        let shown = self.editing.as_ref().map(|editing| &editing.table);
        if shown == one.as_ref() || self.compare.is_some() {
            return;
        }
        self.settle(cx);
        if let Some(editing) = self.editing.take()
            && let Some(problem) = editing.problems.first()
        {
            let title = format!("The last change of {} was left out", editing.table.name);
            notices::info(title, problem.clone(), cx);
        }
        if let Some(table) = one {
            self.edit(&table, window, cx);
        }
        cx.notify();
    }

    /// Shows the fields of a table.
    fn edit(&mut self, table: &ObjectName, window: &mut Window, cx: &mut Context<Self>) {
        let (Some(design), Some(ddl)) = (self.model.design(table), self.model.ddl()) else {
            return;
        };
        let model = table::Model {
            connection: None,
            dialect: self.model.dialect(),
            design,
            ddl,
            known: Arc::new(self.model.catalog.clone()),
            major: u32::MAX,
            page: Page::Columns,
            selected: 0,
        };
        let sheet = cx.new(|cx| Sheet::new(model, window, cx));
        let form = sheet.read(cx).form.clone();
        let changes = cx.subscribe(&form, |this, _, event: &FormChanged, cx| {
            this.on_field(&event.0, cx);
        });
        self.editing = Some(Editing {
            opened: table.clone(),
            base: self.model.clone(),
            table: table.clone(),
            sheet,
            problems: Vec::new(),
            _changes: changes,
        });
        cx.notify();
    }

    pub fn add_table(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.settle(cx);
        let near = self.editing.as_ref().map(|editing| &editing.table.schema);
        let first = self
            .model
            .catalog
            .schemas
            .first()
            .map(|schema| &schema.name);
        let schema = near.or(first).cloned().unwrap_or_else(|| "public".into());
        let design = self.model.draft(&schema);
        let name = design.name.clone();
        let made = self.change(
            |model| {
                let changed = model.changed(None, &design);
                *model = changed.map_err(|problems| join(&problems))?;
                Ok(())
            },
            window,
            cx,
        );
        if let Err(error) = made {
            return notices::error("No table was added", error, cx);
        }
        self.compare = None;
        self.view.update(cx, |view, cx| view.reveal(&name, cx));
        self.editing = None;
        self.edit(&name, window, cx);
        // Its name comes first.
        if let Some(editing) = &self.editing {
            focus_name(&editing.sheet, window, cx);
        }
    }

    fn remove(&mut self, tables: Vec<ObjectName>, window: &mut Window, cx: &mut Context<Self>) {
        let tables: BTreeSet<ObjectName> = tables.into_iter().collect();
        let _ = self.change(
            |model| {
                model.remove(&tables);
                Ok(())
            },
            window,
            cx,
        );
    }

    fn remove_link(&mut self, link: &Link, window: &mut Window, cx: &mut Context<Self>) {
        let tables = &self.view.read(cx).graph().tables;
        let (from, to) = (tables[link.from].name.clone(), tables[link.to].name.clone());
        let _ = self.change(
            |model| {
                let table = model.catalog.relation(&from);
                let mut keys = table.into_iter().flat_map(|table| &table.foreign_keys);
                let key = keys.find(|key| {
                    key.name == link.name && key.columns == link.columns && key.references == to
                });
                if let Some(key) = key.cloned() {
                    model.unrelate(&from, &key);
                }
                Ok(())
            },
            window,
            cx,
        );
    }

    // --- Databases ---

    /// Puts tables of a database into the model.
    fn add_from(
        &mut self,
        connection: Uuid,
        what: What,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if driver_of(connection, cx).as_ref() != Some(&self.model.driver) {
            let name = driver::by_id(&self.model.driver).map_or("", |driver| driver.name());
            let text = format!("This model has tables for {name}.");
            return notices::info("This is from another kind of database", text, cx);
        }
        self.reading = Some(cx.spawn_in(window, async move |this, cx| {
            let found = read(connection, what, cx).await;
            let _ = this.update_in(cx, |this, window, cx| {
                this.reading = None;
                match found {
                    Ok((catalog, tables)) => {
                        let first = tables.first().cloned();
                        let _ = this.change(
                            |model| {
                                model.take(&catalog, &tables);
                                Ok(())
                            },
                            window,
                            cx,
                        );
                        if let Some(table) = first {
                            this.view.update(cx, |view, cx| view.reveal(&table, cx));
                        }
                    }
                    Err(error) => notices::error("The tables can't be read", error, cx),
                }
                cx.notify();
            });
        }));
        cx.notify();
    }

    fn take(&mut self, dragged: &DraggedObject, window: &mut Window, cx: &mut Context<Self>) {
        use otterbase_core::catalog::ObjectKind;
        let object = &dragged.object;
        let what = match object.kind {
            ObjectKind::Relation(_) | ObjectKind::Column => {
                What::Tables(BTreeSet::from([object.name.clone()]))
            }
            ObjectKind::Schema => What::Schema(object.name.schema.clone()),
            _ => return,
        };
        self.add_from(dragged.connection, what, window, cx);
    }

    /// Those with tables like the ones of the model.
    fn connections(&self, cx: &App) -> Vec<(Uuid, SharedString)> {
        let connections = State::global(cx).connections.read(cx);
        let own = connections
            .profiles()
            .filter(|profile| profile.params.driver == self.model.driver);
        own.map(|profile| (profile.id, profile.name.clone().into()))
            .collect()
    }

    pub fn compare_with(&mut self, connection: Uuid, window: &mut Window, cx: &mut Context<Self>) {
        self.settle(cx);
        self.connection = Some(connection);
        let document = cx.weak_entity();
        let compare = cx.new(|cx| Compare::new(document, connection, window, cx));
        cx.observe(&compare, |_, _, cx| cx.notify()).detach();
        self.compare = Some(compare);
        self.touched(cx);
    }

    pub(super) fn end_compare(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.compare = None;
        self.follow_selection(window, cx);
        self.view.focus_handle(cx).focus(window, cx);
        cx.notify();
    }

    fn choose_tables(&mut self, connection: Uuid, window: &mut Window, cx: &mut Context<Self>) {
        let this = cx.weak_entity();
        let connections = State::global(cx).connections.clone();
        connections.update(cx, |connections, cx| drop(connections.open(connection, cx)));
        let graph = self.view.read(cx).graph().clone();
        let done = move |tables, window: &mut Window, cx: &mut App| {
            let _ = this.update(cx, |this, cx| {
                this.add_from(connection, What::Tables(tables), window, cx);
            });
        };
        picker::choose(connection, &graph, done, window, cx);
    }

    /// Everything that a new database needs.
    pub fn open_script(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.settle(cx);
        let Some(script) = self.model.script() else {
            return;
        };
        let connection = self.connection;
        window.defer(cx, move |window, cx| {
            query::open(&script.to_string(), connection, window, cx);
        });
    }

    fn add_schema(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let this = cx.weak_entity();
        let done = move |name: String, window: &mut Window, cx: &mut App| {
            let _ = this.update(cx, |this, cx| {
                let _ = this.change(
                    |model| {
                        model.add_schema(&name);
                        Ok(())
                    },
                    window,
                    cx,
                );
            });
        };
        window.defer(cx, move |window, cx| {
            ui::ask_text("Name of the new schema", "", "Add", done, window, cx);
        });
    }

    fn rename(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let this = cx.weak_entity();
        let done = move |name: String, _: &mut Window, cx: &mut App| {
            let _ = this.update(cx, |this, cx| {
                this.name = Some(name);
                this.touched(cx);
            });
        };
        let name = self.plain_title();
        window.defer(cx, move |window, cx| {
            ui::ask_text("Name of the model", &name, "Rename", done, window, cx);
        });
    }

    fn save_picture(&mut self, format: Format, cx: &mut Context<Self>) {
        let view = self.view.read(cx);
        let (drawing, colors) = (view.drawing().clone(), view.file_colors(cx));
        export::save_file(drawing, self.plain_title().into(), colors, format, cx);
    }

    // --- What it looks like ---

    fn toolbar(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let [detail, search] = self.view.update(cx, |view, cx| view.controls(cx));
        let is_empty = self.model.tables().next().is_none();
        let this = cx.weak_entity();
        let (own, compared) = (self.connections(cx), this.clone());
        let tool = |id: &'static str, icon, command: &'static str, title: &'static str| {
            ui::icon_button(id, icon, title, cx)
                .tooltip(commands::with_shortcut(title, command, cx))
        };
        let undo = tool("undo", IconName::Undo2, "model.undo", "Undo");
        let redo = tool("redo", IconName::Redo2, "model.redo", "Redo");
        ui::bar()
            .flex_wrap()
            .py(ui::size(8.))
            .child(
                div()
                    .min_w_0()
                    .truncate()
                    .part_title()
                    .child(self.plain_title()),
            )
            .when(
                self.is_unsaved || (self.file.is_none() && !is_empty),
                |bar| bar.child(ui::tag("Not saved", ui::Tone::Key, cx).flex_shrink_0()),
            )
            .when(self.reading.is_some(), |bar| {
                bar.child(Spinner::new().small())
            })
            .child(ui::gap())
            .child(
                undo.disabled(self.undo.is_empty() && self.applying.is_none())
                    .on_click(cx.listener(|this, _, window, cx| this.step(true, window, cx))),
            )
            .child(
                redo.disabled(self.redo.is_empty())
                    .on_click(cx.listener(|this, _, window, cx| this.step(false, window, cx))),
            )
            // There is nothing to look at, or to do something with.
            .when(!is_empty, |bar| bar.child(detail).child(search))
            .child(
                ui::plain_button("new-table", "New table")
                    .icon(IconName::Plus)
                    .on_click(cx.listener(|this, _, window, cx| this.add_table(window, cx))),
            )
            .when(!is_empty, |bar| {
                bar.child(
                    ui::plain_button("compare", "Compare")
                        .tooltip("Compare with a database, and bring either up to date")
                        .dropdown_menu(move |menu, _, _| {
                            pick_connection(&compared, &own, menu, Self::compare_with)
                        }),
                )
            })
            .child(menus::more_button(
                "more",
                move |_, cx| {
                    let entries = this.update(cx, |this, cx| this.more(cx));
                    entries.unwrap_or_default()
                },
                cx,
            ))
            .when(!is_empty, |bar| {
                bar.child(
                    ui::primary_button("create-sql", "Create SQL")
                        .tooltip("The script that makes all of this in an empty database")
                        .on_click(cx.listener(|this, _, window, cx| this.open_script(window, cx))),
                )
            })
    }

    /// What the “…” of the bar has.
    pub(super) fn more(&self, cx: &mut Context<Self>) -> Vec<Entry> {
        let (this, own) = (cx.weak_entity(), self.connections(cx));
        let entry = |title, group, act: fn(&mut Self, &mut Window, &mut Context<Self>)| {
            let this = this.clone();
            Entry::new(title, group, move |window, cx| {
                let _ = this.update(cx, |this, cx| act(this, window, cx));
            })
        };
        let has_file = self.file.is_some();
        let is_empty = self.model.tables().next().is_none();
        let mut entries = Vec::new();
        if !has_file || self.is_unsaved || self.applying.is_some() {
            entries.push(entry("Save", "1 file", Self::save_file).keys_of("model.save"));
        }
        if has_file {
            entries.push(entry("Save as…", "1 file", Self::save_file_as).keys_of("model.save_as"));
        } else {
            entries.push(entry("Rename…", "1 file", Self::rename));
        }
        if !own.is_empty() {
            let from = this.clone();
            entries.push(Entry::list(
                "Add tables from a database",
                "2 tables",
                move |menu, _, _| pick_connection(&from, &own, menu, Self::choose_tables),
            ));
        }
        entries.push(entry("Add a schema…", "2 tables", Self::add_schema));
        // Types mean something else elsewhere.
        let kinds: Vec<_> = drivers().map(|d| (d.id(), d.name())).collect();
        if is_empty && kinds.len() > 1 {
            let (this, current) = (this.clone(), self.model.driver.clone());
            entries.push(Entry::list(
                "Kind of database",
                "2 tables",
                move |menu, _, _| {
                    kinds.iter().fold(menu, |menu, (id, name)| {
                        let (this, id) = (this.clone(), *id);
                        let item = PopupMenuItem::new(*name).checked(current == id);
                        menu.item(item.on_click(move |_, window, cx| {
                            let _ = this.update(cx, |this, cx| {
                                let set = |model: &mut Model| {
                                    model.driver = id.to_owned();
                                    Ok(())
                                };
                                let _ = this.change(set, window, cx);
                            });
                        }))
                    })
                },
            ));
        }
        if !is_empty {
            entries.push(entry(
                "Arrange all tables again",
                "2 tables",
                |this, window, cx| {
                    this.view
                        .update(cx, |view, cx| view.ask_to_arrange(window, cx));
                },
            ));
            entries.push(entry("Save as SVG…", "3 picture", |this, _, cx| {
                this.save_picture(Format::Svg, cx);
            }));
            entries.push(entry("Save as PNG…", "3 picture", |this, _, cx| {
                this.save_picture(Format::Png, cx);
            }));
        }
        entries
    }

    fn strip(&self, texts: Vec<SharedString>, cx: &App) -> Option<impl IntoElement + use<>> {
        let first = texts.first()?.clone();
        let more = match texts.len() {
            1 => String::new(),
            count => format!(" And {} more.", count - 1),
        };
        let note = ui::note(NoteKind::Warning, format!("{first}{more}"), cx);
        Some(
            div()
                .id("problems")
                .flex_shrink_0()
                .px(ui::size(12.))
                .py(ui::size(8.))
                .child(note),
        )
    }

    fn fields(&self, cx: &mut Context<Self>) -> Option<impl IntoElement + use<>> {
        let editing = self.editing.as_ref()?;
        let tabs = editing.sheet.update(cx, Sheet::tabs);
        let bar = ui::bar()
            .gap(ui::size(12.))
            .child(
                div()
                    .max_w(px(260.))
                    .truncate()
                    .part_title()
                    .child(editing.table.name.clone()),
            )
            .child(tabs);
        Some(
            v_flex()
                .size_full()
                .on_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| {
                    if event.keystroke.key == "escape" {
                        this.view.focus_handle(cx).focus(window, cx);
                    }
                }))
                .child(bar)
                .children(self.strip(editing.problems.clone(), cx))
                .child(div().flex_1().min_h_0().child(editing.sheet.clone())),
        )
    }
}

/// To the name of a table, once the diagram has had the focus.
fn focus_name(sheet: &Entity<Sheet>, window: &mut Window, cx: &mut App) {
    let form = sheet.read(cx).form.clone();
    window.defer(cx, move |window, cx| {
        window.defer(cx, move |window, cx| {
            form.update(cx, |form, cx| {
                form.model.page = Page::Table;
                form.refresh(window, cx);
                form.focus_first(window, cx);
            });
        });
    });
}

/// `base` with a table as it was designed, and with the look of now.
fn typed(
    base: &Model,
    opened: &ObjectName,
    design: &TableDesign,
    table: &ObjectName,
    look: &Look,
) -> Result<Model, Vec<SharedString>> {
    let changed = base.changed(Some(opened), design);
    let mut model = changed.map_err(|problems| {
        let texts = problems.iter().map(|problem| problem.to_string().into());
        texts.collect::<Vec<_>>()
    })?;
    model.look = look.clone();
    if *table != design.name {
        model.look.rename(table, &design.name);
    }
    Ok(model)
}

fn join(problems: &[otterbase_core::ddl::Problem]) -> String {
    let lines: Vec<String> = problems.iter().map(ToString::to_string).collect();
    lines.join("\n")
}

/// A menu of connections.
fn pick_connection(
    this: &WeakEntity<ModelDocument>,
    all: &[(Uuid, SharedString)],
    menu: PopupMenu,
    act: fn(&mut ModelDocument, Uuid, &mut Window, &mut Context<ModelDocument>),
) -> PopupMenu {
    if all.is_empty() {
        let none = PopupMenuItem::new("There is no connection to such a database");
        return menu.item(none.disabled(true));
    }
    all.iter().fold(menu, |menu, (id, name)| {
        let (this, id) = (this.clone(), *id);
        menu.item(
            PopupMenuItem::new(name.clone()).on_click(move |_, window, cx| {
                let _ = this.update(cx, |this, cx| act(this, id, window, cx));
            }),
        )
    })
}

/// What can be done with what is under the pointer.
pub(super) fn target_entries(this: &WeakEntity<ModelDocument>, target: &Target) -> Vec<Entry> {
    type Act = Box<dyn Fn(&mut ModelDocument, &mut Window, &mut Context<ModelDocument>)>;
    let entry = |title: &'static str, group, act: Act| {
        let this = this.clone();
        Entry::new(title, group, move |window, cx| {
            let _ = this.update(cx, |this, cx| act(this, window, cx));
        })
    };
    vec![match target {
        Target::Nothing => entry(
            "Add a table",
            "1 tables",
            Box::new(ModelDocument::add_table),
        ),
        Target::Link(link) => {
            let link = link.clone();
            entry(
                "Remove this relation",
                "2 remove",
                Box::new(move |this, window, cx| this.remove_link(&link, window, cx)),
            )
        }
        Target::Tables(_, all) => {
            let all = all.clone();
            let title = match all.len() {
                1 => "Remove this table",
                _ => "Remove these tables",
            };
            entry(
                title,
                "2 remove",
                Box::new(move |this, window, cx| this.remove(all.clone(), window, cx)),
            )
        }
    }]
}

impl Focusable for ModelDocument {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        match self.compare.is_none() && self.view.read(cx).is_drawn() {
            true => self.view.focus_handle(cx),
            false => self.focus.clone(),
        }
    }
}

impl Render for ModelDocument {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let context = format!("{CONTEXT} {TAB}");
        let view = v_flex()
            .size_full()
            .key_context(context.as_str())
            .track_focus(&self.focus);
        if let Some((error, _)) = &self.broken {
            return view.child(ui::banner(error.clone(), true, cx));
        }
        if let Some(compare) = &self.compare {
            return view.child(compare.clone());
        }
        let view = view
            .drag_over::<DraggedObject>(|this, _, _, cx| this.bg(cx.theme().drop_target))
            .on_drop(cx.listener(|this, dragged: &DraggedObject, window, cx| {
                this.take(dragged, window, cx);
            }))
            .child(self.toolbar(cx));
        if self.model.tables().next().is_none() {
            let can_drag = self
                .connections(cx)
                .iter()
                .any(|(id, _)| can_model(*id, cx));
            let text = match can_drag {
                true => "Add tables here, or drag them from the tree.",
                false => "Add the first one, and relations by drawing lines between columns.",
            };
            return view.child(
                ui::empty(Scene::Float, "There are no tables in this model yet", text).child(
                    ui::primary_button("add", "Add a table")
                        .on_click(cx.listener(|this, _, window, cx| this.add_table(window, cx))),
                ),
            );
        }
        if self.focus.is_focused(window) && self.view.read(cx).is_drawn() {
            let focus = self.view.focus_handle(cx);
            window.defer(cx, move |window, cx| focus.focus(window, cx));
        }
        let problems = self.problems.iter().map(|text| text.clone().into());
        let strip = self.strip(problems.collect(), cx);
        let diagram = div().size_full().child(self.view.clone());
        let fields = self.fields(cx);
        view.children(strip).child(
            div().flex_1().min_h_0().child(match fields {
                None => diagram.into_any_element(),
                Some(fields) => v_resizable("model-panels")
                    .child(resizable_panel().child(diagram))
                    .child(resizable_panel().size(px(300.)).child(fields))
                    .into_any_element(),
            }),
        )
    }
}
