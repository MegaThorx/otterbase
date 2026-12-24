//! Reads both sides of a comparison of definitions.

use std::{
    io::Read as _,
    path::{Path, PathBuf},
    sync::Arc,
};

use gpui_kit::*;
use otterbase_core::{
    Connection,
    catalog::{Catalog, Schemas},
    compare::{Loaded, SchemaDiff, SchemaPair, Scratch, Snapshot},
    ddl::{Options, Renames},
    driver,
    transfer::{Control, ErrorKind, JobError, Progress, Running, open_input},
};
use uuid::Uuid;

use super::{
    dialogs::{Review, review},
    side::{Chosen, Kind, names},
};
use crate::{guard, state::State};

pub const INCLUDE: Options = Options {
    owners: false,
    privileges: false,
    comments: true,
};

/// What came of it.
pub struct Compared {
    pub now: Loaded,
    pub wanted: Loaded,
    pub pairs: Vec<SchemaPair>,
    pub diff: Arc<SchemaDiff>,
    pub notes: Vec<String>,
}

/// What to compare.
#[derive(Clone)]
pub struct Ask {
    pub now: Chosen,
    pub wanted: Chosen,
    /// Where scripts are tried out if neither side is a connection.
    pub server: Option<Uuid>,
    /// The schemas that the user paired: one of `now` and one of `wanted`.
    /// Those without a partner are left out.
    pub by_hand: Vec<(String, Option<String>)>,
    pub renames: Renames,
}

impl Ask {
    /// Where scripts are tried out.
    fn server(&self) -> Option<Uuid> {
        let own = |side: &Chosen| match side.kind {
            Kind::Connection => side.connection,
            _ => None,
        };
        own(&self.now).or(own(&self.wanted)).or(self.server)
    }

    pub fn has_script(&self) -> bool {
        self.now.kind == Kind::Script || self.wanted.kind == Kind::Script
    }

    /// Whether the user has to say where scripts are tried out.
    pub fn wants_server(&self) -> bool {
        self.has_script()
            && self.now.kind != Kind::Connection
            && self.wanted.kind != Kind::Connection
    }

    /// What is missing before it can start.
    pub fn problem(&self) -> Option<&'static str> {
        for side in [&self.now, &self.wanted] {
            match side.kind {
                Kind::Connection if side.connection.is_none() => {
                    return Some("Choose a connection for each side.");
                }
                Kind::Snapshot | Kind::Script if side.file.is_none() => {
                    return Some("Choose a file.");
                }
                _ => {}
            }
        }
        (self.has_script() && self.server().is_none())
            .then_some("Choose where the script can be tried out.")
    }
}

/// A side once its connection is open.
enum Source {
    Connection(Connection, Schemas),
    Snapshot(PathBuf),
    Script(Scratch),
}

fn cancelled() -> JobError {
    JobError::new(ErrorKind::Cancelled, "Nothing was compared.")
}

pub async fn open(id: Uuid, cx: &mut AsyncApp) -> Result<Connection, JobError> {
    let connections = cx.update(|cx| State::global(cx).connections.clone());
    let opened = connections.update(cx, |connections, cx| connections.open(id, cx));
    let closed = || JobError::new(ErrorKind::Connection, "The connection was closed.");
    let opened = opened.recv().await.map_err(|_| closed())?;
    opened.map_err(|error| JobError::new(ErrorKind::Connection, error.message))
}

/// Waits for work, and tells how far it is. Dropping this stops the work.
pub async fn watch<T: Send + 'static>(
    mut running: Running<T>,
    mut tell: impl FnMut(Progress),
) -> Result<T, JobError> {
    while let Some(progress) = running.progress().await {
        tell(progress);
    }
    running.result().await
}

fn read_script(path: &Path) -> Result<String, JobError> {
    let mut text = String::new();
    let read = open_input(path)?.reader.read_to_string(&mut text);
    read.map_err(|error| JobError::data(format!("{} can't be read: {error}", path.display())))?;
    Ok(text)
}

