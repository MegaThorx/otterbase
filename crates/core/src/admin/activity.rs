use std::collections::{HashMap, HashSet};

/// Everyone who is connected to a server.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Activity {
    pub sessions: Vec<ServerSession>,
    /// The server hides what others do from this user. How to change that.
    pub hidden: Option<String>,
    /// Among it who waits for whom, so that no lock doesn't mean there is none.
    pub hides_locks: bool,
}

/// A session on the server, of whatever program.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ServerSession {
    pub id: i64,
    /// Tells apart sessions that had the same number. As the server wrote it.
    pub started: String,
    pub user: String,
    pub database: String,
    pub application: String,
    /// Empty for a local one.
    pub client: String,
    /// `client backend`, or which part of the server it is.
    pub kind: String,
    pub is_client: bool,
    /// The one this list was read with.
    pub is_own: bool,
    pub state: SessionState,
    /// The running statement, or the last one. `None` if we may not see it.
    pub statement: Option<String>,
    /// What it waits for, such as `Lock: transactionid`.
    pub wait: Option<String>,
    /// Seconds since it was opened, and since the last statement and the
    /// transaction started. For an idle one, `state_age` tells for how long.
    pub age: Option<f64>,
    pub statement_age: Option<f64>,
    pub transaction_age: Option<f64>,
    pub state_age: Option<f64>,
    /// Those that have to finish first.
    pub blocked_by: Vec<i64>,
    /// The lock it waits for.
    pub wanted: Option<WantedLock>,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct WantedLock {
    /// Such as `ShareLock`.
    pub mode: String,
    /// What it is on, such as `row in public.orders`.
    pub object: String,
    /// For how many seconds.
    pub waiting: Option<f64>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub enum SessionState {
    Active,
    Idle,
    /// Between two statements of a transaction, perhaps holding locks.
    IdleInTransaction,
    /// As above, and only a rollback is possible.
    FailedTransaction,
    #[default]
    Unknown,
}

impl SessionState {
    pub fn name(self) -> &'static str {
        match self {
            Self::Active => "active",
            Self::Idle => "idle",
            Self::IdleInTransaction => "idle in transaction",
            Self::FailedTransaction => "failed transaction",
            Self::Unknown => "",
        }
    }
}

impl ServerSession {
    /// How long it has been doing what it does now, in seconds.
    pub fn duration(&self) -> Option<f64> {
        match self.state {
            SessionState::Active => self.statement_age,
            _ => self.state_age,
        }
    }

    /// `text` is in lower case.
    pub fn contains(&self, text: &str) -> bool {
        let fields = [
            &self.user,
            &self.database,
            &self.application,
            &self.client,
            &self.kind,
        ];
        text.is_empty()
            || self.id.to_string().contains(text)
            || self.state.name().contains(text)
            || fields
                .iter()
                .any(|field| field.to_lowercase().contains(text))
            || [&self.statement, &self.wait]
                .into_iter()
                .flatten()
                .any(|field| field.to_lowercase().contains(text))
    }
}

/// A row of the tree of who waits for whom.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LockRow {
    /// Index into the sessions.
    pub session: usize,
    pub depth: usize,
    /// How many wait for it, directly or behind others.
    pub blocks: usize,
    /// The session waits for one further up. Nobody can go on until one ends.
    pub is_deadlock: bool,
}

