//! Runs a function or procedure, after asking for its arguments.

use gpui_kit::{
    component::{
        WindowExt as _,
        input::{Editor, EditorState},
        v_flex,
    },
    prelude::*,
    *,
};
use otterbase_core::{
    Dialect,
    catalog::{Introspect, ObjectKind, ObjectName, ObjectRef, RoutineKind},
    ddl::{Argument, ArgumentMode},
};
use uuid::Uuid;

use super::form::{Field, Form, FormChanged};
use crate::{
    features::query,
    state::{State, notices},
    ui,
};

pub fn can_run(kind: ObjectKind) -> bool {
    matches!(
        kind,
        ObjectKind::Routine(RoutineKind::Function | RoutineKind::Procedure)
    )
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum How {
    /// Text, whatever is in it.
    #[default]
    Value,
    Null,
    /// Left out, so that the function uses its own.
    Default,
    /// SQL to work out first.
    Sql,
}

#[derive(Default)]
struct Given {
    argument: Argument,
    text: String,
    how: How,
}

pub struct Call {
    dialect: &'static dyn Dialect,
    name: String,
    is_procedure: bool,
    /// Values are cast to their type, arguments have names, and functions can
    /// return tables. Otherwise what a procedure gives back goes into
    /// variables.
    is_rich: bool,
    given: Vec<Given>,
}

impl Call {
    pub fn is_procedure(&self) -> bool {
        self.is_procedure
    }

    pub fn sql(&self) -> String {
        if !self.is_rich {
            return self.plain_sql();
        }
        let mut arguments = Vec::new();
        // After one is left out, the others need their names.
        let mut skipped = false;
        for given in &self.given {
            let argument = &given.argument;
            let value = match given.how {
                How::Default => {
                    skipped = true;
                    continue;
                }
                How::Null => format!("NULL::{}", argument.type_name),
                How::Sql => given.text.trim().to_owned(),
                How::Value => {
                    let text = self.dialect.quote_literal(&given.text);
                    format!("{text}::{}", argument.type_name)
                }
            };
            let value = match argument.mode {
                ArgumentMode::Variadic => format!("VARIADIC {value}"),
                _ => value,
            };
            arguments.push(match (&argument.name, skipped) {
                (Some(name), true) => format!("{} => {value}", self.dialect.identifier(name)),
                _ => value,
            });
        }
        let arguments = arguments.join(", ");
        match self.is_procedure {
            true => format!("CALL {}({arguments});", self.name),
            false => format!("SELECT * FROM {}({arguments});", self.name),
        }
    }
}

impl Call {
    fn plain_sql(&self) -> String {
        let (mut before, mut names, mut arguments) = (String::new(), Vec::new(), Vec::new());
        for (ix, given) in self.given.iter().enumerate() {
            let value = match given.how {
                How::Null | How::Default => "NULL".to_owned(),
                How::Sql => given.text.trim().to_owned(),
                How::Value => self.dialect.quote_literal(&given.text),
            };
            let mode = given.argument.mode;
            if !matches!(mode, ArgumentMode::Out | ArgumentMode::InOut) {
                arguments.push(value);
                continue;
            }
            let name = given.argument.name.clone();
            let name = name.unwrap_or(format!("argument {}", ix + 1));
            let name = format!("@{}", self.dialect.quote_identifier(&name));
            if mode == ArgumentMode::InOut {
                before += &format!("SET {name} = {value};\n");
            }
            arguments.push(name.clone());
            names.push(name);
        }
        let arguments = arguments.join(", ");
        if !self.is_procedure {
            return format!("SELECT {}({arguments});", self.name);
        }
        let call = format!("{before}CALL {}({arguments});", self.name);
        match names.is_empty() {
            true => call,
            false => format!("{call}\nSELECT {};", names.join(", ")),
        }
    }
}

fn fields(call: &Call) -> Vec<Field<Call>> {
    let mut fields = Vec::new();
    for (ix, given) in call.given.iter().enumerate() {
        let argument = &given.argument;
        if !call.is_rich && argument.mode == ArgumentMode::Out {
            continue;
        }
        let name = argument
            .name
            .clone()
            .unwrap_or(format!("Argument {}", ix + 1));
        let has_default = argument.default.is_some();
        let text = Field::text(
            format!("argument {ix}"),
            name,
            move |call: &Call| call.given[ix].text.clone(),
            move |call, text| {
                let given = &mut call.given[ix];
                given.text = text;
                // Whoever writes something wants it to be used.
                if matches!(given.how, How::Null | How::Default) {
                    given.how = How::Value;
                }
            },
        )
        .mono();
        let how = Field::choice(
            format!("how {ix}"),
            "How to use it",
            move |call: &Call| {
                let default = call.given[ix].argument.default.clone();
                let mut all = vec![
                    ("value".into(), "Value".into()),
                    ("sql".into(), "SQL".into()),
                    ("null".into(), "NULL".into()),
                ];
                if has_default {
                    let default = default.unwrap_or_default();
                    all.push(("default".into(), format!("Default: {default}").into()));
                }
                all
            },
            move |call| {
                match call.given[ix].how {
                    How::Value => "value",
                    How::Null => "null",
                    How::Default => "default",
                    How::Sql => "sql",
                }
                .into()
            },
            move |call, how| {
                call.given[ix].how = match how.as_str() {
                    "null" => How::Null,
                    "default" => How::Default,
                    "sql" => How::Sql,
                    _ => How::Value,
                };
            },
        )
        .beside();
        fields.push(text);
        fields.push(how);
        fields.push(Field::note(
            format!("type {ix}"),
            argument.type_name.clone(),
        ));
    }
    if fields.is_empty() {
        fields.push(Field::note("none", "It takes no arguments."));
    }
    fields
}

/// What [`load`] found.
pub enum Loaded {
    Call(Call),
    /// Only a trigger can call it.
    Trigger,
}

/// Reads the arguments of a routine and passes them on. Says why if that
/// doesn't work.
pub fn load(
    connection: Uuid,
    object: ObjectRef,
    window: &mut Window,
    cx: &mut App,
    done: impl FnOnce(Loaded, &mut Window, &mut App) + 'static,
) {
    let connections = State::global(cx).connections.read(cx);
    let Some(open) = connections.connection(connection) else {
        return;
    };
    let Some(ddl) = super::writer(connection, cx) else {
        return;
    };
    let dialect = open.dialect();
    let pending = open.introspect(Introspect::object(&object));
    window
        .spawn(cx, async move |cx| {
            let result = pending.recv().await;
            let _ = cx.update(|window, cx| match result {
                Ok(Ok(catalog)) => {
                    let schema = catalog.schema(&object.name.schema);
                    let signature = object.detail.as_deref().unwrap_or_default();
                    let routine =
                        schema.and_then(|s| s.routine(object.kind, &object.name.name, signature));
                    let header = routine
                        .and_then(|routine| routine.definition.as_deref())
                        .and_then(|sql| ddl.routine_header(sql));
                    let Some(header) = header else {
                        return notices::error("Nothing to run", "It isn't there any longer.", cx);
                    };
                    if routine.is_some_and(|r| r.returns.as_deref() == Some("trigger")) {
                        return done(Loaded::Trigger, window, cx);
                    }
                    let name: &ObjectName = &object.name;
                    let arguments = header.arguments.into_iter();
                    let is_procedure = header.is_procedure;
                    let given = arguments.filter_map(|argument| {
                        let how = match (argument.mode, argument.default.is_some()) {
                            // A procedure wants something in their place.
                            (ArgumentMode::Out, _) if is_procedure => How::Null,
                            (ArgumentMode::Out | ArgumentMode::Table, _) => return None,
                            (_, true) => How::Default,
                            _ => How::Value,
                        };
                        Some(Given {
                            argument,
                            text: String::new(),
                            how,
                        })
                    });
                    let call = Call {
                        dialect,
                        name: ddl.name(name),
                        is_procedure,
                        is_rich: ddl.features().trigger_functions,
                        given: given.collect(),
                    };
                    done(Loaded::Call(call), window, cx);
                }
                Ok(Err(error)) => notices::error("The arguments can't be read", error.message, cx),
                Err(_) => {}
            });
        })
        .detach();
}

/// Reads the arguments, asks for their values, and runs the call in a query.
pub fn open(connection: Uuid, object: ObjectRef, window: &mut Window, cx: &mut App) {
    let name = object.name.to_string();
    load(
        connection,
        object,
        window,
        cx,
        move |loaded, window, cx| match loaded {
            Loaded::Call(call) => show(connection, call, name, window, cx),
            Loaded::Trigger => {
                let text = "Only the triggers of a table can call this function.";
                notices::info("This can't be run by hand", text, cx);
            }
        },
    );
}

/// Asks for the arguments of a call, with the SQL that comes of them below.
#[derive(Clone)]
pub struct Arguments {
    form: Entity<Form<Call>>,
    sql: Entity<EditorState>,
}

impl Arguments {
    pub fn new(call: Call, window: &mut Window, cx: &mut App) -> Self {
        let sql = cx.new(|cx| {
            EditorState::new(window, cx)
                .language("sql")
                .line_number(false)
                .default_value(call.sql())
        });
        let form = cx.new(|cx| Form::new(call, fields, window, cx));
        let shown = sql.clone();
        window
            .subscribe(&form, cx, move |form, _: &FormChanged, window, cx| {
                let text = form.read(cx).model.sql();
                shown.update(cx, |sql, cx| sql.set_value(text, window, cx));
            })
            .detach();
        Self { form, sql }
    }

    pub fn sql(&self, cx: &App) -> String {
        self.form.read(cx).model.sql()
    }

    pub fn focus(&self, window: &mut Window, cx: &mut App) {
        self.form
            .update(cx, |form, cx| form.focus_first(window, cx));
    }

    pub fn view(&self, cx: &App) -> Div {
        v_flex()
            .gap_3()
            .child(
                div()
                    .id("arguments")
                    .max_h(px(380.))
                    .overflow_y_scroll()
                    .child(self.form.clone()),
            )
            .child(
                super::pane::frame(cx).h(px(90.)).child(
                    Editor::new(&self.sql)
                        .readonly(true)
                        .bordered(false)
                        .h(relative(1.))
                        .aria_label("SQL"),
                ),
            )
    }
}

fn show(connection: Uuid, call: Call, name: String, window: &mut Window, cx: &mut App) {
    let arguments = Arguments::new(call, window, cx);
    let title = SharedString::from(format!("Run {name}"));
    let asked = arguments.clone();
    window.open_dialog(cx, move |dialog, _, cx| {
        let run = arguments.clone();
        dialog
            .title(title.clone())
            .w(px(600.))
            .child(arguments.view(cx))
            .footer(ui::dialog_footer("Run"))
            .on_ok(move |_, window, cx| {
                let sql = run.sql(cx);
                window.defer(cx, move |window, cx| {
                    // There it asks where that is needed, and shows the rows.
                    let editor = query::open(&sql, Some(connection), window, cx);
                    editor.update(cx, query::QueryEditor::run);
                });
                true
            })
    });
    asked.focus(window, cx);
    ui::hold_focus(window, cx);
}

#[cfg(test)]
mod tests {
    use otterbase_core::{
        ddl::{Argument, ArgumentMode},
        driver,
    };

    use super::{Call, Given, How};

    #[test]
    fn calls_are_written() {
        let given = |name: &str, how, text: &str| Given {
            argument: Argument {
                name: Some(name.into()).filter(|name: &String| !name.is_empty()),
                type_name: "text".into(),
                ..Argument::default()
            },
            text: text.into(),
            how,
        };
        let mut call = Call {
            dialect: driver::by_id("postgres").unwrap().dialect(),
            name: "shop.f".into(),
            is_procedure: false,
            is_rich: true,
            given: vec![
                given("", How::Value, "it's"),
                given("b", How::Default, ""),
                given("My c", How::Sql, " now() "),
                given("d", How::Null, "x"),
            ],
        };
        assert_eq!(
            call.sql(),
            "SELECT * FROM shop.f('it''s'::text, \"My c\" => now(), d => NULL::text);"
        );
        call.given.clear();
        call.is_procedure = true;
        assert_eq!(call.sql(), "CALL shop.f();");

        let mut call = Call {
            dialect: driver::by_id("mysql").unwrap().dialect(),
            name: "`shop`.`f`".into(),
            is_procedure: false,
            is_rich: false,
            given: vec![given("a", How::Value, "it's"), given("b", How::Null, "")],
        };
        assert_eq!(call.sql(), "SELECT `shop`.`f`('it''s', NULL);");
        call.is_procedure = true;
        call.given[0].argument.mode = ArgumentMode::InOut;
        call.given[1].argument.mode = ArgumentMode::Out;
        assert_eq!(
            call.sql(),
            "SET @`a` = 'it''s';\nCALL `shop`.`f`(@`a`, @`b`);\nSELECT @`a`, @`b`;"
        );
    }
}
