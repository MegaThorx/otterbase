use crate::catalog::ObjectName;

/// How a table or materialized view is doing.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct TableHealth {
    pub name: ObjectName,
    pub is_materialized_view: bool,
    /// What keeps its rows, such as `InnoDB`, if a server has several.
    pub engine: String,
    /// The engine can put a damaged table back together.
    pub can_repair: bool,
    /// With large values and without indexes. `None` while it is locked.
    pub bytes: Option<f64>,
    pub index_bytes: Option<f64>,
    pub live_rows: f64,
    pub dead_rows: f64,
    /// Space that a complete rewrite would give back, as an estimate from
    /// statistics. `None` without them.
    pub bloat_bytes: Option<f64>,
    /// Rows changed since the statistics were made.
    pub changed_rows: f64,
    /// Seconds ago, by hand or automatically.
    pub vacuumed: Option<f64>,
    pub analyzed: Option<f64>,
    /// The server doesn't tell when, so no time doesn't mean never.
    pub hides_analyze: bool,
    /// The index that its rows were last ordered by.
    pub clustered_on: Option<String>,
    /// It has an index that allows refreshing without blocking readers.
    pub has_unique_index: bool,
    /// Whether this user may do anything about it.
    pub can_maintain: bool,
}

impl TableHealth {
    /// The share of rows that are dead, between 0 and 1.
    pub fn dead_share(&self) -> f64 {
        let all = self.live_rows + self.dead_rows;
        if all > 0. { self.dead_rows / all } else { 0. }
    }

    pub fn bloat_share(&self) -> Option<f64> {
        let bytes = self.bytes.filter(|bytes| *bytes > 0.)?;
        Some((self.bloat_bytes? / bytes).clamp(0., 1.))
    }

    /// Whether a vacuum is worth it. Small tables never are.
    pub fn needs_vacuum(&self) -> bool {
        self.dead_rows >= 1_000. && self.dead_share() >= 0.2
    }

    /// Whether so much space is wasted that rewriting pays.
    pub fn is_bloated(&self) -> bool {
        self.bloat_bytes.is_some_and(|bytes| bytes >= 10e6)
            && self.bloat_share().is_some_and(|share| share >= 0.4)
    }

