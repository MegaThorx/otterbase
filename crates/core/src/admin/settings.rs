/// Something about a database that can be looked at, and maybe changed.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DatabaseSetting {
    /// As the database calls it.
    pub name: &'static str,
    pub title: &'static str,
    pub value: String,
    /// What it means, for those who don't know.
    pub about: String,
    /// What it can be changed to. Empty if it can't, or not here.
    pub choices: Vec<SettingChoice>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SettingChoice {
    pub label: &'static str,
    /// Changes it.
    pub sql: String,
    /// What else that does.
    pub note: Option<&'static str>,
}