/// Compares, after asking whether scripts may be tried out.
pub async fn compare(
    ask: Ask,
    tell: impl Fn(Progress) + Clone,
    cx: &mut AsyncApp,
) -> Result<Compared, JobError> {
    let mut opened = Vec::new();
    for side in [&ask.now, &ask.wanted] {
        opened.push(match (side.kind, side.connection) {
            (Kind::Connection, Some(id)) => Some(open(id, cx).await?),
            _ => None,
        });
    }
    let server = match (ask.has_script(), ask.server()) {
        (true, Some(id)) => Some((id, open(id, cx).await?)),
        _ => None,
    };
    let sides = [ask.now.clone(), ask.wanted.clone()];
    let on = server.as_ref().map(|(_, connection)| connection.clone());
    let prepare = Running::start(move |control| {
        // A script fills a schema like the one it is compared with.
        let like = sides.iter().zip(&opened).find_map(|(side, opened)| {
            let schema = side.schema.clone()?;
            Some((opened.clone()?, schema))
        });
        let mut sources = Vec::new();
        for (side, opened) in sides.iter().zip(&opened) {
            let file = side.file.clone().unwrap_or_default();
            sources.push(match (side.kind, opened, &on) {
                (Kind::Connection, Some(connection), _) => {
                    let schemas = match &side.schema {
                        Some(name) => Schemas::Named(vec![name.clone()]),
                        None => Schemas::User,
                    };
                    Source::Connection(connection.clone(), schemas)
                }
                (Kind::Script, _, Some(on)) => {
                    let script = read_script(&file)?;
                    let known = Loaded::read(on, Schemas::None, control)?;
                    let like = match &like {
                        Some((connection, name)) => {
                            let named = Schemas::Named(vec![name.clone()]);
                            let loaded = Loaded::read(connection, named, control)?;
                            loaded.catalog.schema(name).cloned()
                        }
                        None => None,
                    };
                    Source::Script(Scratch::new(&script, on, &known.catalog, like.as_deref())?)
                }
                _ => Source::Snapshot(file),
            });
        }
        Ok(sources)
    });
    let sources = watch(prepare, tell.clone()).await?;
    let scripts = sources.iter().filter_map(|source| match source {
        Source::Script(scratch) => Some(scratch.sql()),
        _ => None,
    });
    // Nobody has to agree to what no server gets to see.
    let scripts: Vec<_> = scripts.filter(|sql| !sql.is_empty()).collect();
    if let Some((id, _)) = &server
        && !scripts.is_empty()
        && !may_try(*id, scripts.join(";\n"), cx).await
    {
        return Err(cancelled());
    }
    let on = server.map(|(_, connection)| connection);
    let work = Running::start(move |control| {
        let mut loaded = Vec::new();
        for source in sources {
            loaded.push(match (source, &on) {
                (Source::Connection(connection, schemas), _) => {
                    Loaded::read(&connection, schemas, control)?
                }
                (Source::Snapshot(path), _) => Snapshot::read(&path)?.loaded(),
                (Source::Script(scratch), Some(on)) => scratch.run(on, control)?,
                (Source::Script(_), None) => return Err(cancelled()),
            });
        }
        let wanted = loaded.pop().ok_or_else(cancelled)?;
        let now = loaded.pop().ok_or_else(cancelled)?;
        finish(ask, now, wanted, control)
    });
    watch(work, tell).await
}

