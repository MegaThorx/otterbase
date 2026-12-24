use crate::{
    admin::{Rates, Sample, StatementOrder},
    chart::{ChartKind, Unit},
};

/// What an interface has to know to speak about a server in its own terms, as
/// they have different numbers and different words for them.
#[derive(Debug, Clone, Copy)]
pub struct Terms {
    /// The charts of the dashboard.
    pub panels: &'static [Panel],
    /// The most telling number about how much is going on, for each second.
    pub throughput: (&'static str, fn(&Rates) -> f64),
    /// The numbers can also be read for one database alone.
    pub has_database_scope: bool,
    pub no_replicas: &'static str,
    /// What the server can sort its statements by. It counts what is in here.
    pub statement_orders: &'static [StatementOrder],
    /// How statements without values can be explained.
    pub explains_without_values: bool,
    /// Counts dead rows, which a vacuum cleans up.
    pub has_dead_rows: bool,
    /// What the numbers about tables are worth.
    pub tables_note: &'static str,
    /// What to say about a table that this user can't look after.
    pub not_maintainable: &'static str,
    /// What a block of a plan is, such as `Blocks of 8 kB`.
    pub blocks: &'static str,
}

/// A chart of the dashboard.
#[derive(Debug, Clone, Copy)]
pub struct Panel {
    pub title: &'static str,
    /// What it means, for those who don't know.
    pub hint: &'static str,
    pub kind: ChartKind,
    pub unit: Unit,
    pub range: Option<(f64, f64)>,
    pub lines: &'static [(&'static str, PanelValue)],
    /// Only counted for all databases together.
    pub is_global: bool,
}

/// The rates are missing for the first sample.
pub type PanelValue = fn(&Sample, Option<&Rates>) -> Option<f64>;

impl Panel {
    /// Lines of plain numbers.
    pub const fn new(
        title: &'static str,
        hint: &'static str,
        lines: &'static [(&'static str, PanelValue)],
    ) -> Self {
        Self {
            title,
            hint,
            kind: ChartKind::Line,
            unit: Unit::Plain,
            range: None,
            lines,
            is_global: false,
        }
    }

    pub const fn unit(mut self, unit: Unit) -> Self {
        self.unit = unit;
        self
    }

    pub const fn global(mut self) -> Self {
        self.is_global = true;
        self
    }
}

/// Clients by what they do, which every server knows.
pub const CONNECTIONS: Panel = Panel {
    kind: ChartKind::Area,
    ..Panel::new(
        "Connections",
        "Clients that are connected, by what they do",
        &[
            ("active", |s, _| Some(s.active as f64)),
            ("idle", |s, _| Some(s.idle as f64)),
            ("idle in transaction", |s, _| {
                Some(s.idle_in_transaction as f64)
            }),
        ],
    )
};

/// The share of blocks that were in memory.
pub const fn cache_hits(hint: &'static str) -> Panel {
    Panel {
        range: Some((0., 100.)),
        ..Panel::new(
            "Cache hits",
            hint,
            &[("cache hits", |_, rates| rates?.cache_hits())],
        )
        .unit(Unit::Percent)
    }
}

pub const ROWS_CHANGED: Panel = Panel::new(
    "Rows changed per second",
    "Rows that were inserted, updated, or deleted",
    &[
        ("inserted", |_, rates| Some(rates?.rows_inserted)),
        ("updated", |_, rates| Some(rates?.rows_updated)),
        ("deleted", |_, rates| Some(rates?.rows_deleted)),
    ],
);

impl Default for Terms {
    fn default() -> Self {
        Self {
            panels: &[CONNECTIONS],
            throughput: ("Transactions", |rates| rates.commits + rates.rollbacks),
            has_database_scope: false,
            no_replicas: "No replicas.",
            statement_orders: &[],
            explains_without_values: false,
            has_dead_rows: false,
            tables_note: "",
            not_maintainable: "",
            blocks: "Blocks",
        }
    }
}
