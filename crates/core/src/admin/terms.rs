use crate::{
    admin::{GrantKind, Membership, Rates, RoleDetails, Sample, StatementOrder},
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
    /// What the uses of an index count, with a space at the end, if not scans.
    pub indexes_note: &'static str,
    /// What to say about a table that this user can't look after.
    pub not_maintainable: &'static str,
    pub roles: RoleTerms,
}

/// What there is to know and to change about roles.
#[derive(Debug, Clone, Copy)]
pub struct RoleTerms {
    pub attributes: &'static [RoleAttribute],
    /// What something can be granted on, apart from the server as a whole.
    pub kinds: &'static [(GrantKind, &'static str)],
    /// Something can be granted to all roles at once.
    pub has_everyone: bool,
    pub name_hint: &'static str,
    pub has_comment: bool,
    /// A password can stop working at some time.
    pub has_expiry: bool,
    /// The settings of each membership, apart from adding others.
    pub membership_options: &'static [MembershipOption],
    /// Each privilege can come with the right to pass it on. Otherwise, that
    /// is a privilege of its own.
    pub has_grant_options: bool,
    /// What it means to have none.
    pub no_password: &'static str,
    pub remove_password: &'static str,
    pub weak_password: &'static str,
    /// Objects belong to roles, and can be given to others. Otherwise, some
    /// only run with the rights of a role.
    pub has_owners: bool,
    /// A role that may not log in has nothing but members.
    pub only_members: bool,
}

/// Something that a role may or may not do anywhere.
#[derive(Debug, Clone, Copy)]
pub struct RoleAttribute {
    pub id: &'static str,
    pub label: &'static str,
    pub field: fn(&mut RoleDetails) -> &mut bool,
    /// Only a superuser can hand it out.
    pub is_special: bool,
}

pub const LOGIN: RoleAttribute = RoleAttribute {
    id: "login",
    label: "May log in",
    field: |role| &mut role.can_login,
    is_special: false,
};

#[derive(Debug, Clone, Copy)]
pub struct MembershipOption {
    pub label: &'static str,
    /// On if it is missing.
    pub field: fn(&mut Membership) -> &mut Option<bool>,
    /// Only for one group at a time.
    pub is_exclusive: bool,
    /// It says nothing about a role that may not log in.
    pub is_only_for_logins: bool,
}

impl RoleTerms {
    const NONE: Self = Self {
        attributes: &[],
        kinds: &[],
        has_everyone: false,
        name_hint: "",
        has_comment: false,
        has_expiry: false,
        membership_options: &[],
        has_grant_options: false,
        no_password: "no password",
        remove_password: "Remove the password",
        weak_password: "",
        has_owners: false,
        only_members: false,
    };

    pub fn name_of(&self, kind: GrantKind) -> &'static str {
        let known = self.kinds.iter().find(|(other, _)| *other == kind);
        known.map_or(kind.name(), |(_, name)| name)
    }

    pub fn has(&self, kind: GrantKind) -> bool {
        self.kinds.iter().any(|(other, _)| *other == kind)
    }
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
            indexes_note: "",
            not_maintainable: "",
            roles: RoleTerms::NONE,
        }
    }
}