    /// Whether the planner works with old or no statistics.
    pub fn needs_analyze(&self) -> bool {
        self.live_rows >= 1_000.
            && ((self.analyzed.is_none() && !self.hides_analyze)
                || self.changed_rows >= self.live_rows * 0.2)
    }
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct IndexReport {
    pub indexes: Vec<IndexHealth>,
    /// Since when uses are counted, as the server wrote it.
    pub since: Option<String>,
    /// Uses on other servers aren't counted here.
    pub is_standby: bool,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct IndexHealth {
    pub name: ObjectName,
    pub table: String,
    /// Such as `btree (a, b)`.
    pub definition: String,
    pub bytes: Option<f64>,
    /// `None` if the server doesn't count.
    pub scans: Option<f64>,
    /// Seconds ago, if the server remembers.
    pub used: Option<f64>,
    /// Keeps rows apart, or a constraint relies on it, so it has a purpose
    /// even if no query uses it.
    pub is_needed: bool,
    /// Building it failed or isn't done. It costs time and helps nobody.
    pub is_invalid: bool,
    /// Another index that does the same.
    pub same_as: Option<String>,
    pub can_maintain: bool,
}

impl IndexHealth {
    pub fn is_unused(&self) -> bool {
        self.scans == Some(0.) && !self.is_needed && !self.is_invalid
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MaintenanceTask {
    /// Makes the space of dead rows usable again.
    Vacuum {
        /// Writes the whole table anew, which locks it.
        full: bool,
        analyze: bool,
        freeze: bool,
    },
    /// Collects statistics for the planner.
    Analyze,
    /// Builds indexes anew.
    Reindex { concurrently: bool },
    /// Writes a table in the order of an index, or of the one from last time.
    Cluster { index: Option<String> },
    /// Runs the query of a materialized view again.
    Refresh { concurrently: bool },
    /// Writes a table and its indexes anew, without the space nobody uses.
    Optimize,
    /// Looks for damage.
    Check { extended: bool },
    /// Puts a damaged table back together.
    Repair,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MaintenanceTarget {
    Table(ObjectName),
    /// Every table there is, for servers that want them by name.
    Tables(Vec<ObjectName>),
    Index(ObjectName),
}

impl MaintenanceTarget {
    /// `None` if it is more than one.
    pub fn name(&self) -> Option<&ObjectName> {
        match self {
            Self::Table(name) | Self::Index(name) => Some(name),
            Self::Tables(_) => None,
        }
    }
}

/// What a server lists after a maintenance statement.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct MaintenanceReport {
    pub problems: Vec<String>,
    pub notes: Vec<String>,
}

impl MaintenanceTask {
    /// For the title of a job.
    pub fn title(&self) -> &'static str {
        match self {
            Self::Vacuum { full: true, .. } => "Full vacuum",
            Self::Vacuum { .. } => "Vacuum",
            Self::Analyze => "Analyze",
            Self::Reindex { .. } => "Reindex",
            Self::Cluster { .. } => "Cluster",
            Self::Refresh { .. } => "Refresh",
            Self::Optimize => "Optimize",
            Self::Check { .. } => "Check",
            Self::Repair => "Repair",
        }
    }

    /// What others can't do meanwhile. `None` if they hardly notice.
    pub fn blocks(&self) -> Option<&'static str> {
        match self {
            Self::Vacuum { full: true, .. } | Self::Cluster { .. } => Some(
                "Nobody can read or write the table until this is done, and it needs free \
                 disk space for a copy.",
            ),
            Self::Reindex {
                concurrently: false,
            } => Some(
                "Nobody can write to the table until this is done, and queries that would \
                 use the index have to wait.",
            ),
            Self::Refresh {
                concurrently: false,
            } => Some("Nobody can read the view until this is done."),
            Self::Optimize => Some(
                "The table is written anew, which needs free disk space for a copy. Others can \
                 go on with InnoDB tables, except for a moment at the start and the end. Other \
                 engines lock the table until this is done.",
            ),
            Self::Check { .. } => Some("Nobody can write to the table until this is done."),
            Self::Repair => Some(
                "Nobody can read or write the table until this is done, and rows that are \
                 damaged can get lost. Make a backup first.",
            ),
            _ => None,
        }
    }
}

/// How far a maintenance statement is.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Progress {
    /// What it does right now, in the server's words.
    pub phase: String,
    /// Of the phase, between 0 and 1.
    pub done: Option<f32>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn small_tables_need_nothing() {
        let table = |live_rows, dead_rows| TableHealth {
            live_rows,
            dead_rows,
            analyzed: Some(1.),
            ..TableHealth::default()
        };
        assert!(!table(10., 900.).needs_vacuum());
        assert!(table(4_000., 1_000.).needs_vacuum());
        assert!(!table(1e6, 1_000.).needs_vacuum());
        assert!(!table(1e6, 0.).needs_analyze());
        let never = TableHealth {
            analyzed: None,
            ..table(1e6, 0.)
        };
        assert!(never.needs_analyze());
        let unknown = TableHealth {
            hides_analyze: true,
            ..never
        };
        assert!(!unknown.needs_analyze());
        assert_eq!(table(0., 0.).dead_share(), 0.);
        let bloated = TableHealth {
            bytes: Some(40e6),
            bloat_bytes: Some(20e6),
            ..table(1., 0.)
        };
        assert!(bloated.is_bloated());
    }

    #[test]
    fn unique_and_broken_indexes_are_not_unused() {
        let index = IndexHealth {
            scans: Some(0.),
            ..IndexHealth::default()
        };
        assert!(index.is_unused());
        let needed = IndexHealth {
            is_needed: true,
            ..index.clone()
        };
        let invalid = IndexHealth {
            is_invalid: true,
            ..index
        };
        assert!(!needed.is_unused() && !invalid.is_unused());
    }
}
