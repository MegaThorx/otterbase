//! From the values of a column to shapes with a place on the map.

use std::{collections::BTreeMap, sync::Arc};

use gpui_kit::AsyncApp;
use otterbase_core::{
    Connection, TypeCategory,
    geo::{Bounds, Colors, Geometry, Place, colors, to_degrees},
};

use crate::ui::{
    self,
    grid::{Model, RowId},
};

/// Shapes that are too long for the grid are read again, up to so many.
pub const MAX_WHOLE: usize = 5_000;

/// Columns that a map can show.
pub fn columns(model: &Model) -> Vec<usize> {
    let columns = model.columns.iter().enumerate();
    columns
        .filter(|(_, column)| {
            let name = &column.info.type_name;
            let name = name.split('(').next().unwrap_or(name);
            let name = name.rsplit('.').next().unwrap_or(name);
            let name = name.trim_matches('"');
            // The columns of tables in MySQL say which shapes they take, such as
            // `point`. That one of Postgres is something else, and has a number.
            let is_of_mysql =
                column.info.type_id == 0 && column.info.category == TypeCategory::Geometry;
            is_of_mysql
                || name.eq_ignore_ascii_case("geometry")
                || name.eq_ignore_ascii_case("geography")
        })
        .map(|(ix, _)| ix)
        .collect()
}

/// All that is drawn, with one entry for each row.
pub struct Shapes {
    pub model: Model,
    pub rows: Vec<RowId>,
    /// At their places on the map.
    pub shapes: Vec<Option<Geometry>>,
    pub place: Place,
    pub bounds: Option<Bounds>,
    pub notes: Vec<String>,
    /// Nobody knows where these are on earth, but their numbers could be
    /// longitude and latitude.
    pub could_be_degrees: bool,
}

/// What was read, before anything is known about the places.
pub struct Parsed {
    model: Model,
    rows: Vec<RowId>,
    shapes: Vec<Option<Geometry>>,
    /// The texts of those that the server has to transform.
    texts: BTreeMap<u32, Vec<(usize, String)>>,
    /// Places in `rows` of values of which only the start is there.
    cut: Vec<usize>,
    broken: usize,
}

pub fn parse(model: Model, column: usize) -> Parsed {
    let rows: Vec<_> = (0..model.rows())
        .filter_map(|row| model.row_id(row))
        .collect();
    let mut parsed = Parsed {
        shapes: vec![None; rows.len()],
        texts: BTreeMap::new(),
        cut: Vec::new(),
        broken: 0,
        rows,
        model,
    };
    for ix in 0..parsed.rows.len() {
        let row = parsed.rows[ix];
        if parsed.model.is_cut(row, column) {
            parsed.cut.push(ix);
        } else if let Some(text) = parsed.model.cell(row, column).text() {
            let text = text.to_owned();
            parsed.take(ix, text);
        }
    }
    parsed
}

impl Parsed {
    fn take(&mut self, ix: usize, text: String) {
        match Geometry::read(&text) {
            Ok(shape) if shape.is_empty() => {}
            Ok(shape) => {
                if let (None, Some(srid)) = (Place::of_srid(shape.srid), shape.srid) {
                    self.texts.entry(srid).or_default().push((ix, text));
                }
                self.shapes[ix] = Some(shape);
            }
            Err(_) => self.broken += 1,
        }
    }

    /// The rows whose shapes have to be read again.
    pub fn cut(&self) -> Vec<RowId> {
        let cut = self.cut.iter().take(MAX_WHOLE);
        cut.map(|ix| self.rows[*ix]).collect()
    }

    pub fn complete(&mut self, values: Vec<(RowId, String)>) {
        let places: std::collections::HashMap<_, _> =
            self.cut.iter().map(|ix| (self.rows[*ix], *ix)).collect();
        for (row, text) in values {
            if let Some(ix) = places.get(&row) {
                self.take(*ix, text);
                self.cut.retain(|other| other != ix);
            }
        }
    }
}

