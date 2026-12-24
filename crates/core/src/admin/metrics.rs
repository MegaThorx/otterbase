/// Whose numbers to read.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub enum Scope {
    /// All databases together.
    #[default]
    Server,
    /// Only the one we are connected to.
    Database,
}

/// What a server counted up to one moment.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Sample {
    /// Seconds, by the clock of the server.
    pub at: f64,
    pub active: u64,
    pub idle: u64,
    pub idle_in_transaction: u64,
    /// Sessions that wait for a lock.
    pub waiting: u64,
    pub max_connections: u64,
    pub locks_held: u64,
    pub locks_waiting: u64,
    pub counters: Counters,
    /// Seconds a standby is behind. `None` for others.
    pub standby_delay: Option<f64>,
}

/// Numbers that only grow, until somebody resets them.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Counters {
    /// `None` if the server only counts transactions.
    pub statements: Option<f64>,
    pub commits: f64,
    pub rollbacks: f64,
    pub blocks_hit: f64,
    pub blocks_read: f64,
    /// `None` if the server doesn't tell.
    pub blocks_written: Option<f64>,
    pub rows_returned: f64,
    pub rows_fetched: f64,
    pub rows_inserted: f64,
    pub rows_updated: f64,
    pub rows_deleted: f64,
    pub temp_files: f64,
    pub temp_bytes: f64,
    pub deadlocks: f64,
    pub wal_bytes: Option<f64>,
}

/// What happened per second between two samples.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Rates {
    pub statements: Option<f64>,
    pub commits: f64,
    pub rollbacks: f64,
    pub blocks_hit: f64,
    pub blocks_read: f64,
    pub blocks_written: Option<f64>,
    pub rows_returned: f64,
    pub rows_fetched: f64,
    pub rows_inserted: f64,
    pub rows_updated: f64,
    pub rows_deleted: f64,
    pub temp_files: f64,
    pub temp_bytes: f64,
    pub deadlocks: f64,
    pub wal_bytes: Option<f64>,
}

impl Rates {
    /// `None` if the numbers can't be compared, as after a reset.
    pub fn between(before: &Sample, after: &Sample) -> Option<Self> {
        let seconds = after.at - before.at;
        if !seconds.is_finite() || seconds <= 0. {
            return None;
        }
        let rate = |field: fn(&Counters) -> f64| {
            let grown = field(&after.counters) - field(&before.counters);
            (grown >= 0.).then_some(grown / seconds)
        };
        let optional = |field: fn(&Counters) -> Option<f64>| {
            let grown = field(&after.counters)? - field(&before.counters)?;
            (grown >= 0.).then_some(grown / seconds)
        };
        Some(Self {
            statements: optional(|c| c.statements),
            commits: rate(|c| c.commits)?,
            rollbacks: rate(|c| c.rollbacks)?,
            blocks_hit: rate(|c| c.blocks_hit)?,
            blocks_read: rate(|c| c.blocks_read)?,
            blocks_written: optional(|c| c.blocks_written),
            rows_returned: rate(|c| c.rows_returned)?,
            rows_fetched: rate(|c| c.rows_fetched)?,
            rows_inserted: rate(|c| c.rows_inserted)?,
            rows_updated: rate(|c| c.rows_updated)?,
            rows_deleted: rate(|c| c.rows_deleted)?,
            temp_files: rate(|c| c.temp_files)?,
            temp_bytes: rate(|c| c.temp_bytes)?,
            deadlocks: rate(|c| c.deadlocks)?,
            wal_bytes: optional(|c| c.wal_bytes),
        })
    }

    /// The share of blocks that were found in memory, between 0 and 100.
    /// `None` if nobody read any.
    pub fn cache_hits(&self) -> Option<f64> {
        let all = self.blocks_hit + self.blocks_read;
        (all > 0.).then(|| self.blocks_hit / all * 100.)
    }
}

/// What changes slowly.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Overview {
    pub version: String,
    /// Seconds since the server started.
    pub uptime: f64,
    pub is_standby: bool,
    /// The largest first.
    pub databases: Vec<DatabaseSize>,
    pub replicas: Vec<Replica>,
    /// Those that this server follows, with what went wrong in `sync`.
    pub sources: Vec<Replica>,
    pub slots: Vec<ReplicationSlot>,
    /// Why something above is missing.
    pub hidden: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct DatabaseSize {
    pub name: String,
    /// `None` if we may not know.
    pub bytes: Option<f64>,
}

/// A server that follows this one.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Replica {
    pub name: String,
    pub client: String,
    pub state: String,
    pub sync: String,
    /// What it hasn't replayed yet.
    pub behind_bytes: Option<f64>,
    pub behind_seconds: Option<f64>,
}

/// Keeps logs of changes until somebody has read them.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ReplicationSlot {
    pub name: String,
    pub active: bool,
    pub kept_bytes: Option<f64>,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample(at: f64, commits: f64, wal: Option<f64>) -> Sample {
        Sample {
            at,
            counters: Counters {
                commits,
                blocks_hit: commits * 3.,
                blocks_read: commits,
                wal_bytes: wal,
                ..Counters::default()
            },
            ..Sample::default()
        }
    }

    #[test]
    fn rates_are_per_second() {
        let rates = Rates::between(&sample(10., 100., Some(5.)), &sample(12., 300., Some(9.)));
        let rates = rates.unwrap();
        assert_eq!(rates.commits, 100.);
        assert_eq!(rates.wal_bytes, Some(2.));
        assert_eq!(rates.cache_hits(), Some(75.));
        assert_eq!(Rates::default().cache_hits(), None);
    }

    #[test]
    fn a_reset_makes_a_gap() {
        assert!(Rates::between(&sample(1., 9., None), &sample(2., 3., None)).is_none());
        assert!(Rates::between(&sample(1., 1., None), &sample(1., 3., None)).is_none());
        // Only one of them is unknown.
        let rates = Rates::between(&sample(1., 1., Some(9.)), &sample(2., 3., Some(1.))).unwrap();
        assert_eq!((rates.commits, rates.wal_bytes), (2., None));
    }
}
