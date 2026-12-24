use super::{Geometry, wkb};
use crate::{Dialect, QueryError, Session};

/// How much goes into one statement.
const SHAPES: usize = 1000;
const BYTES: usize = 1 << 20;

/// Lets PostGIS turn shapes into longitude and latitude. `shapes` are the texts
/// of `geometry` or `geography` values. The answer has one for each, `None`
/// where that isn't possible. An error means that it can't be done at all.
pub async fn to_degrees(
    session: &Session,
    shapes: &[String],
) -> Result<Vec<Option<Geometry>>, QueryError> {
    let sql = "select n.nspname from pg_catalog.pg_extension e \
               join pg_catalog.pg_namespace n on n.oid = e.extnamespace \
               where e.extname = 'postgis'";
    let found = session.fetch(sql).await?;
    let schema = found.iter().next().and_then(|row| row.string(0));
    let Some(schema) = schema else {
        return Err(QueryError::new("PostGIS isn't installed here."));
    };
    let mut all = Vec::with_capacity(shapes.len());
    let mut rest = shapes;
    while !rest.is_empty() {
        let mut bytes = 0;
        let fits = rest.iter().take(SHAPES).take_while(|shape| {
            bytes += shape.len();
            bytes <= BYTES
        });
        // One that is larger goes alone.
        let count = fits.count().max(1);
        let (now, later) = rest.split_at(count);
        rest = later;
        let rows = session
            .fetch(&statement(now, &schema, session.driver().dialect()))
            .await?;
        let mut answers = vec![None; now.len()];
        for row in rows.iter() {
            let place = row.string(0).and_then(|ix| ix.parse::<usize>().ok());
            let shape = row.string(1).and_then(|text| wkb::read_hex(&text).ok());
            if let Some(answer) = place.and_then(|ix| answers.get_mut(ix)) {
                *answer = shape;
            }
        }
        all.append(&mut answers);
    }
    Ok(all)
}

fn statement(shapes: &[String], schema: &str, dialect: &dyn Dialect) -> String {
    let schema = dialect.quote_identifier(schema);
    let values: Vec<_> = shapes
        .iter()
        .enumerate()
        .map(|(ix, shape)| format!("({ix}, {})", dialect.quote_literal(shape)))
        .collect();
    format!(
        "select v.ix, {schema}.st_transform(v.shape::{schema}.geometry, 4326)::text \
         from (values {}) v(ix, shape)",
        values.join(", ")
    )
}