/// Finds out where everything is, with the help of the server if it has to be.
pub async fn place(
    mut parsed: Parsed,
    connection: Option<Connection>,
    has_more: bool,
    as_degrees: bool,
    cx: &mut AsyncApp,
) -> Shapes {
    let mut notes = Vec::new();
    if has_more {
        notes.push(format!(
            "Only the first {} are drawn. The result has more.",
            ui::count(parsed.rows.len(), "row", "rows")
        ));
    }
    if !parsed.cut.is_empty() {
        notes.push(format!(
            "{} too long and missing here.",
            is_are(parsed.cut.len())
        ));
    }
    if parsed.broken > 0 {
        notes.push(format!(
            "{} can't be read.",
            ui::count(parsed.broken, "value", "values")
        ));
    }
    let mut unknown = Vec::new();
    let mut session = None;
    for (srid, texts) in std::mem::take(&mut parsed.texts) {
        if session.is_none() {
            session = Some(open(connection.as_ref()).await);
        }
        let (places, texts): (Vec<_>, Vec<_>) = texts.into_iter().unzip();
        let answer = match &session {
            Some(Ok(session)) => to_degrees(session, &texts)
                .await
                .map_err(|error| error.message),
            Some(Err(error)) => Err(error.clone()),
            None => Err(String::new()),
        };
        match answer {
            Ok(shapes) => {
                for (ix, shape) in places.into_iter().zip(shapes) {
                    parsed.shapes[ix] = shape;
                }
            }
            Err(error) => unknown.push((srid, error)),
        }
    }
    let work = move || finish(parsed, unknown, notes, as_degrees);
    cx.background_executor().spawn(async move { work() }).await
}

async fn open(connection: Option<&Connection>) -> Result<otterbase_core::Session, String> {
    let connection = connection.ok_or("There is no connection.")?;
    if connection.dialect().row_address().is_empty() {
        return Err("Only PostGIS can transform it.".into());
    }
    match connection.open_session().recv().await {
        Ok(Ok(session)) => Ok(session),
        Ok(Err(error)) => Err(error.message),
        Err(_) => Err("The connection was closed.".into()),
    }
}

fn is_are(count: usize) -> String {
    let shapes = ui::count(count, "shape", "shapes");
    format!("{shapes} {}", if count == 1 { "is" } else { "are" })
}

fn finish(
    parsed: Parsed,
    unknown: Vec<(u32, String)>,
    mut notes: Vec<String>,
    as_degrees: bool,
) -> Shapes {
    let Parsed {
        model,
        rows,
        shapes,
        ..
    } = parsed;
    let place_of = |shape: &Geometry| match Place::of_srid(shape.srid) {
        Some(Place::Plain) if as_degrees => Some(Place::Degrees),
        place => place,
    };
    let is_known =
        |shape: &&Geometry| matches!(place_of(shape), Some(Place::Degrees | Place::Meters));
    let count = shapes.iter().flatten().count();
    let known = shapes.iter().flatten().filter(is_known).count();
    // As soon as one is on earth, the others have no place next to it.
    let place = match known {
        0 => Place::Plain,
        _ => Place::Degrees,
    };
    let could_be_degrees = known == 0
        && unknown.is_empty()
        && shapes
            .iter()
            .flatten()
            .filter_map(Geometry::bounds)
            .all(|bounds| {
                bounds.min.x >= -180.
                    && bounds.max.x <= 180.
                    && bounds.min.y >= -90.
                    && bounds.max.y <= 90.
            });
    for (srid, error) in &unknown {
        notes.push(format!(
            "The coordinate system {srid} is unknown here: {error}"
        ));
    }
    if count > 0 && known == 0 {
        notes.push(
            "These shapes don't say where on earth they are, so there is only a plain grid.".into(),
        );
    } else if known < count {
        notes.push(format!(
            "{} left out, as nobody knows where on earth.",
            is_are(count - known)
        ));
    }
    let shapes: Vec<_> = shapes
        .into_iter()
        .map(|shape| {
            let shape = shape?;
            match place {
                Place::Plain => Some(shape.at(Place::Plain)),
                _ => place_of(&shape)
                    .filter(|place| *place != Place::Plain)
                    .map(|place| shape.at(place)),
            }
        })
        .collect();
    let bounds = shapes.iter().flatten().filter_map(Geometry::bounds);
    Shapes {
        bounds: bounds.reduce(Bounds::with),
        model,
        rows,
        shapes,
        place,
        notes,
        could_be_degrees: could_be_degrees && count > 0,
    }
}

/// Colors by the values of another column.
pub fn color(shapes: &Arc<Shapes>, column: Option<usize>) -> Colors {
    let Some(column) = column.filter(|ix| *ix < shapes.model.columns.len()) else {
        return Colors {
            of: vec![0; shapes.rows.len()],
            ..Colors::default()
        };
    };
    let is_number = shapes.model.category(column) == otterbase_core::TypeCategory::Number;
    let rows = shapes.rows.iter();
    let is_boolean = shapes.model.category(column) == otterbase_core::TypeCategory::Boolean;
    let values = rows.map(|row| match shapes.model.cell(*row, column).text() {
        Some("t") if is_boolean => Some("true"),
        Some("f") if is_boolean => Some("false"),
        value => value,
    });
    colors(values, is_number)
}
