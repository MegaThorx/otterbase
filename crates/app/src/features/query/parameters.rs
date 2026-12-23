//! Asks for the values of parameters before a run.

use std::collections::BTreeMap;

use async_channel::{Receiver, bounded};
use gpui_kit::{
    component::{
        ActiveTheme as _, WindowExt as _,
        button::Button,
        h_flex,
        input::{Input, InputState},
        menu::{DropdownMenu as _, PopupMenuItem},
        v_flex,
    },
    prelude::*,
    *,
};
use otterbase_core::{
    Dialect,
    sql::params::{Parameter, Value},
};

use crate::ui;

/// The last values, by the name of the parameter.
pub type Values = BTreeMap<String, Value>;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    Text,
    Number,
    True,
    False,
    Null,
    Sql,
}

impl Kind {
    const ALL: [Self; 6] = [
        Self::Text,
        Self::Number,
        Self::True,
        Self::False,
        Self::Null,
        Self::Sql,
    ];

    fn label(self) -> &'static str {
        match self {
            Self::Text => "Text",
            Self::Number => "Number",
            Self::True => "True",
            Self::False => "False",
            Self::Null => "NULL",
            Self::Sql => "SQL as is",
        }
    }

    fn has_text(self) -> bool {
        matches!(self, Self::Text | Self::Number | Self::Sql)
    }
}

struct Row {
    parameter: Parameter,
    kind: Kind,
    input: Entity<InputState>,
}

struct Form {
    rows: Vec<Row>,
    error: Option<SharedString>,
    dialect: &'static dyn Dialect,
}

impl Form {
    fn values(&self, cx: &App) -> Result<Vec<Value>, String> {
        let values = self.rows.iter().map(|row| {
            let text = row.input.read(cx).value().to_string();
            let value = match row.kind {
                Kind::Text => Value::Text(text),
                Kind::Number => Value::Number(text),
                Kind::True => Value::Boolean(true),
                Kind::False => Value::Boolean(false),
                Kind::Null => Value::Null,
                Kind::Sql => Value::Sql(text),
            };
            match value.sql(self.dialect) {
                Ok(_) => Ok(value),
                Err(error) => Err(format!("{}: {error}", row.parameter.name)),
            }
        });
        values.collect()
    }
}

impl Render for Form {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let rows = self.rows.iter().enumerate().map(|(ix, row)| {
            let this = cx.weak_entity();
            let kind = row.kind;
            h_flex()
                .gap_2()
                .child(
                    div()
                        .w(px(120.))
                        .flex_shrink_0()
                        .truncate()
                        .text_sm()
                        .child(row.parameter.name.clone()),
                )
                .child(
                    div().flex_1().child(
                        Input::new(&row.input)
                            .aria_label(row.parameter.name.clone())
                            .disabled(!kind.has_text()),
                    ),
                )
                .child(
                    Button::new(("kind", ix))
                        .label(kind.label())
                        .outline()
                        .w(px(110.))
                        .dropdown_caret(true)
                        .dropdown_menu(move |mut menu, _, _| {
                            for other in Kind::ALL {
                                let this = this.clone();
                                menu = menu.item(
                                    PopupMenuItem::new(other.label())
                                        .checked(other == kind)
                                        .on_click(move |_, _, cx| {
                                            let _ = this.update(cx, |this, cx| {
                                                this.rows[ix].kind = other;
                                                cx.notify();
                                            });
                                        }),
                                );
                            }
                            menu
                        }),
                )
        });
        v_flex()
            .id("parameters")
            .max_h(px(420.))
            .overflow_y_scroll()
            // Room for the ring around the focused field.
            .p_1()
            .m(px(-4.))
            .gap_2()
            .children(rows.collect::<Vec<_>>())
            .children(
                self.error
                    .clone()
                    .map(|error| div().text_sm().text_color(cx.theme().danger).child(error)),
            )
    }
}

/// The result arrives once the user is done. Nothing arrives if they changed
/// their mind.
pub fn ask(
    parameters: Vec<Parameter>,
    last: &Values,
    dialect: &'static dyn Dialect,
    window: &mut Window,
    cx: &mut App,
) -> Receiver<Vec<(Parameter, Value)>> {
    let (tx, rx) = bounded(1);
    let form = cx.new(|cx| {
        let rows = parameters.into_iter().map(|parameter| {
            let (kind, text) = match last.get(&parameter.name) {
                None => (Kind::Text, ""),
                Some(Value::Text(text)) => (Kind::Text, text.as_str()),
                Some(Value::Number(text)) => (Kind::Number, text.as_str()),
                Some(Value::Boolean(true)) => (Kind::True, ""),
                Some(Value::Boolean(false)) => (Kind::False, ""),
                Some(Value::Null) => (Kind::Null, ""),
                Some(Value::Sql(text)) => (Kind::Sql, text.as_str()),
            };
            let secret = is_secret(&parameter.name);
            let input = cx.new(|cx| {
                InputState::new(window, cx)
                    .masked(secret)
                    .default_value(text.to_owned())
            });
            Row {
                parameter,
                kind,
                input,
            }
        });
        Form {
            rows: rows.collect(),
            error: None,
            dialect,
        }
    });
    let first = std::cell::Cell::new(true);
    window.open_dialog(cx, move |dialog, window, cx| {
        if first.replace(false)
            && let Some(row) = form.read(cx).rows.first()
        {
            row.input.clone().update(cx, |input, cx| {
                input.focus(window, cx);
                let end = input.value().len();
                input.set_selected_range(0..end, cx);
            });
        }
        let (form, tx) = (form.clone(), tx.clone());
        dialog
            .title("Values for this query")
            .w(px(560.))
            .child(form.clone())
            .footer(ui::dialog_footer("Run"))
            .on_ok(move |_, _, cx| {
                let values = form.read(cx).values(cx);
                form.update(cx, |form, cx| {
                    cx.notify();
                    match values {
                        Ok(values) => {
                            let names = form.rows.iter().map(|row| row.parameter.clone());
                            let _ = tx.try_send(names.zip(values).collect());
                            true
                        }
                        Err(error) => {
                            form.error = Some(error.into());
                            false
                        }
                    }
                })
            })
    });
    rx
}

/// Values of parameters with such a name are neither shown nor saved.
pub fn is_secret(name: &str) -> bool {
    let name = name.to_lowercase();
    let words = [
        "password", "passwd", "pwd", "secret", "token", "api_key", "apikey",
    ];
    words.iter().any(|word| name.contains(word))
}