/// The sessions that block others, each followed by those that wait for it.
/// Whoever waits for several is below each of them. The worst come first.
pub fn lock_tree(sessions: &[ServerSession]) -> Vec<LockRow> {
    let places: HashMap<i64, usize> = sessions
        .iter()
        .enumerate()
        .map(|(ix, session)| (session.id, ix))
        .collect();
    let mut waiting: HashMap<usize, Vec<usize>> = HashMap::new();
    for (ix, session) in sessions.iter().enumerate() {
        for blocker in &session.blocked_by {
            if let Some(blocker) = places.get(blocker)
                && !waiting.get(blocker).is_some_and(|all| all.contains(&ix))
            {
                waiting.entry(*blocker).or_default().push(ix);
            }
        }
    }
    let is_known = |ix: &usize| {
        let blockers = &sessions[*ix].blocked_by;
        blockers.iter().any(|blocker| places.contains_key(blocker))
    };
    let mut roots: Vec<_> = waiting.keys().copied().filter(|ix| !is_known(ix)).collect();
    let mut rows = Vec::new();
    let mut shown = HashSet::new();
    let reach = |start: usize| {
        let (mut seen, mut next) = (HashSet::from([start]), vec![start]);
        while let Some(ix) = next.pop() {
            next.extend(
                waiting
                    .get(&ix)
                    .into_iter()
                    .flatten()
                    .copied()
                    .filter(|ix| seen.insert(*ix)),
            );
        }
        seen.len() - 1
    };
    roots.sort_by_key(|ix| (std::cmp::Reverse(reach(*ix)), sessions[*ix].id));
    // What is left waits in a circle, which the server ends after a moment.
    let mut circles: Vec<_> = waiting.keys().copied().collect();
    circles.sort_unstable();
    for root in roots.into_iter().chain(circles) {
        if shown.contains(&root) {
            continue;
        }
        let mut stack = vec![(root, Vec::new())];
        while let Some((ix, path)) = stack.pop() {
            let is_deadlock = path.contains(&ix);
            // Many sessions can wait for many: a tree of all ways is too much.
            let is_again = !shown.insert(ix);
            rows.push(LockRow {
                session: ix,
                depth: path.len(),
                blocks: if is_deadlock { 0 } else { reach(ix) },
                is_deadlock,
            });
            if is_deadlock || is_again {
                continue;
            }
            let mut path = path;
            path.push(ix);
            let below = waiting.get(&ix).into_iter().flatten().rev();
            stack.extend(below.map(|ix| (*ix, path.clone())));
        }
    }
    rows
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sessions(all: &[(i64, &[i64])]) -> Vec<ServerSession> {
        all.iter()
            .map(|(id, blocked_by)| ServerSession {
                id: *id,
                blocked_by: blocked_by.to_vec(),
                ..ServerSession::default()
            })
            .collect()
    }

    fn tree(all: &[(i64, &[i64])]) -> Vec<(i64, usize, usize, bool)> {
        let sessions = sessions(all);
        lock_tree(&sessions)
            .into_iter()
            .map(|row| {
                (
                    sessions[row.session].id,
                    row.depth,
                    row.blocks,
                    row.is_deadlock,
                )
            })
            .collect()
    }

    #[test]
    fn whoever_blocks_most_comes_first() {
        assert!(tree(&[(1, &[]), (2, &[])]).is_empty());
        assert_eq!(
            tree(&[
                (1, &[]),
                (2, &[1]),
                (3, &[]),
                (4, &[3]),
                (5, &[4, 3]),
                (6, &[])
            ]),
            [
                (3, 0, 2, false),
                (4, 1, 1, false),
                (5, 2, 0, false),
                (5, 1, 0, false),
                (1, 0, 1, false),
                (2, 1, 0, false),
            ]
        );
    }

    #[test]
    fn circles_end() {
        assert_eq!(
            tree(&[(1, &[2]), (2, &[1])]),
            [(1, 0, 1, false), (2, 1, 1, false), (1, 2, 0, true)]
        );
        // The blocker is gone or invisible.
        assert!(tree(&[(1, &[9])]).is_empty());
        // Twice behind the same, as with parallel workers.
        assert_eq!(tree(&[(1, &[]), (2, &[1, 1])]).len(), 2);
    }

    #[test]
    fn finds_sessions() {
        let session = ServerSession {
            id: 4711,
            user: "Anna".into(),
            state: SessionState::IdleInTransaction,
            statement: Some("UPDATE a".into()),
            ..ServerSession::default()
        };
        for text in ["", "471", "anna", "idle in", "update"] {
            assert!(session.contains(text), "{text}");
        }
        assert!(!session.contains("select"));
    }
}