/// Asks whether a script may be built on a server. The guard alone would only
/// say that a database is dropped, and not that it is one made for this.
async fn may_try(server: Uuid, sql: String, cx: &mut AsyncApp) -> bool {
    let (tell, told) = async_channel::bounded(1);
    cx.update(|cx| {
        let question = Review {
            title: "Build the script to read it?".into(),
            ok: "Build",
            is_serious: false,
            connection: server,
            lines: vec![(
                false,
                "Only the server can say what the script means. So it runs there, in a new and \
                 empty database, which is dropped right after. The other databases stay as they \
                 are."
                    .into(),
            )],
            sql: sql.clone(),
        };
        let agreed = move |seen: bool, _: &mut App| {
            let _ = tell.try_send(seen);
        };
        review(question, agreed, cx);
    });
    // Closing the dialog drops the other end.
    let Ok(seen) = told.recv().await else {
        return false;
    };
    let allowed = cx.update(|cx| match seen {
        true => guard::allows_seen(server, &sql, cx),
        false => guard::allows(server, &sql, cx),
    });
    allowed.await
}

fn finish(ask: Ask, now: Loaded, wanted: Loaded, control: &Control) -> Result<Compared, JobError> {
    let is_same = now.driver == wanted.driver;
    let dialect = driver::by_id(&now.driver).map(|driver| driver.dialect());
    let (true, Some(dialect)) = (is_same, dialect) else {
        return Err(JobError::invalid(
            "These are different kinds of databases, so their definitions can't be compared. \
             Tables can be copied from one to the other, and their rows compared.",
        ));
    };
    control.progress(|progress| progress.step = "Comparing".into());
    let mut pairs = pair_up(
        (&now.catalog, ask.now.schema.as_deref()),
        (&wanted.catalog, ask.wanted.schema.as_deref()),
        &ask.by_hand,
    )
    .map_err(JobError::invalid)?;
    let left_out = SchemaPair::keep_possible(&mut pairs, dialect);
    let diff = SchemaDiff::new(
        &now.catalog,
        &wanted.catalog,
        &pairs,
        INCLUDE,
        ask.renames,
        dialect,
        (&now.server(), &wanted.server()),
    );
    let notes = now.notes.iter().chain(&wanted.notes).chain(&left_out);
    let notes = notes.cloned().collect();
    Ok(Compared {
        now,
        wanted,
        pairs,
        diff: Arc::new(diff),
        notes,
    })
}

/// Which schemas belong together. One that was chosen goes with the one
/// chosen on the other side, or with the only one there is, or with the one
/// of the same name.
fn pair_up(
    (now, mine): (&Catalog, Option<&str>),
    (wanted, theirs): (&Catalog, Option<&str>),
    by_hand: &[(String, Option<String>)],
) -> Result<Vec<SchemaPair>, String> {
    let there = |catalog: &Catalog, name: &str| match catalog.schema(name) {
        Some(_) => Ok(name.to_owned()),
        None => Err(format!("There is no schema {name}.")),
    };
    let partner = |catalog: &Catalog, name: &str| match &names(catalog)[..] {
        [only] => Ok(only.clone()),
        all if all.iter().any(|other| other == name) => Ok(name.to_owned()),
        _ => Err(format!(
            "The other side has no schema {name}. Choose one there as well."
        )),
    };
    match (mine, theirs) {
        (Some(mine), Some(theirs)) => Ok(vec![SchemaPair::new(
            there(now, mine)?,
            there(wanted, theirs)?,
        )]),
        (Some(mine), None) => {
            let mine = there(now, mine)?;
            let theirs = partner(wanted, &mine)?;
            Ok(vec![SchemaPair::new(mine, theirs)])
        }
        (None, Some(theirs)) => {
            let theirs = there(wanted, theirs)?;
            let mine = partner(now, &theirs)?;
            Ok(vec![SchemaPair::new(mine, theirs)])
        }
        (None, None) if by_hand.is_empty() => Ok(SchemaPair::by_name(now, wanted)),
        (None, None) => {
            let mine = |name: &str| by_hand.iter().any(|(mine, _)| mine == name);
            let theirs = |name: &str| {
                let mut pairs = by_hand.iter();
                pairs.any(|(_, theirs)| theirs.as_deref() == Some(name))
            };
            // What the hand has put elsewhere is no longer in its old pair.
            let rest = SchemaPair::by_name(now, wanted).into_iter();
            let rest = rest.filter_map(|pair| {
                let left = SchemaPair {
                    now: pair.now.filter(|name| !mine(name)),
                    wanted: pair.wanted.filter(|name| !theirs(name)),
                };
                match (&left.now, &left.wanted) {
                    (None, None) => None,
                    // It can't be created under a name that is taken.
                    (None, Some(name)) if now.schema(name).is_some() => None,
                    _ => Some(left),
                }
            });
            let mut pairs: Vec<_> = by_hand
                .iter()
                .filter_map(|(mine, theirs)| {
                    let theirs = theirs.as_ref()?;
                    let are_there = now.schema(mine).is_some() && wanted.schema(theirs).is_some();
                    are_there.then(|| SchemaPair::new(mine, theirs))
                })
                .collect();
            pairs.extend(rest);
            pairs.sort_by(|a, b| (&a.now, &a.wanted).cmp(&(&b.now, &b.wanted)));
            Ok(pairs)
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use otterbase_core::catalog::{Catalog, Schema};

    use super::pair_up;

    fn catalog(names: &[&str]) -> Catalog {
        let schemas = names.iter().map(|name| {
            Arc::new(Schema {
                name: (*name).into(),
                loaded: true,
                ..Schema::default()
            })
        });
        Catalog {
            schemas: schemas.collect(),
            server: None,
        }
    }

    fn pairs(
        now: (&[&str], Option<&str>),
        wanted: (&[&str], Option<&str>),
        by_hand: &[(&str, Option<&str>)],
    ) -> Result<Vec<String>, String> {
        let by_hand: Vec<_> = by_hand
            .iter()
            .map(|(a, b)| ((*a).to_owned(), b.map(str::to_owned)))
            .collect();
        let found = pair_up(
            (&catalog(now.0), now.1),
            (&catalog(wanted.0), wanted.1),
            &by_hand,
        )?;
        let text = |name: &Option<String>| name.clone().unwrap_or("-".into());
        Ok(found
            .iter()
            .map(|pair| format!("{}={}", text(&pair.now), text(&pair.wanted)))
            .collect())
    }

    #[test]
    fn schemas_find_their_partners() {
        let both = (&["a", "b"][..], None);
        assert_eq!(
            pairs(both, (&["b", "c"], None), &[]).unwrap(),
            ["a=-", "b=b", "-=c"]
        );
        let one = (&["a", "b"][..], Some("a"));
        assert_eq!(pairs(one, (&["x"], None), &[]).unwrap(), ["a=x"]);
        assert_eq!(pairs(one, (&["a", "x"], None), &[]).unwrap(), ["a=a"]);
        assert_eq!(pairs(one, (&["x", "y"], Some("y")), &[]).unwrap(), ["a=y"]);
        assert!(pairs(one, (&["x", "y"], None), &[]).is_err());
        assert!(pairs(one, (&["x"], Some("gone")), &[]).is_err());
        assert_eq!(pairs((&["x"], None), one, &[]).unwrap(), ["x=a"]);
    }

    /// Nothing may be paired twice, or it would change twice, and nothing may
    /// be created under a name that is taken.
    #[test]
    fn schemas_are_paired_by_hand() {
        let both = (&["a", "b"][..], None);
        let hand = [("a", Some("b"))];
        assert_eq!(
            pairs(both, (&["b", "c"], None), &hand).unwrap(),
            ["-=c", "a=b", "b=-"]
        );
        assert_eq!(
            pairs(both, (&["a", "b"], None), &[("a", None)]).unwrap(),
            ["b=b"]
        );
        assert_eq!(
            pairs(both, (&["a", "b"], None), &hand).unwrap(),
            ["a=b", "b=-"]
        );
        assert_eq!(
            pairs(
                both,
                (&["a", "b"], None),
                &[("a", Some("b")), ("b", Some("a"))]
            )
            .unwrap(),
            ["a=b", "b=a"]
        );
    }
}
